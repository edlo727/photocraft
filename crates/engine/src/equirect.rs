//! Equirectangular (latitude/longitude) projection maths for View › Equirectangular Live
//! Projection: a pinhole camera (yaw, pitch, vertical field of view) looking out from the centre
//! of the sphere a 2:1 latlong image is wrapped on.
//!
//! Conventions: world +Y is up, the camera at yaw 0 / pitch 0 looks down +Z, which is the centre
//! column of the image (longitude 0). Longitude grows to the right (+X), so the image's left edge
//! is −180° and its right edge +180°; the top row is the north pole (+90° latitude).
//! Image coordinates are in pixels with (0, 0) the top-left corner of the top-left pixel.
//!
//! A view is either that perspective camera or a *rotated latlong* (Window › Spherical): the
//! whole panorama shown flat again, turned by yaw, pitch and roll so a seam or a pole can be
//! brought to the middle and painted across. Both map view pixels to directions the same way
//! ([`ViewProjection::view_to_dir`] / [`ViewProjection::dir_to_view`]), so every projected tool
//! works in either.

use std::f64::consts::{FRAC_PI_2, PI, TAU};

/// The live projection camera of one document view. Angles in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Look direction around the vertical axis: 0 = image centre, wrapped to (−180, 180].
    pub yaw: f64,
    /// Look direction up (+) or down (−), clamped to ±[`MAX_PITCH`].
    pub pitch: f64,
    /// Vertical field of view, [`MIN_FOV`]..=[`MAX_FOV`].
    pub fov: f64,
}

pub const MAX_PITCH: f64 = 89.9;
/// Narrow enough to look at single pixels of a 16K latlong: 0.5° over a 1300-pixel-tall view is
/// about 57 view pixels per latlong pixel. (5° stopped the zoom at about 570% there.)
pub const MIN_FOV: f64 = 0.5;
pub const MAX_FOV: f64 = 150.0;

impl Default for Camera {
    fn default() -> Self {
        Camera { yaw: 0.0, pitch: 0.0, fov: 90.0 }
    }
}

/// `a` wrapped to (−180, 180].
pub fn wrap_deg(a: f64) -> f64 {
    if !a.is_finite() {
        return 0.0;
    }
    let r = (a + 180.0).rem_euclid(360.0) - 180.0;
    if r == -180.0 { 180.0 } else { r }
}

impl Camera {
    /// The camera with yaw wrapped, pitch and FOV clamped (non-finite values reset).
    pub fn normalized(self) -> Camera {
        let f = |v: f64, d: f64| if v.is_finite() { v } else { d };
        Camera { yaw: wrap_deg(self.yaw), pitch: f(self.pitch, 0.0).clamp(-MAX_PITCH, MAX_PITCH), fov: f(self.fov, 90.0).clamp(MIN_FOV, MAX_FOV) }
    }

    /// Forward, right and up unit vectors.
    pub fn basis(&self) -> [[f64; 3]; 3] {
        let (sy, cy) = self.yaw.to_radians().sin_cos();
        let (sp, cp) = self.pitch.to_radians().sin_cos();
        let f = [cp * sy, sp, cp * cy];
        let r = [cy, 0.0, -sy];
        let u = [-sp * sy, cp, -sp * cy];
        [f, r, u]
    }
}

/// The forward, right and up unit vectors of a view looking along yaw and pitch, turned by
/// `roll` degrees about the forward axis (positive turns the picture clockwise).
pub fn rolled_basis(yaw: f64, pitch: f64, roll: f64) -> [[f64; 3]; 3] {
    let [f, r, u] = Camera { yaw, pitch, fov: 90.0 }.basis();
    let (s, c) = (if roll.is_finite() { roll } else { 0.0 }).to_radians().sin_cos();
    let r2 = [r[0] * c - u[0] * s, r[1] * c - u[1] * s, r[2] * c - u[2] * s];
    let u2 = [u[0] * c + r[0] * s, u[1] * c + r[1] * s, u[2] * c + r[2] * s];
    [f, r2, u2]
}

/// The rotation a rotated latlong view shows the sphere through: a view direction `d` (in the
/// shown panorama's own frame) looks along `rot(&q, d)` in the document. Identity at 0, 0, 0.
pub fn latlong_rotation(yaw: f64, pitch: f64, roll: f64) -> Rot {
    let [f, r, u] = rolled_basis(yaw, pitch, roll);
    // Columns: local x (right) → r, y (up) → u, z (forward) → f.
    [[r[0], u[0], f[0]], [r[1], u[1], f[1]], [r[2], u[2], f[2]]]
}

/// How view pixels map to directions.
#[derive(Clone, Copy, Debug)]
enum Mode {
    /// The pinhole camera: `basis` = forward, right, up.
    Perspective,
    /// A rotated latlong: the panorama drawn `pw` × `ph` view pixels with its top-left at
    /// (`ox`, `oy`), looking along `rot` (see [`latlong_rotation`]). `src` keeps what it was made
    /// from (yaw, pitch, roll, scale, centre row, document width and height) for [`ViewProjection::to_json`].
    /// `shift`: turned only by yaw (`yaw / 360`), the case mapped by a plain shift
    /// ([`ViewProjection::flat`]); `None` otherwise, including once [`ViewProjection::rotated`].
    Latlong { rot: Rot, ox: f64, oy: f64, pw: f64, ph: f64, src: [f64; 7], shift: Option<f64> },
}

/// A camera looking through a `w` × `h` pixel view (the view's centre is the optical axis), or
/// a rotated latlong ([`ViewProjection::latlong`]).
#[derive(Clone, Copy, Debug)]
pub struct ViewProjection {
    pub cam: Camera,
    pub w: f64,
    pub h: f64,
    basis: [[f64; 3]; 3],
    /// tan(fov / 2) / (h / 2): view-plane units per view pixel.
    k: f64,
    mode: Mode,
    /// Shown mirrored left to right (a perspective view only): see [`Self::mirrored`].
    mirror: bool,
    /// A perspective view turned about its view direction (degrees): see [`Self::rolled`].
    roll: f64,
}

impl ViewProjection {
    pub fn new(cam: Camera, w: f64, h: f64) -> Self {
        let cam = cam.normalized();
        let (w, h) = (w.max(1.0), h.max(1.0));
        let k = (cam.fov.to_radians() / 2.0).tan() / (h / 2.0);
        ViewProjection { cam, w, h, basis: cam.basis(), k, mode: Mode::Perspective, mirror: false, roll: 0.0 }
    }

    /// A rotated latlong view `w` × `h` pixels: an `iw` × `ih` panorama turned by `yaw`,
    /// `pitch` and `roll` (degrees), drawn at `scale` view pixels per document pixel, centred
    /// horizontally and with document row `center_v` at the view's middle.
    #[allow(clippy::too_many_arguments)]
    pub fn latlong(yaw: f64, pitch: f64, roll: f64, w: f64, h: f64, iw: f64, ih: f64, scale: f64, center_v: f64) -> Self {
        let f = |v: f64, d: f64| if v.is_finite() { v } else { d };
        let (w, h) = (f(w, 1.0).max(1.0), f(h, 1.0).max(1.0));
        let (iw, ih) = (f(iw, 2.0).max(1.0), f(ih, 1.0).max(1.0));
        // Fit the whole panorama when no zoom is given.
        let fit = (w / iw).min(h / ih);
        let scale = f(scale, fit);
        let scale = if scale > 0.0 { scale.clamp(1e-4, 64.0) } else { fit };
        let center_v = f(center_v, ih / 2.0).clamp(0.0, ih);
        let (yaw, pitch, roll) = (wrap_deg(f(yaw, 0.0)), f(pitch, 0.0).clamp(-90.0, 90.0), wrap_deg(f(roll, 0.0)));
        let rot = latlong_rotation(yaw, pitch, roll);
        let (pw, ph) = (iw * scale, ih * scale);
        let cam = Camera { yaw, pitch, fov: 90.0 }.normalized();
        let mode = Mode::Latlong {
            rot,
            ox: w / 2.0 - pw / 2.0,
            oy: h / 2.0 - center_v * scale,
            pw,
            ph,
            src: [yaw, pitch, roll, scale, center_v, iw, ih],
            shift: (pitch == 0.0 && roll == 0.0).then_some(yaw / 360.0),
        };
        ViewProjection { cam, w, h, basis: rolled_basis(yaw, pitch, roll), k: 1.0, mode, mirror: false, roll: 0.0 }
    }

    /// The view described by a `"projection"` object of the projected commands: `{"yaw",
    /// "pitch", "fov"}` for the perspective camera, or `{"kind": "latlong", "yaw", "pitch",
    /// "roll", "scale", "centerY", "docWidth", "docHeight"}` for a rotated latlong; `w` × `h`
    /// view pixels.
    pub fn from_json(q: &serde_json::Value, w: f64, h: f64) -> Self {
        let g = |k: &str, d: f64| q.get(k).and_then(serde_json::Value::as_f64).unwrap_or(d);
        if q.get("kind").and_then(serde_json::Value::as_str) == Some("latlong") {
            let (iw, ih) = (g("docWidth", 2.0), g("docHeight", 1.0));
            return Self::latlong(g("yaw", 0.0), g("pitch", 0.0), g("roll", 0.0), w, h, iw, ih, g("scale", 0.0), g("centerY", ih / 2.0));
        }
        let mirror = q.get("mirror").and_then(serde_json::Value::as_bool).unwrap_or(false);
        Self::new(Camera { yaw: g("yaw", 0.0), pitch: g("pitch", 0.0), fov: g("fov", 90.0) }, w, h).rolled(g("roll", 0.0)).mirrored(mirror)
    }

    /// This perspective view turned `roll` degrees about its view direction (positive turns the
    /// picture clockwise, as [`rolled_basis`]): a shot camera looked through with its roll. A
    /// rotated latlong is unchanged (it has its own roll).
    pub fn rolled(mut self, roll: f64) -> Self {
        if !matches!(self.mode, Mode::Perspective) || !roll.is_finite() {
            return self;
        }
        let roll = wrap_deg(roll);
        self.basis = rolled_basis(self.cam.yaw, self.cam.pitch, roll);
        if self.mirror {
            self.basis[1] = self.basis[1].map(|v| -v);
        }
        self.roll = roll;
        self
    }

    /// This perspective view mirrored left to right when `on`: what a camera inside a sphere
    /// textured with the latlong sees in Nuke (its Sphere shows the panorama mirrored from
    /// inside), so a shot camera looked through matches its plate. The right axis turns round;
    /// a rotated latlong is unchanged.
    pub fn mirrored(mut self, on: bool) -> Self {
        if on && !self.mirror && matches!(self.mode, Mode::Perspective) {
            self.basis[1] = self.basis[1].map(|v| -v);
            self.mirror = true;
        }
        self
    }

    /// Whether this view is shown mirrored ([`Self::mirrored`]).
    pub fn is_mirrored(&self) -> bool {
        self.mirror
    }

    /// The `"projection"` object [`Self::from_json`] reads back as this view.
    pub fn to_json(&self) -> serde_json::Value {
        match self.mode {
            Mode::Latlong { src: [yaw, pitch, roll, scale, cy, iw, ih], .. } => serde_json::json!({
                "kind": "latlong", "yaw": yaw, "pitch": pitch, "roll": roll, "scale": scale,
                "centerY": cy, "docWidth": iw, "docHeight": ih, "width": self.w, "height": self.h,
            }),
            Mode::Perspective => {
                let mut j = serde_json::json!({"yaw": self.cam.yaw, "pitch": self.cam.pitch, "fov": self.cam.fov, "width": self.w, "height": self.h});
                if self.mirror {
                    j["mirror"] = serde_json::json!(true);
                }
                if self.roll != 0.0 {
                    j["roll"] = serde_json::json!(self.roll);
                }
                j
            }
        }
    }

    /// This view drawn into `w` × `h` pixels instead (the same field of view, or the latlong at
    /// the same place, scaled).
    pub fn resized(&self, w: f64, h: f64) -> Self {
        match self.mode {
            Mode::Latlong { src: [yaw, pitch, roll, scale, cy, iw, ih], .. } => Self::latlong(yaw, pitch, roll, w, h, iw, ih, scale * w / self.w, cy),
            Mode::Perspective => Self::new(self.cam, w, h).rolled(self.roll).mirrored(self.mirror),
        }
    }

    /// A key that changes whenever the view's mapping does (for caches of view-space work).
    pub fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let src = match self.mode {
            Mode::Latlong { src, .. } => src,
            Mode::Perspective => [self.cam.yaw, self.cam.pitch, self.cam.fov, self.roll, 0.0, 0.0, if self.mirror { -2.0 } else { -1.0 }],
        };
        for v in src.iter().chain([self.w, self.h].iter()) {
            v.to_bits().hash(&mut h);
        }
        h.finish()
    }

    /// Whether this is a rotated latlong view.
    pub fn is_latlong(&self) -> bool {
        matches!(self.mode, Mode::Latlong { .. })
    }

    /// A rotated latlong's rotation (see [`latlong_rotation`]).
    pub fn latlong_rot(&self) -> Option<Rot> {
        match self.mode {
            Mode::Latlong { rot, .. } => Some(rot),
            Mode::Perspective => None,
        }
    }

    /// A rotated latlong's drawn panorama: top-left (x, y) and size in view pixels.
    pub fn latlong_rect(&self) -> Option<[f64; 4]> {
        match self.mode {
            Mode::Latlong { ox, oy, pw, ph, .. } => Some([ox, oy, pw, ph]),
            Mode::Perspective => None,
        }
    }

    /// The unit world direction through view pixel position (x, y).
    pub fn view_to_dir(&self, x: f64, y: f64) -> [f64; 3] {
        if let Mode::Latlong { rot: q, ox, oy, pw, ph, .. } = self.mode {
            return rot(&q, equirect_to_dir(x - ox, y - oy, pw, ph));
        }
        let [f, r, u] = self.basis;
        let dx = (x - self.w / 2.0) * self.k;
        let dy = -(y - self.h / 2.0) * self.k;
        normalize([f[0] + dx * r[0] + dy * u[0], f[1] + dx * r[1] + dy * u[1], f[2] + dx * r[2] + dy * u[2]])
    }

    /// The view pixel position world direction `d` projects to, `None` behind the camera (a
    /// rotated latlong shows every direction).
    pub fn dir_to_view(&self, d: [f64; 3]) -> Option<[f64; 2]> {
        if let Mode::Latlong { rot: q, ox, oy, pw, ph, .. } = self.mode {
            // The inverse rotation is the transpose.
            let local = [
                q[0][0] * d[0] + q[1][0] * d[1] + q[2][0] * d[2],
                q[0][1] * d[0] + q[1][1] * d[1] + q[2][1] * d[2],
                q[0][2] * d[0] + q[1][2] * d[1] + q[2][2] * d[2],
            ];
            let [u, v] = dir_to_equirect(local, pw, ph);
            return Some([ox + u, oy + v]);
        }
        let [f, r, u] = self.basis;
        let z = dot(d, f);
        if z <= 1e-6 {
            return None;
        }
        let (x, y) = (dot(d, r) / z, dot(d, u) / z);
        Some([self.w / 2.0 + x / self.k, self.h / 2.0 - y / self.k])
    }

    /// View pixel position (x, y) → equirect pixel position in a `iw` × `ih` image.
    pub fn view_to_equirect(&self, x: f64, y: f64, iw: f64, ih: f64) -> [f64; 2] {
        if let Some([ox, oy, pw, ph, shift]) = self.flat() {
            // A latlong turned only about the vertical: a shift, no trigonometry.
            return [(((x - ox) / pw + shift).rem_euclid(1.0) * iw).rem_euclid(iw), ((y - oy) / ph).clamp(0.0, 1.0) * ih];
        }
        dir_to_equirect(self.view_to_dir(x, y), iw, ih)
    }

    /// Equirect pixel position → view pixel position (`None` behind the camera).
    pub fn equirect_to_view(&self, u: f64, v: f64, iw: f64, ih: f64) -> Option<[f64; 2]> {
        if let Some([ox, oy, pw, ph, shift]) = self.flat() {
            return Some([ox + (u / iw - shift).rem_euclid(1.0) * pw, oy + (v / ih).clamp(0.0, 1.0) * ph]);
        }
        self.dir_to_view(equirect_to_dir(u, v, iw, ih))
    }

    /// A rotated latlong turned only by yaw (no pitch, no roll): its drawn panorama `[ox, oy,
    /// pw, ph]` and the yaw as a fraction of a turn. The mapping is then a horizontal shift, so
    /// the hot paths (a stroke's write-back on a 16K plate) skip the trigonometry.
    fn flat(&self) -> Option<[f64; 5]> {
        match self.mode {
            // Not `src`: a view `rotated` for the Clone Stamp's source keeps the `src` it was
            // made from, but no longer maps by the shift.
            Mode::Latlong { ox, oy, pw, ph, shift: Some(shift), .. } => Some([ox, oy, pw, ph, shift]),
            _ => None,
        }
    }
}

impl ViewProjection {
    /// This view with its camera turned by rotation `q` (row-major 3×3): view pixel `p` looks
    /// along `q · view_to_dir(p)`. The Clone Stamp samples through it, so the source shows
    /// undistorted where the stroke is.
    pub fn rotated(&self, q: &Rot) -> ViewProjection {
        let [f, r, u] = self.basis;
        let mode = match self.mode {
            Mode::Latlong { rot: m, ox, oy, pw, ph, src, .. } => Mode::Latlong { rot: mul(q, &m), ox, oy, pw, ph, src, shift: None },
            Mode::Perspective => Mode::Perspective,
        };
        ViewProjection { basis: [rot(q, f), rot(q, r), rot(q, u)], mode, ..*self }
    }
}

/// A rotation of the sphere, row-major.
pub type Rot = [[f64; 3]; 3];

pub const IDENTITY: Rot = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// `q · v`.
pub fn rot(q: &Rot, v: [f64; 3]) -> [f64; 3] {
    [dot(q[0], v), dot(q[1], v), dot(q[2], v)]
}

/// The smallest rotation taking unit direction `a` to unit direction `b` (Rodrigues). Opposite
/// directions turn half way round an axis perpendicular to `a`.
pub fn rotation_between(a: [f64; 3], b: [f64; 3]) -> Rot {
    let (a, b) = (normalize(a), normalize(b));
    let c = dot(a, b);
    let mut k = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let mut s = dot(k, k).sqrt();
    if s < 1e-12 {
        if c > 0.0 {
            return IDENTITY;
        }
        // 180°: any perpendicular axis.
        let t = if a[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
        k = normalize([a[1] * t[2] - a[2] * t[1], a[2] * t[0] - a[0] * t[2], a[0] * t[1] - a[1] * t[0]]);
        s = 0.0;
    } else {
        k = [k[0] / s, k[1] / s, k[2] / s];
    }
    let v = 1.0 - c;
    let [x, y, z] = k;
    [
        [c + x * x * v, x * y * v - z * s, x * z * v + y * s],
        [y * x * v + z * s, c + y * y * v, y * z * v - x * s],
        [z * x * v - y * s, z * y * v + x * s, c + z * z * v],
    ]
}

/// A rotation from `"rotation"`'s 9 numbers (row-major); `None` unless it is finite and close to
/// orthonormal.
pub fn rot_from_slice(v: &[f64]) -> Option<Rot> {
    if v.len() != 9 || !v.iter().all(|x| x.is_finite()) {
        return None;
    }
    let q = [[v[0], v[1], v[2]], [v[3], v[4], v[5]], [v[6], v[7], v[8]]];
    for i in 0..3 {
        for j in 0..3 {
            let d = dot(q[i], q[j]) - if i == j { 1.0 } else { 0.0 };
            if d.abs() > 1e-3 {
                return None;
            }
        }
    }
    Some(q)
}

/// `a · b`.
pub fn mul(a: &Rot, b: &Rot) -> Rot {
    let mut o = [[0.0; 3]; 3];
    for (i, row) in o.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    o
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(a: [f64; 3]) -> [f64; 3] {
    let n = dot(a, a).sqrt();
    if n > 0.0 { [a[0] / n, a[1] / n, a[2] / n] } else { [0.0, 0.0, 1.0] }
}

/// Unit direction → equirect pixel position; `u` in [0, iw), `v` in [0, ih].
pub fn dir_to_equirect(d: [f64; 3], iw: f64, ih: f64) -> [f64; 2] {
    let lon = d[0].atan2(d[2]);
    let lat = d[1].clamp(-1.0, 1.0).asin();
    let u = ((lon / TAU + 0.5) * iw).rem_euclid(iw);
    let v = (0.5 - lat / PI) * ih;
    [u, v]
}

/// Equirect pixel position → unit direction. `u` wraps; `v` is clamped to the poles.
pub fn equirect_to_dir(u: f64, v: f64, iw: f64, ih: f64) -> [f64; 3] {
    let lon = (u / iw - 0.5) * TAU;
    let lat = ((0.5 - v / ih) * PI).clamp(-FRAC_PI_2, FRAC_PI_2);
    let (sl, cl) = lat.sin_cos();
    [cl * lon.sin(), sl, cl * lon.cos()]
}

/// The equirect pixel columns and rows a view-space rectangle `[x0, y0, x1, y1]` can touch, as
/// one or two half-open pixel rects `[u0, v0, u1, v1]` (two when it straddles the ±180° seam,
/// the full width when it contains a pole), padded by `pad` pixels.
pub fn view_rect_to_equirect(p: &ViewProjection, r: [f64; 4], iw: u32, ih: u32, pad: f64) -> Vec<[i64; 4]> {
    let (fw, fh) = (iw as f64, ih as f64);
    if let Some([ox, oy, pw, ph, shift]) = p.flat() {
        // A latlong turned only by yaw: the rect maps straight across (the poles are just its
        // top and bottom rows here), split where it crosses the seam.
        let v0 = ((((r[1] - oy) / ph).clamp(0.0, 1.0) * fh - pad).floor() as i64).max(0);
        let v1 = ((((r[3] - oy) / ph).clamp(0.0, 1.0) * fh + pad).ceil() as i64).min(ih as i64);
        let a = (((r[0] - ox) / pw + shift) * fw - pad).floor() as i64;
        let b = (((r[2] - ox) / pw + shift) * fw + pad).ceil() as i64;
        let w = iw as i64;
        if v1 <= v0 {
            return Vec::new();
        }
        if b - a >= w {
            return vec![[0, v0, w, v1]];
        }
        let (a, b) = (a.rem_euclid(w), a.rem_euclid(w) + (b - a));
        return if b <= w { vec![[a, v0, b, v1]] } else { vec![[a, v0, w, v1], [0, v0, b - w, v1]] };
    }
    let n = 24;
    let mut us = Vec::with_capacity((n + 1) * (n + 1));
    let (mut vmin, mut vmax) = (f64::MAX, f64::MIN);
    for j in 0..=n {
        for i in 0..=n {
            let x = r[0] + (r[2] - r[0]) * i as f64 / n as f64;
            let y = r[1] + (r[3] - r[1]) * j as f64 / n as f64;
            let [u, v] = p.view_to_equirect(x, y, fw, fh);
            us.push(u);
            vmin = vmin.min(v);
            vmax = vmax.max(v);
        }
    }
    // The grid spacing in equirect pixels bounds what lies between samples.
    let step = {
        let a = p.view_to_equirect(r[0], r[1], fw, fh);
        let b = p.view_to_equirect(r[0] + (r[2] - r[0]) / n as f64, r[1] + (r[3] - r[1]) / n as f64, fw, fh);
        let du = (a[0] - b[0]).abs().min(fw - (a[0] - b[0]).abs());
        du.max((a[1] - b[1]).abs())
    };
    let pad = pad + step * 2.0;
    let inside = |d: [f64; 3]| p.dir_to_view(d).is_some_and(|[x, y]| x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3]);
    let north = inside([0.0, 1.0, 0.0]);
    let south = inside([0.0, -1.0, 0.0]);
    if north {
        vmin = 0.0;
    }
    if south {
        vmax = fh;
    }
    let v0 = ((vmin - pad).floor() as i64).max(0);
    let v1 = ((vmax + pad).ceil() as i64).min(ih as i64);
    if north || south || us.is_empty() {
        return vec![[0, v0, iw as i64, v1]];
    }
    // The shortest arc holding every column: the complement of the largest gap between them.
    us.sort_by(f64::total_cmp);
    let mut gap = (us[0] + fw - us[us.len() - 1], 0usize);
    for k in 1..us.len() {
        let g = us[k] - us[k - 1];
        if g > gap.0 {
            gap = (g, k);
        }
    }
    let start = us[gap.1];
    let len = fw - gap.0;
    if len + 2.0 * pad >= fw {
        return vec![[0, v0, iw as i64, v1]];
    }
    let a = (start - pad).floor() as i64;
    let b = (start + len + pad).ceil() as i64;
    let w = iw as i64;
    let mut out = Vec::new();
    let (a, b) = (a.rem_euclid(w), a.rem_euclid(w) + (b - a));
    if b <= w {
        out.push([a, v0, b, v1]);
    } else {
        out.push([a, v0, w, v1]);
        out.push([0, v0, b - w, v1]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rolled_view_turns_about_its_centre_and_keeps_its_roll() {
        let p = ViewProjection::new(Camera { yaw: 20.0, pitch: 15.0, fov: 60.0 }, 800.0, 600.0);
        let r = p.rolled(90.0);
        // The centre looks the same way; turned a quarter, the view's up is the plain view's
        // right: the pixel above the centre shows what was right of it.
        assert_eq!(r.view_to_dir(400.0, 300.0), p.view_to_dir(400.0, 300.0));
        let up = r.view_to_dir(400.0, 200.0);
        let right = p.view_to_dir(500.0, 300.0);
        assert!(up.iter().zip(&right).all(|(a, b)| (a - b).abs() < 1e-9), "{up:?} {right:?}");
        let back = r.dir_to_view(up).unwrap();
        assert!((back[0] - 400.0).abs() < 1e-9 && (back[1] - 200.0).abs() < 1e-9);
        // Kept through JSON, resizing and the key; with a mirror both hold, whichever first.
        let j = ViewProjection::from_json(&r.to_json(), 800.0, 600.0);
        assert!(j.key() == r.key() && r.key() != p.key());
        assert_eq!(j.view_to_dir(123.0, 456.0), r.view_to_dir(123.0, 456.0));
        let half = r.resized(400.0, 300.0).view_to_dir(200.0, 100.0);
        assert!(half.iter().zip(&up).all(|(a, b)| (a - b).abs() < 1e-12));
        let a = p.rolled(30.0).mirrored(true);
        let b = p.mirrored(true).rolled(30.0);
        assert_eq!(a.view_to_dir(100.0, 50.0), b.view_to_dir(100.0, 50.0));
        assert!(b.is_mirrored());
        assert_eq!(ViewProjection::from_json(&a.to_json(), 800.0, 600.0).view_to_dir(100.0, 50.0), a.view_to_dir(100.0, 50.0));
        // No roll writes no key, as before.
        assert!(p.to_json().get("roll").is_none());
    }

    #[test]
    fn a_mirrored_view_shows_the_same_direction_left_for_right() {
        let p = ViewProjection::new(Camera { yaw: 30.0, pitch: 10.0, fov: 60.0 }, 800.0, 600.0);
        let m = p.mirrored(true);
        assert!(m.is_mirrored() && !p.is_mirrored());
        // The centre looks the same way; a pixel left of it looks where the plain view's
        // pixel as far right does, and back.
        assert_eq!(m.view_to_dir(400.0, 300.0), p.view_to_dir(400.0, 300.0));
        let d = m.view_to_dir(250.0, 200.0);
        let q = p.view_to_dir(550.0, 200.0);
        assert!(d.iter().zip(&q).all(|(a, b)| (a - b).abs() < 1e-12));
        let back = m.dir_to_view(d).unwrap();
        assert!((back[0] - 250.0).abs() < 1e-9 && (back[1] - 200.0).abs() < 1e-9);
        // It survives JSON, resizing and the key; mirroring twice is still mirrored once.
        let j = ViewProjection::from_json(&m.to_json(), 800.0, 600.0);
        assert!(j.is_mirrored() && j.key() == m.key() && m.key() != p.key());
        assert!(m.resized(400.0, 300.0).is_mirrored());
        assert_eq!(m.mirrored(true).view_to_dir(250.0, 200.0), d);
        assert!(!ViewProjection::from_json(&p.to_json(), 800.0, 600.0).is_mirrored());
        // A rotated latlong isn't mirrored.
        assert!(!ViewProjection::latlong(0.0, 0.0, 0.0, 800.0, 400.0, 720.0, 360.0, 0.0, 180.0).mirrored(true).is_mirrored());
    }

    fn close(a: f64, b: f64, e: f64) -> bool {
        (a - b).abs() <= e
    }

    #[test]
    fn a_narrow_field_of_view_still_maps_single_pixels() {
        // Zoomed far in on a 16K latlong: neighbouring view pixels land a small, even step apart.
        let p = ViewProjection::new(Camera { yaw: 30.0, pitch: 10.0, fov: MIN_FOV }, 1600.0, 1300.0);
        let (iw, ih) = (16384.0, 8192.0);
        let a = p.view_to_equirect(800.0, 650.0, iw, ih);
        let b = p.view_to_equirect(801.0, 650.0, iw, ih);
        let c = p.view_to_equirect(802.0, 650.0, iw, ih);
        let (d1, d2) = (b[0] - a[0], c[0] - b[0]);
        assert!(d1 > 0.0 && d1 < 0.05 && (d1 - d2).abs() < 1e-6, "{d1} {d2}");
        // And back.
        let v = p.equirect_to_view(b[0], b[1], iw, ih).unwrap();
        assert!((v[0] - 801.0).abs() < 1e-4 && (v[1] - 650.0).abs() < 1e-4, "{v:?}");
    }

    #[test]
    fn view_centre_looks_along_yaw_and_pitch() {
        let (iw, ih) = (20000.0, 10000.0);
        let p = ViewProjection::new(Camera { yaw: 0.0, pitch: 0.0, fov: 90.0 }, 1000.0, 800.0);
        let [u, v] = p.view_to_equirect(500.0, 400.0, iw, ih);
        assert!(close(u, 10000.0, 1e-6) && close(v, 5000.0, 1e-6), "{u} {v}");
        let p = ViewProjection::new(Camera { yaw: 90.0, pitch: 45.0, fov: 60.0 }, 1000.0, 800.0);
        let [u, v] = p.view_to_equirect(500.0, 400.0, iw, ih);
        assert!(close(u, 15000.0, 1e-6) && close(v, 2500.0, 1e-6), "{u} {v}");
    }

    #[test]
    fn fov_spans_the_view_height() {
        // A 90° vertical FOV: the top edge's centre is 45° up.
        let p = ViewProjection::new(Camera::default(), 1000.0, 800.0);
        let [_, v] = p.view_to_equirect(500.0, 0.0, 3600.0, 1800.0);
        assert!(close(v, 900.0 - 450.0, 1e-6), "{v}");
    }

    #[test]
    fn round_trip_view_equirect_view() {
        let (iw, ih) = (32768.0, 16384.0);
        for cam in [
            Camera { yaw: 0.0, pitch: 0.0, fov: 90.0 },
            Camera { yaw: 179.0, pitch: 10.0, fov: 70.0 },
            Camera { yaw: -135.0, pitch: -80.0, fov: 120.0 },
            Camera { yaw: 33.0, pitch: 89.0, fov: 30.0 },
        ] {
            let p = ViewProjection::new(cam, 1600.0, 900.0);
            for &(x, y) in &[(0.0, 0.0), (1600.0, 900.0), (800.0, 450.0), (123.4, 777.7), (1500.0, 20.0)] {
                let [u, v] = p.view_to_equirect(x, y, iw, ih);
                assert!((0.0..iw).contains(&u) && (0.0..=ih).contains(&v));
                let [bx, by] = p.equirect_to_view(u, v, iw, ih).expect("in front");
                assert!(close(bx, x, 1e-5) && close(by, y, 1e-5), "{cam:?} ({x},{y}) -> ({u},{v}) -> ({bx},{by})");
            }
        }
    }

    #[test]
    fn round_trip_direction_equirect_direction() {
        for &d in &[[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [-0.3, 0.5, -0.8], [0.0, -0.999, 0.01]] {
            let d = normalize(d);
            let [u, v] = dir_to_equirect(d, 4096.0, 2048.0);
            let e = equirect_to_dir(u, v, 4096.0, 2048.0);
            for i in 0..3 {
                assert!(close(d[i], e[i], 1e-9), "{d:?} {e:?}");
            }
        }
    }

    #[test]
    fn seam_wraps_continuously() {
        // Looking at 180°: the view centre is the image's left/right edge, and a pixel either
        // side of it lands at opposite ends of the image.
        let (iw, ih) = (20000.0, 10000.0);
        let p = ViewProjection::new(Camera { yaw: 180.0, pitch: 0.0, fov: 90.0 }, 1000.0, 1000.0);
        let [l, _] = p.view_to_equirect(499.0, 500.0, iw, ih);
        let [r, _] = p.view_to_equirect(501.0, 500.0, iw, ih);
        assert!(l > iw - 50.0 && r < 50.0, "{l} {r}");
        // Equirect u and u + width are the same direction.
        let a = equirect_to_dir(10.0, 3000.0, iw, ih);
        let b = equirect_to_dir(10.0 + iw, 3000.0, iw, ih);
        assert!((0..3).all(|i| close(a[i], b[i], 1e-9)));
        // The dirty rect across the seam splits in two.
        let rects = view_rect_to_equirect(&p, [450.0, 450.0, 550.0, 550.0], 20000, 10000, 1.0);
        assert_eq!(rects.len(), 2, "{rects:?}");
        assert!(rects.iter().any(|r| r[0] == 0) && rects.iter().any(|r| r[2] == 20000), "{rects:?}");
    }

    #[test]
    fn rotation_between_maps_a_to_b_and_is_orthonormal() {
        for (a, b) in
            [([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]), ([0.3, 0.4, -0.8], [-0.2, 0.9, 0.1]), ([0.0, 1.0, 0.0], [0.0, -1.0, 0.0]), ([1.0, 0.0, 0.0], [1.0, 0.0, 0.0])]
        {
            let q = rotation_between(a, b);
            let m = rot(&q, normalize(a));
            let b = normalize(b);
            assert!((0..3).all(|i| close(m[i], b[i], 1e-9)), "{a:?}→{b:?}: {m:?}");
            assert!(rot_from_slice(&q.concat()).is_some(), "orthonormal");
        }
    }

    #[test]
    fn latlong_at_zero_is_the_document() {
        // No rotation, one view pixel per document pixel, the view the document's size: every
        // view pixel is the same document pixel.
        let (iw, ih) = (4096.0, 2048.0);
        let p = ViewProjection::latlong(0.0, 0.0, 0.0, iw, ih, iw, ih, 1.0, ih / 2.0);
        for &(x, y) in &[(0.5, 0.5), (2048.0, 1024.0), (100.25, 1900.75), (4095.5, 7.0)] {
            let [u, v] = p.view_to_equirect(x, y, iw, ih);
            assert!(close(u, x, 1e-6) && close(v, y, 1e-6), "({x},{y}) -> ({u},{v})");
        }
    }

    #[test]
    fn latlong_centre_looks_where_the_perspective_camera_looks() {
        for (yaw, pitch, roll) in [(0.0, 0.0, 0.0), (90.0, 30.0, 0.0), (-150.0, -45.0, 20.0), (179.0, 80.0, -90.0)] {
            let p = ViewProjection::latlong(yaw, pitch, roll, 1200.0, 700.0, 8192.0, 4096.0, 0.0, f64::NAN);
            let c = p.view_to_dir(600.0, 350.0);
            let f = ViewProjection::new(Camera { yaw, pitch, fov: 60.0 }, 100.0, 100.0).view_to_dir(50.0, 50.0);
            assert!((0..3).all(|i| close(c[i], f[i], 1e-9)), "{yaw} {pitch} {roll}: {c:?} vs {f:?}");
        }
    }

    #[test]
    fn latlong_round_trips_and_rotation_is_orthonormal() {
        let (iw, ih) = (16384.0, 8192.0);
        for (yaw, pitch, roll) in [(0.0, 0.0, 0.0), (37.0, -12.0, 5.0), (180.0, 90.0, 45.0), (-90.0, -89.0, 170.0)] {
            assert!(rot_from_slice(&latlong_rotation(yaw, pitch, roll).concat()).is_some());
            let p = ViewProjection::latlong(yaw, pitch, roll, 1600.0, 900.0, iw, ih, 0.4, 3000.0);
            for &(x, y) in &[(800.0, 450.0), (10.0, 20.0), (1590.0, 880.0), (333.3, 444.4)] {
                let [u, v] = p.view_to_equirect(x, y, iw, ih);
                let [bx, by] = p.equirect_to_view(u, v, iw, ih).expect("latlong shows every direction");
                assert!(close(bx, x, 1e-4) && close(by, y, 1e-4), "{yaw} {pitch} {roll}: ({x},{y}) -> ({u},{v}) -> ({bx},{by})");
            }
        }
    }

    #[test]
    fn latlong_yaw_moves_the_seam_to_the_middle() {
        // Yaw 180: the view's centre column is the document's ±180° seam.
        let (iw, ih) = (4000.0, 2000.0);
        let p = ViewProjection::latlong(180.0, 0.0, 0.0, iw, ih, iw, ih, 1.0, ih / 2.0);
        let [l, _] = p.view_to_equirect(1999.0, 1000.0, iw, ih);
        let [r, _] = p.view_to_equirect(2001.0, 1000.0, iw, ih);
        assert!(l > iw - 5.0 && r < 5.0, "{l} {r}");
        // And a dab there touches both edges of the document.
        let rects = view_rect_to_equirect(&p, [1990.0, 990.0, 2010.0, 1010.0], 4000, 2000, 1.0);
        assert_eq!(rects.len(), 2, "{rects:?}");
    }

    #[test]
    fn latlong_yaw_only_fast_path_matches_the_sphere() {
        let (iw, ih) = (16384.0, 8192.0);
        for yaw in [0.0, 37.5, -120.0, 180.0] {
            let p = ViewProjection::latlong(yaw, 0.0, 0.0, 1600.0, 900.0, iw, ih, 0.3, 3000.0);
            assert!(p.flat().is_some());
            for &(x, y) in &[(800.0, 450.0), (3.0, 7.0), (1599.0, 899.0), (420.5, 13.25)] {
                let fast = p.view_to_equirect(x, y, iw, ih);
                let slow = dir_to_equirect(p.view_to_dir(x, y), iw, ih);
                let du = (fast[0] - slow[0]).abs();
                assert!(du.min(iw - du) < 1e-6 && close(fast[1], slow[1], 1e-6), "{yaw} ({x},{y}): {fast:?} vs {slow:?}");
                let back = p.equirect_to_view(fast[0], fast[1], iw, ih).unwrap();
                let sb = p.dir_to_view(equirect_to_dir(fast[0], fast[1], iw, ih)).unwrap();
                assert!(close(back[0], sb[0], 1e-6) && close(back[1], sb[1], 1e-6), "{back:?} vs {sb:?}");
            }
            // A rect near the top stays its own columns, not the whole width.
            let rects = view_rect_to_equirect(&p, [700.0, 40.0, 760.0, 80.0], iw as u32, ih as u32, 1.0);
            let cols: i64 = rects.iter().map(|q| q[2] - q[0]).sum();
            assert!(cols < 1000, "{rects:?}");
        }
        assert!(ViewProjection::latlong(10.0, 5.0, 0.0, 100.0, 100.0, 200.0, 100.0, 0.0, 50.0).flat().is_none());
        // The Clone Stamp's source view: a yaw-only view turned by the source rotation samples
        // through that rotation, not the shift (the clone painted its own pixels back).
        let p = ViewProjection::latlong(20.0, 0.0, 0.0, 1600.0, 900.0, iw, ih, 0.1, 4096.0);
        let q = rotation_between(p.view_to_dir(800.0, 450.0), p.view_to_dir(600.0, 300.0));
        let r = p.rotated(&q);
        assert!(r.flat().is_none());
        let got = r.view_to_equirect(800.0, 450.0, iw, ih);
        let want = dir_to_equirect(rot(&q, p.view_to_dir(800.0, 450.0)), iw, ih);
        let du = (got[0] - want[0]).abs();
        assert!(du.min(iw - du) < 1e-6 && close(got[1], want[1], 1e-6), "{got:?} vs {want:?}");
        let src = p.view_to_equirect(600.0, 300.0, iw, ih);
        assert!((got[0] - src[0]).abs() < 1e-3 && (got[1] - src[1]).abs() < 1e-3, "{got:?} vs {src:?}");
    }

    #[test]
    fn latlong_from_json_and_rotated() {
        let q = serde_json::json!({"kind": "latlong", "yaw": 30.0, "pitch": 10.0, "roll": 5.0, "scale": 0.5, "centerY": 900.0, "docWidth": 4000.0, "docHeight": 2000.0});
        let p = ViewProjection::from_json(&q, 1000.0, 800.0);
        let d = ViewProjection::latlong(30.0, 10.0, 5.0, 1000.0, 800.0, 4000.0, 2000.0, 0.5, 900.0);
        assert!(p.is_latlong() && p.latlong_rect() == d.latlong_rect());
        let a = p.view_to_dir(123.0, 456.0);
        let b = d.view_to_dir(123.0, 456.0);
        assert!((0..3).all(|i| close(a[i], b[i], 1e-12)));
        // Turning the view by q turns every direction by q.
        let q = rotation_between([0.0, 0.0, 1.0], [0.3, 0.2, 0.9]);
        let t = p.rotated(&q);
        let (x, y) = (321.0, 210.0);
        let want = rot(&q, p.view_to_dir(x, y));
        let got = t.view_to_dir(x, y);
        assert!((0..3).all(|i| close(want[i], got[i], 1e-9)), "{want:?} {got:?}");
        // It writes itself back out.
        let back = ViewProjection::from_json(&p.to_json(), p.w, p.h);
        assert!(back.latlong_rect() == p.latlong_rect() && back.latlong_rot() == p.latlong_rot());
        // The perspective form still parses.
        assert!(!ViewProjection::from_json(&serde_json::json!({"yaw": 1.0}), 10.0, 10.0).is_latlong());
    }

    #[test]
    fn wrap_and_clamp() {
        assert_eq!(wrap_deg(190.0), -170.0);
        assert_eq!(wrap_deg(-180.0), 180.0);
        assert_eq!(wrap_deg(540.0), 180.0);
        let c = Camera { yaw: 725.0, pitch: 120.0, fov: 0.1 }.normalized();
        assert!(close(c.yaw, 5.0, 1e-9) && c.pitch == MAX_PITCH && c.fov == MIN_FOV);
    }

    #[test]
    fn pole_in_view_covers_full_width() {
        let p = ViewProjection::new(Camera { yaw: 0.0, pitch: 89.0, fov: 60.0 }, 800.0, 800.0);
        let rects = view_rect_to_equirect(&p, [350.0, 350.0, 450.0, 450.0], 4096, 2048, 1.0);
        assert_eq!(rects.len(), 1);
        assert_eq!((rects[0][0], rects[0][1], rects[0][2]), (0, 0, 4096), "{rects:?}");
    }

    #[test]
    fn dirty_rect_contains_every_pixel_of_the_view_rect() {
        let (iw, ih) = (8000u32, 4000u32);
        let p = ViewProjection::new(Camera { yaw: 40.0, pitch: 30.0, fov: 80.0 }, 1200.0, 800.0);
        let r = [100.0, 200.0, 700.0, 650.0];
        let rects = view_rect_to_equirect(&p, r, iw, ih, 0.0);
        for j in 0..=40 {
            for i in 0..=40 {
                let x = r[0] + (r[2] - r[0]) * i as f64 / 40.0;
                let y = r[1] + (r[3] - r[1]) * j as f64 / 40.0;
                let [u, v] = p.view_to_equirect(x, y, iw as f64, ih as f64);
                assert!(rects.iter().any(|q| u >= q[0] as f64 && u <= q[2] as f64 && v >= q[1] as f64 && v <= q[3] as f64), "({u},{v}) not in {rects:?}");
            }
        }
    }
}

//! A shot camera read from a file (Nuke's `.chan` export) and what it sees of a latlong:
//! Window › Spherical › Camera Coverage Map.
//!
//! Conventions, as Nuke has them: Y up, right-handed, the camera looking down −Z with +X to its
//! right; rotations in degrees, applied in the camera's rotation order (Nuke's default ZXY: about
//! Z first, then X, then Y, all about the world axes). A latlong direction in PhotoCraft
//! ([`crate::equirect::equirect_to_dir`]: +Z at the middle column, +X to its right, +Y up) is the
//! same direction with Z negated, so a camera at rest looks at the middle of the latlong.
//! `yaw_offset` and `flip` adjust for a latlong set up another way.

use std::f64::consts::{PI, TAU};

/// One frame of a shot camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraFrame {
    pub frame: f64,
    pub translate: [f64; 3],
    /// Degrees about X, Y and Z.
    pub rotate: [f64; 3],
    /// The vertical field of view in degrees, when the file has it.
    pub vfov: Option<f64>,
    /// The horizontal field of view in degrees (an Alembic camera's focal length and horizontal
    /// aperture): used with the plate aspect before `vfov`, as Nuke frames by the horizontal
    /// aperture and the format.
    pub hfov: Option<f64>,
    /// The camera's right, up and forward directions in the world, when the file gives the
    /// orientation as a transform (Alembic) rather than rotations: used before `rotate`.
    pub axes: Option<[[f64; 3]; 3]>,
}

/// The most frames a camera file may hold (a day at 24 fps is far more than any shot).
pub const MAX_FRAMES: usize = 200_000;

/// Read Nuke's `.chan` camera export: one frame per line, `frame tx ty tz rx ry rz [vfov]`,
/// separated by spaces or tabs. Blank lines and lines starting with `#` are skipped.
pub fn parse_chan(text: &str) -> Result<Vec<CameraFrame>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let v: Vec<f64> = line.split_whitespace().map(str::parse::<f64>).collect::<Result<_, _>>().map_err(|_| format!("line {}: not a number", n + 1))?;
        if v.len() < 7 {
            return Err(format!("line {}: expected frame, 3 translations and 3 rotations, got {} values", n + 1, v.len()));
        }
        if v.iter().any(|x| !x.is_finite()) {
            return Err(format!("line {}: a value is not finite", n + 1));
        }
        let vfov = v.get(7).copied().filter(|f| *f > 0.0 && *f < 180.0);
        out.push(CameraFrame { frame: v[0], translate: [v[1], v[2], v[3]], rotate: [v[4], v[5], v[6]], vfov, hfov: None, axes: None });
        if out.len() > MAX_FRAMES {
            return Err(format!("more than {MAX_FRAMES} frames"));
        }
    }
    if out.is_empty() {
        return Err("no camera frames in the file".into());
    }
    Ok(out)
}

/// A rotation order such as `"ZXY"` (the first axis turned first), as axis indices.
pub fn parse_order(order: &str) -> Option<[usize; 3]> {
    let mut o = [0usize; 3];
    let b = order.trim().as_bytes();
    if b.len() != 3 {
        return None;
    }
    for (i, c) in b.iter().enumerate() {
        o[i] = match c.to_ascii_uppercase() {
            b'X' => 0,
            b'Y' => 1,
            b'Z' => 2,
            _ => return None,
        };
    }
    (o[0] != o[1] && o[1] != o[2] && o[0] != o[2]).then_some(o)
}

type M3 = [[f64; 3]; 3];

fn mul(a: &M3, b: &M3) -> M3 {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

fn axis_rotation(axis: usize, deg: f64) -> M3 {
    let (s, c) = deg.to_radians().sin_cos();
    match axis {
        0 => [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]],
        1 => [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]],
        _ => [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]],
    }
}

/// The camera's right, up and forward directions in Nuke's world for rotation `rot` (degrees
/// about X, Y, Z) applied in `order`.
pub fn camera_axes(rot: [f64; 3], order: [usize; 3]) -> [[f64; 3]; 3] {
    // World = R_last · R_mid · R_first · local.
    let m = mul(&axis_rotation(order[2], rot[order[2]]), &mul(&axis_rotation(order[1], rot[order[1]]), &axis_rotation(order[0], rot[order[0]])));
    let col = |j: usize| [m[0][j], m[1][j], m[2][j]];
    let back = col(2);
    [col(0), col(1), [-back[0], -back[1], -back[2]]]
}

/// How the shot's frames and the latlong line up.
#[derive(Clone, Copy, Debug)]
pub struct Lens {
    /// Half the horizontal and vertical field of view, in radians, overscan included.
    pub half: [f64; 2],
}

impl Lens {
    /// The lens for a vertical field of view `vfov` (degrees), a plate `aspect` (width / height)
    /// and `overscan` (a fraction of the plate added on every side).
    pub fn new(vfov: f64, aspect: f64, overscan: f64) -> Self {
        let tv = (vfov.clamp(0.01, 179.0).to_radians() / 2.0).tan() * (1.0 + overscan.clamp(0.0, 4.0));
        let th = tv * aspect.clamp(0.05, 20.0);
        Self { half: [th.atan(), tv.atan()] }
    }

    /// The lens for a horizontal field of view `hfov` (degrees), the plate `aspect` and `overscan`.
    pub fn from_hfov(hfov: f64, aspect: f64, overscan: f64) -> Self {
        let th = (hfov.clamp(0.01, 179.0).to_radians() / 2.0).tan() * (1.0 + overscan.clamp(0.0, 4.0));
        let tv = th / aspect.clamp(0.05, 20.0);
        Self { half: [th.atan(), tv.atan()] }
    }

    /// The lens of `frame`: its horizontal field of view with `aspect`, else its vertical one,
    /// else `vfov`. `None` when there is none.
    pub fn for_frame(frame: &CameraFrame, vfov: Option<f64>, aspect: f64, overscan: f64) -> Option<Self> {
        match (frame.hfov, frame.vfov.or(vfov)) {
            (Some(h), _) => Some(Self::from_hfov(h, aspect, overscan)),
            (None, Some(v)) => Some(Self::new(v, aspect, overscan)),
            (None, None) => None,
        }
    }
}

/// `frame`'s right, up and forward directions in the world: its axes when the file gave a
/// transform, else its rotations in `order`.
pub fn frame_axes(frame: &CameraFrame, order: [usize; 3]) -> [[f64; 3]; 3] {
    frame.axes.unwrap_or_else(|| camera_axes(frame.rotate, order))
}

/// Nuke world direction for a PhotoCraft latlong direction, through `yaw_offset` (degrees) and
/// `flip` (mirror left and right).
pub fn latlong_to_world(d: [f64; 3], yaw_offset: f64, flip: bool) -> [f64; 3] {
    let x = if flip { -d[0] } else { d[0] };
    let (s, c) = yaw_offset.to_radians().sin_cos();
    // Turn about Y by the offset, then swap PhotoCraft's +Z for Nuke's −Z.
    let (x, z) = (x * c + d[2] * s, -x * s + d[2] * c);
    [x, d[1], -z]
}

/// [`latlong_to_world`] the other way.
pub fn world_to_latlong(w: [f64; 3], yaw_offset: f64, flip: bool) -> [f64; 3] {
    let (x, z) = (w[0], -w[2]);
    let (s, c) = yaw_offset.to_radians().sin_cos();
    let (x, z) = (x * c - z * s, x * s + z * c);
    [if flip { -x } else { x }, w[1], z]
}

/// How far outside the camera's frame (overscan included) world direction `w` is, in degrees:
/// 0 inside, the angle past the nearest edge outside, infinite behind the camera.
pub fn outside_deg(axes: &[[f64; 3]; 3], lens: &Lens, w: [f64; 3]) -> f64 {
    let dot = |a: [f64; 3]| a[0] * w[0] + a[1] * w[1] + a[2] * w[2];
    let z = dot(axes[2]);
    if z <= 1e-9 {
        return f64::INFINITY;
    }
    let ax = (dot(axes[0]) / z).abs().atan();
    let ay = (dot(axes[1]) / z).abs().atan();
    let ex = (ax - lens.half[0]).max(0.0);
    let ey = (ay - lens.half[1]).max(0.0);
    ex.hypot(ey).to_degrees()
}

/// A soft edge: 1 inside, easing to 0 `margin` degrees outside.
pub fn soft(outside: f64, margin: f64) -> f64 {
    if outside <= 0.0 {
        return 1.0;
    }
    if margin.is_nan() || margin <= 0.0 || !outside.is_finite() {
        return 0.0;
    }
    let t = (1.0 - outside / margin).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The outline of one frame's view (overscan included) on a `iw` × `ih` latlong, as polylines in
/// latlong pixels, split where they cross the ±180° seam. `steps` points per edge.
pub fn frame_outline(axes: &[[f64; 3]; 3], lens: &Lens, yaw_offset: f64, flip: bool, iw: f64, ih: f64, steps: usize) -> Vec<Vec<[f64; 2]>> {
    let steps = steps.clamp(2, 256);
    let (th, tv) = (lens.half[0].tan(), lens.half[1].tan());
    let corners = [[-th, tv], [th, tv], [th, -tv], [-th, -tv], [-th, tv]];
    let mut lines: Vec<Vec<[f64; 2]>> = vec![Vec::new()];
    let mut last_u: Option<f64> = None;
    for e in corners.windows(2) {
        for i in 0..steps {
            let t = i as f64 / steps as f64;
            let (x, y) = (e[0][0] + (e[1][0] - e[0][0]) * t, e[0][1] + (e[1][1] - e[0][1]) * t);
            let w = [0, 1, 2].map(|k| axes[0][k] * x + axes[1][k] * y + axes[2][k]);
            let n = (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt().max(1e-12);
            let d = world_to_latlong([w[0] / n, w[1] / n, w[2] / n], yaw_offset, flip);
            let [u, v] = crate::equirect::dir_to_equirect(d, iw, ih);
            if let Some(lu) = last_u
                && (u - lu).abs() > iw / 2.0
            {
                lines.push(Vec::new());
            }
            last_u = Some(u);
            if let Some(l) = lines.last_mut() {
                l.push([u, v]);
            }
        }
    }
    lines.retain(|l| l.len() >= 2);
    lines
}

/// The fraction of the sphere's area a latlong grid of values covers (rows weighted by the
/// cosine of their latitude).
pub fn sphere_fraction(grid: &[f32], gw: usize, gh: usize) -> f64 {
    if gw == 0 || gh == 0 {
        return 0.0;
    }
    let (mut sum, mut total) = (0.0, 0.0);
    for (j, row) in grid.chunks(gw).take(gh).enumerate() {
        let lat = (0.5 - (j as f64 + 0.5) / gh as f64) * PI;
        let w = lat.cos();
        sum += row.iter().map(|v| f64::from(*v)).sum::<f64>() * w;
        total += gw as f64 * w;
    }
    if total > 0.0 { sum / total } else { 0.0 }
}

/// The farthest the camera travels from its first position (scene units): how far the shot is
/// from a camera that only turns, which a latlong can show exactly.
pub fn travel(frames: &[CameraFrame]) -> f64 {
    let Some(f0) = frames.first() else { return 0.0 };
    frames.iter().map(|f| (0..3).map(|k| (f.translate[k] - f0.translate[k]).powi(2)).sum::<f64>().sqrt()).fold(0.0, f64::max)
}

/// Longitude of a world direction in degrees, for tests and readouts (0 at the latlong middle).
pub fn longitude_deg(d: [f64; 3]) -> f64 {
    let lon = d[0].atan2(d[2]);
    (lon / TAU * 360.0 + 540.0).rem_euclid(360.0) - 180.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, eps: f64) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn reads_a_nuke_chan_camera_and_rejects_nonsense() {
        let f = parse_chan("# camera\n1001 0 1.5 0 0 0 0 40\n\n1002\t0.1 1.5 0 2 -10 0.5 39.5\n").unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].frame, 1002.0);
        assert_eq!(f[1].rotate, [2.0, -10.0, 0.5]);
        assert_eq!(f[0].vfov, Some(40.0));
        assert_eq!(parse_chan("1 0 0 0 0 0 0").unwrap()[0].vfov, None);
        assert!(parse_chan("").is_err());
        assert!(parse_chan("1 2 3").is_err());
        assert!(parse_chan("1 0 0 0 0 0 x").is_err());
        assert!(parse_chan("1 0 0 0 0 0 inf").is_err());
        assert_eq!(parse_order("zxy"), Some([2, 0, 1]));
        assert_eq!(parse_order("XXY"), None);
        assert_eq!(parse_order("XY"), None);
    }

    #[test]
    fn a_camera_at_rest_looks_at_the_middle_of_the_latlong() {
        let axes = camera_axes([0.0; 3], [2, 0, 1]);
        let d = world_to_latlong(axes[2], 0.0, false);
        let [u, v] = crate::equirect::dir_to_equirect(d, 360.0, 180.0);
        assert!(close(u, 180.0, 1e-9) && close(v, 90.0, 1e-9), "{u} {v}");
        // Nuke's +Y rotation turns the camera to its left: towards smaller u.
        let left = world_to_latlong(camera_axes([0.0, 30.0, 0.0], [2, 0, 1])[2], 0.0, false);
        assert!(close(longitude_deg(left), -30.0, 1e-9), "{}", longitude_deg(left));
        // +X tilts it up.
        let up = world_to_latlong(camera_axes([20.0, 0.0, 0.0], [2, 0, 1])[2], 0.0, false);
        assert!(close(up[1].asin().to_degrees(), 20.0, 1e-9));
        // The two directions convert back.
        for d in [[0.3, 0.4, 0.866], [-0.6, -0.2, -0.77]] {
            let w = latlong_to_world(d, 25.0, true);
            let back = world_to_latlong(w, 25.0, true);
            assert!((0..3).all(|k| close(back[k], d[k], 1e-12)), "{back:?}");
        }
    }

    #[test]
    fn a_direction_is_inside_or_measured_from_the_frame_edge() {
        let axes = camera_axes([0.0; 3], [2, 0, 1]);
        let lens = Lens::new(40.0, 1.5, 0.0);
        assert!(close(lens.half[1].to_degrees(), 20.0, 1e-9));
        let at = |lon: f64, lat: f64| {
            let (lon, lat) = (lon.to_radians(), lat.to_radians());
            latlong_to_world([lat.cos() * lon.sin(), lat.sin(), lat.cos() * lon.cos()], 0.0, false)
        };
        assert_eq!(outside_deg(&axes, &lens, at(0.0, 0.0)), 0.0);
        assert_eq!(outside_deg(&axes, &lens, at(0.0, 19.0)), 0.0);
        assert!(close(outside_deg(&axes, &lens, at(0.0, 25.0)), 5.0, 1e-9));
        assert_eq!(outside_deg(&axes, &lens, at(180.0, 0.0)), f64::INFINITY);
        assert_eq!(soft(0.0, 4.0), 1.0);
        assert_eq!(soft(5.0, 4.0), 0.0);
        assert!(close(soft(2.0, 4.0), 0.5, 1e-12));
        assert_eq!(soft(1.0, 0.0), 0.0);
        // Overscan widens the frame.
        let wide = Lens::new(40.0, 1.5, 0.25);
        assert_eq!(outside_deg(&axes, &wide, at(0.0, 22.0)), 0.0);
    }

    #[test]
    fn the_outline_of_a_view_across_the_seam_is_split() {
        let lens = Lens::new(40.0, 1.5, 0.0);
        let middle = frame_outline(&camera_axes([0.0; 3], [2, 0, 1]), &lens, 0.0, false, 360.0, 180.0, 8);
        assert_eq!(middle.len(), 1);
        assert!(middle[0].iter().all(|p| (140.0..220.0).contains(&p[0])), "{middle:?}");
        let back = frame_outline(&camera_axes([0.0, 180.0, 0.0], [2, 0, 1]), &lens, 0.0, false, 360.0, 180.0, 8);
        assert!(back.len() >= 2, "{}", back.len());
        assert_eq!(travel(&parse_chan("1 0 0 0 0 0 0\n2 3 4 0 0 0 0").unwrap()), 5.0);
        let grid = vec![1.0f32; 8 * 4];
        assert!(close(sphere_fraction(&grid, 8, 4), 1.0, 1e-12));
    }
}

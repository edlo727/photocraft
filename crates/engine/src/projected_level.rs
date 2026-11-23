//! Projection Edition additions for View › Equirectangular Live Projection:
//!
//! * `file.exportProjectionView`: what the perspective view shows, rendered from the document's
//!   composite at the view's pixel size (or any size) and saved as an image file. EXR keeps the
//!   document's 32-bit float values (no display transform is applied).
//! * `image.levelPanorama`: turns the whole latlong (every pixel layer, layer mask and alpha
//!   channel) by one sphere rotation at full resolution: levelling a tilted horizon or moving
//!   the seam. One undo step.

use photocraft_doc::{Document, Layer, LayerContent, Size};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::equirect::{IDENTITY, Rot, ViewProjection, dir_to_equirect, rot, rot_from_slice, view_rect_to_equirect};
use crate::projected_transform::{Band, Trig, projection_of, transpose};
use crate::{EngineError, Result, Session};

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

// ---------------------------------------------------------------------------------------------
// Rotation helpers
// ---------------------------------------------------------------------------------------------

/// `a · b`.
pub fn mul(a: &Rot, b: &Rot) -> Rot {
    let mut o = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            o[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    o
}

/// Turn about the vertical (+Y) axis by `deg`: content moves toward +X (right in the image).
pub fn rot_y(deg: f64) -> Rot {
    let (s, c) = deg.to_radians().sin_cos();
    [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]]
}

/// Turn about the +X axis by `deg`.
pub fn rot_x(deg: f64) -> Rot {
    let (s, c) = deg.to_radians().sin_cos();
    [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]]
}

/// Turn about the +Z axis by `deg`.
pub fn rot_z(deg: f64) -> Rot {
    let (s, c) = deg.to_radians().sin_cos();
    [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
}

/// Turn by `deg` about unit axis `a` (Rodrigues).
pub fn rot_axis(a: [f64; 3], deg: f64) -> Rot {
    let n = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
    if n < 1e-12 {
        return IDENTITY;
    }
    let [x, y, z] = [a[0] / n, a[1] / n, a[2] / n];
    let (s, c) = deg.to_radians().sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c],
    ]
}

/// The level rotation for horizon points `dirs` (unit directions on the sphere, at least two):
/// the plane through the sphere's centre that best fits them becomes the equator, turning as
/// little as possible about the vertical (so the view keeps facing the same way).
pub fn level_from_points(dirs: &[[f64; 3]]) -> Option<Rot> {
    let n = horizon_normal(dirs)?;
    // Rz then Rx take n to +Y: first remove x, then z.
    let rho = (n[0] * n[0] + n[1] * n[1]).sqrt();
    let roll = n[0].atan2(n[1]).to_degrees();
    let pitch = (-n[2]).atan2(rho).to_degrees();
    Some(mul(&rot_x(pitch), &rot_z(roll)))
}

/// Unit normal (pointing up, +Y side) of the best-fit great circle through `dirs`.
pub fn horizon_normal(dirs: &[[f64; 3]]) -> Option<[f64; 3]> {
    if dirs.len() < 2 {
        return None;
    }
    let n = if dirs.len() == 2 {
        cross(dirs[0], dirs[1])
    } else {
        // Smallest-eigenvalue eigenvector of Σ d dᵀ: inverse power iteration on a shifted matrix.
        let mut m = [[0.0f64; 3]; 3];
        for d in dirs {
            for i in 0..3 {
                for j in 0..3 {
                    m[i][j] += d[i] * d[j];
                }
            }
        }
        smallest_eigenvector(&m)?
    };
    let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if !(l > 1e-9) {
        return None;
    }
    let s = if n[1] < 0.0 { -1.0 / l } else { 1.0 / l };
    Some([n[0] * s, n[1] * s, n[2] * s])
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn smallest_eigenvector(m: &[[f64; 3]; 3]) -> Option<[f64; 3]> {
    // Jacobi eigenvalue iteration (3×3 symmetric).
    let mut a = *m;
    let mut v = IDENTITY;
    for _ in 0..50 {
        let (mut p, mut q, mut big) = (0, 1, a[0][1].abs());
        if a[0][2].abs() > big {
            (p, q, big) = (0, 2, a[0][2].abs());
        }
        if a[1][2].abs() > big {
            (p, q, big) = (1, 2, a[1][2].abs());
        }
        if big < 1e-15 {
            break;
        }
        let theta = (a[q][q] - a[p][p]) / (2.0 * a[p][q]);
        let sign = if theta < 0.0 { -1.0 } else { 1.0 };
        let t = sign / (theta.abs() + (theta * theta + 1.0).sqrt());
        let c = 1.0 / (t * t + 1.0).sqrt();
        let s = t * c;
        let mut j = IDENTITY;
        j[p][p] = c;
        j[q][q] = c;
        j[p][q] = s;
        j[q][p] = -s;
        a = mul(&mul(&transpose(&j), &a), &j);
        v = mul(&v, &j);
    }
    let k = (0..3).min_by(|&i, &j| a[i][i].total_cmp(&a[j][j]))?;
    Some([v[0][k], v[1][k], v[2][k]])
}

/// The rotation in `p["rotation"]` (9 numbers, row-major), or built from `yaw`, `pitch`, `roll`
/// degrees (`Ry(yaw) · Rx(pitch) · Rz(roll)`).
fn rotation_param(p: &Value, cmd: &str) -> Result<Rot> {
    if let Some(a) = p.get("rotation") {
        let v: Vec<f64> = a.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
        return rot_from_slice(&v).ok_or_else(|| bad(cmd, "`rotation` must be 9 numbers (a rotation matrix)"));
    }
    let g = |k: &str| p.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let (y, x, z) = (g("yaw"), g("pitch"), g("roll"));
    if !(y.is_finite() && x.is_finite() && z.is_finite()) {
        return Err(bad(cmd, "`yaw`, `pitch` and `roll` must be numbers"));
    }
    Ok(mul(&rot_y(y), &mul(&rot_x(x), &rot_z(z))))
}

// ---------------------------------------------------------------------------------------------
// image.levelPanorama
// ---------------------------------------------------------------------------------------------

/// Turn a whole-sphere surface by `q` (content at direction `a` lands at `q · a`), in bands.
pub(crate) fn rotate_surface(surf: &mut Surface, q: &Rot, iw: i32, ih: i32, trig: &Trig) {
    let inv = transpose(q);
    let n = surf.channels();
    let (fw, fh) = (f64::from(iw), f64::from(ih));
    let src = Band::read(surf, iw, 0, ih);
    let yaw_shift = ((q[1][1] - 1.0).abs() < 1e-12 && q[0][1].abs() < 1e-12 && q[2][1].abs() < 1e-12)
        .then(|| dir_to_equirect(rot(&inv, trig.dir(0, ih / 2)), fw, fh)[0] - 0.5);
    let band = 1024;
    let mut y0 = 0;
    while y0 < ih {
        let y1 = (y0 + band).min(ih);
        let mut out = vec![0f32; iw as usize * (y1 - y0) as usize * n];
        out.par_chunks_mut(iw as usize * n).enumerate().for_each(|(j, line)| {
            let y = y0 + j as i32;
            for x in 0..iw {
                let px = &mut line[x as usize * n..(x as usize + 1) * n];
                let [u, v] = match yaw_shift {
                    Some(sh) => [(f64::from(x) + 0.5 + sh).rem_euclid(fw), f64::from(y) + 0.5],
                    None => dir_to_equirect(rot(&inv, trig.dir(x, y)), fw, fh),
                };
                src.sample(u, v, px);
            }
        });
        surf.write_region(Rect::new(0, y0, iw, y1), &out);
        y0 = y1;
    }
}

/// What `image.levelPanorama` turns and what it has to leave alone.
fn level_plan(doc: &Document) -> (usize, Vec<String>) {
    let mut count = doc.channels.len() + usize::from(doc.quick_mask.is_some());
    let mut skipped = Vec::new();
    for (_, _, l) in doc.walk() {
        if l.surface().is_some() {
            count += 1;
        }
        if l.mask.is_some() {
            count += 1;
        }
        let fixed = match &l.content {
            LayerContent::Raster(_) | LayerContent::Group(_) | LayerContent::Adjustment(_) => false,
            LayerContent::Fill(f) => !matches!(f, photocraft_doc::Fill::Solid(_)),
            _ => true,
        };
        if fixed || l.vector_mask.is_some() {
            skipped.push(format!("{} ({} layer)", l.name, l.content.kind_name()));
        }
    }
    (count, skipped)
}

pub fn level_panorama(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "image.levelPanorama";
    let q = rotation_param(p, CMD)?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let (iw, ih) = (st.doc.size.width as i32, st.doc.size.height as i32);
    if iw < 2 || ih < 1 {
        return Err(bad(CMD, "the document is too small"));
    }
    let (total, skipped) = level_plan(&st.doc);
    if total == 0 {
        return Err(bad(CMD, "there are no pixel layers to turn (rasterize the layers first)"));
    }
    crate::jobs::edit_job(
        s,
        "Level Panorama",
        move |doc, _active, ctx| {
            let trig = Trig::new(iw, ih);
            let mut done = 0usize;
            let mut step = |surf: &mut Surface, what: &str| -> Result<()> {
                ctx.check()?;
                ctx.progress(done as f32 / total as f32, &format!("Level Panorama: {what}"));
                rotate_surface(surf, &q, iw, ih, &trig);
                done += 1;
                Ok(())
            };
            let paths: Vec<Vec<usize>> = doc.walk().into_iter().map(|(p, _, _)| p).collect();
            for path in paths {
                let Some(l) = doc.layer_at_mut(&path) else { continue };
                let name = l.name.clone();
                if let LayerContent::Raster(surf) = &mut l.content {
                    step(surf, &name)?;
                }
                if let Some(m) = l.mask.as_mut() {
                    step(&mut m.surface, &format!("{name} mask"))?;
                }
            }
            for c in doc.channels.iter_mut() {
                let name = c.name.clone();
                step(&mut c.surface, &name)?;
            }
            if let Some(c) = doc.quick_mask.as_mut() {
                step(&mut c.surface, "Quick Mask")?;
            }
            // The selection no longer matches the turned pixels.
            doc.selection = None;
            ctx.progress(1.0, "");
            Ok(())
        },
        move |()| json!({"skipped": skipped}),
    )
}

// ---------------------------------------------------------------------------------------------
// file.exportProjectionView
// ---------------------------------------------------------------------------------------------

/// Composite pieces of the latlong a view needs, sampled with wrap-around in x.
struct Pieces {
    iw: i64,
    ih: i64,
    bufs: Vec<photocraft_compose::Buffer>,
}

impl Pieces {
    fn texel(&self, x: i64, y: i64) -> [f32; 4] {
        let (x, y) = (x.rem_euclid(self.iw), y.clamp(0, self.ih - 1));
        for b in &self.bufs {
            let r = b.rect;
            if x >= i64::from(r.x0) && x < i64::from(r.x1) && y >= i64::from(r.y0) && y < i64::from(r.y1) {
                let w = i64::from(r.x1 - r.x0);
                let c = b.px[((y - i64::from(r.y0)) * w + (x - i64::from(r.x0))) as usize];
                // Premultiplied, so transparent edges don't bleed their colour.
                return [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
            }
        }
        [0.0; 4]
    }

    /// Premultiplied bilinear at equirect position (u, v) (pixel centres at +0.5).
    fn sample(&self, u: f64, v: f64) -> [f32; 4] {
        let (fx, fy) = (u - 0.5, v - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let t = [self.texel(x0, y0), self.texel(x0 + 1, y0), self.texel(x0, y0 + 1), self.texel(x0 + 1, y0 + 1)];
        let k = [(1.0 - tx) * (1.0 - ty), tx * (1.0 - ty), (1.0 - tx) * ty, tx * ty];
        let mut o = [0.0f32; 4];
        for (c, o) in o.iter_mut().enumerate() {
            *o = t[0][c] * k[0] + t[1][c] * k[1] + t[2][c] * k[2] + t[3][c] * k[3];
        }
        o
    }
}

/// How many samples per side a view pixel takes so a zoomed-out view isn't aliased: about one
/// per latlong pixel it covers at the centre, 1..=4.
fn supersampling(vp: &ViewProjection, ih: f64) -> usize {
    let per_view_px = (vp.cam.fov.to_radians() / 2.0).tan() / (vp.h / 2.0); // radians, at the centre
    let latlong_px = per_view_px * ih / std::f64::consts::PI;
    (latlong_px.ceil() as usize).clamp(1, 4)
}

/// Render what view `vp` (optionally with the sphere turned by `q`) sees of `doc`, as straight
/// RGBA in the document's encoding, `vp.w × vp.h`.
pub fn render_view(doc: &Document, vp: &ViewProjection, q: Option<&Rot>) -> Result<Vec<[f32; 4]>> {
    let (iw, ih) = (doc.size.width, doc.size.height);
    // The view samples the original document along qᵀ · dir.
    let src_vp = match q {
        Some(q) => vp.rotated(&transpose(q)),
        None => *vp,
    };
    let rects = view_rect_to_equirect(&src_vp, [0.0, 0.0, vp.w, vp.h], iw, ih, 4.0);
    let mut bufs = Vec::new();
    for r in rects {
        let rect = Rect::new(r[0] as i32, r[1] as i32, r[2] as i32, r[3] as i32);
        if rect.is_empty() {
            continue;
        }
        if u64::from(rect.width()) * u64::from(rect.height()) > photocraft_compose::MAX_RENDER_PIXELS {
            return Err(EngineError::Other("the view covers too much of the latlong to render at once: narrow the field of view".into()));
        }
        bufs.push(photocraft_compose::render(doc, rect));
    }
    let pieces = Pieces { iw: i64::from(iw), ih: i64::from(ih), bufs };
    let (w, h) = (vp.w as usize, vp.h as usize);
    let ss = supersampling(vp, f64::from(ih));
    let (fw, fh) = (f64::from(iw), f64::from(ih));
    let mut out = vec![[0.0f32; 4]; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let mut acc = [0.0f32; 4];
            for j in 0..ss {
                for i in 0..ss {
                    let sx = x as f64 + (i as f64 + 0.5) / ss as f64;
                    let sy = y as f64 + (j as f64 + 0.5) / ss as f64;
                    let [u, v] = src_vp.view_to_equirect(sx, sy, fw, fh);
                    let s = pieces.sample(u, v);
                    for c in 0..4 {
                        acc[c] += s[c];
                    }
                }
            }
            let n = (ss * ss) as f32;
            let a = acc[3] / n;
            *px = if a > 1e-8 { [acc[0] / n / a, acc[1] / n / a, acc[2] / n / a, a.min(1.0)] } else { [0.0; 4] };
        }
    });
    Ok(out)
}

pub fn export_projection_view(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "file.exportProjectionView";
    let path = p.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).ok_or_else(|| bad(CMD, "missing `path`"))?.to_string();
    let vp = projection_of(p, CMD)?;
    let q = if p.get("rotation").is_some() { Some(rotation_param(p, CMD)?) } else { None };
    let opts = crate::cmd::file_cmds::SaveOpts::from_params(s, p, CMD)?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let doc = &st.doc;
    let px = render_view(doc, &vp, q.as_ref())?;
    let (w, h) = (vp.w as u32, vp.h as u32);
    let mut out = Document::new(format!("{} view", doc.name), Size::new(w, h), doc.mode, doc.depth);
    out.icc_profile = doc.icc_profile.clone();
    out.resolution_dpi = doc.resolution_dpi;
    let fmt = out.pixel_format();
    let n = fmt.channels();
    let mut data = vec![0f32; px.len() * n];
    let mut enc = [0f32; 8];
    for (i, c) in px.iter().enumerate() {
        photocraft_raster::from_rgba_into(&fmt, *c, &mut enc);
        data[i * n..(i + 1) * n].copy_from_slice(&enc[..n]);
    }
    let mut surf = Surface::new(fmt);
    surf.write_region(Rect::new(0, 0, w as i32, h as i32), &data);
    out.layers.push(Layer::new("Background", LayerContent::Raster(surf)));
    let warnings = crate::cmd::file_cmds::save_doc(&out, &path, opts)?;
    Ok(json!({"path": path, "width": w, "height": h, "warnings": warnings}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::equirect::{Camera, equirect_to_dir};

    fn close(a: [f64; 3], b: [f64; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-9)
    }

    #[test]
    fn level_from_a_tilted_horizon_makes_it_the_equator() {
        // A horizon tilted 12° about Z then 7° about X.
        let tilt = mul(&rot_x(7.0), &rot_z(-12.0));
        let pts: Vec<[f64; 3]> = (0..9).map(|i| rot(&tilt, equirect_to_dir(f64::from(i) * 400.0 + 37.0, 1000.0, 4000.0, 2000.0))).collect();
        let l = level_from_points(&pts).unwrap();
        for d in &pts {
            assert!(rot(&l, *d)[1].abs() < 1e-9, "{:?}", rot(&l, *d));
        }
        // Two points are enough.
        let l2 = level_from_points(&pts[2..4]).unwrap();
        for d in &pts {
            assert!(rot(&l2, *d)[1].abs() < 1e-9);
        }
        // Already level: no change.
        let flat: Vec<[f64; 3]> = (0..5).map(|i| equirect_to_dir(f64::from(i) * 700.0, 1000.0, 4000.0, 2000.0)).collect();
        let l3 = level_from_points(&flat).unwrap();
        assert!(close(rot(&l3, [0.3, 0.1, 0.9]), [0.3, 0.1, 0.9]));
    }

    #[test]
    fn yaw_pitch_roll_params_build_the_matrix() {
        let q = rotation_param(&json!({"yaw": 30.0, "pitch": 0.0, "roll": 0.0}), "t").unwrap();
        assert!(close(rot(&q, [0.0, 0.0, 1.0]), [0.5, 0.0, 3f64.sqrt() / 2.0]));
        let m = rotation_param(&json!({"rotation": q.concat()}), "t").unwrap();
        assert!(close(rot(&m, [1.0, 0.0, 0.0]), rot(&q, [1.0, 0.0, 0.0])));
        let a = rot_axis([0.0, 1.0, 0.0], 30.0);
        assert!(close(rot(&a, [0.0, 0.0, 1.0]), rot(&q, [0.0, 0.0, 1.0])));
    }

    #[test]
    fn rendered_view_matches_view_to_equirect() {
        // A latlong whose red is its column and green its row (in 0..1).
        let (iw, ih) = (512u32, 256u32);
        let mut doc = Document::new("t", Size::new(iw, ih), photocraft_doc::ColorMode::Rgb, photocraft_color::SampleType::F32);
        let fmt = doc.pixel_format();
        let n = fmt.channels();
        let mut data = vec![0f32; (iw * ih) as usize * n];
        let mut enc = [0f32; 8];
        for y in 0..ih {
            for x in 0..iw {
                photocraft_raster::from_rgba_into(&fmt, [(x as f32 + 0.5) / iw as f32, (y as f32 + 0.5) / ih as f32, 0.25, 1.0], &mut enc);
                let i = ((y * iw + x) as usize) * n;
                data[i..i + n].copy_from_slice(&enc[..n]);
            }
        }
        let mut surf = Surface::new(fmt);
        surf.write_region(Rect::new(0, 0, iw as i32, ih as i32), &data);
        doc.layers.push(Layer::new("Background", LayerContent::Raster(surf)));
        let vp = ViewProjection::new(Camera { yaw: 40.0, pitch: 10.0, fov: 60.0 }, 64.0, 48.0);
        let px = render_view(&doc, &vp, None).unwrap();
        assert_eq!(px.len(), 64 * 48);
        let [u, v] = vp.view_to_equirect(32.0, 24.0, f64::from(iw), f64::from(ih));
        let c = px[24 * 64 + 32];
        assert!((f64::from(c[0]) - u / f64::from(iw)).abs() < 0.01, "{c:?} vs {u}");
        assert!((f64::from(c[1]) - v / f64::from(ih)).abs() < 0.01, "{c:?} vs {v}");
        assert!((c[3] - 1.0).abs() < 1e-4);
    }

    /// A 32-bit latlong whose red is 1 above a horizon tilted by `tilt` (and green 4.5, to check
    /// values above 1 survive).
    fn tilted_session(tilt: &Rot) -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 1024, "height": 512, "depth": 32})).unwrap();
        let st = s.active_mut().unwrap();
        let id = st.active_layer.unwrap();
        let surf = std::sync::Arc::make_mut(&mut st.doc).layer_mut(id).unwrap().surface_mut().unwrap();
        let n = surf.channels();
        let inv = transpose(tilt);
        let mut buf = vec![0f32; 1024 * 512 * n];
        for (i, px) in buf.chunks_mut(n).enumerate() {
            let (x, y) = ((i % 1024) as f64 + 0.5, (i / 1024) as f64 + 0.5);
            let d = rot(&inv, equirect_to_dir(x, y, 1024.0, 512.0));
            px[0] = if d[1] > 0.0 { 1.0 } else { 0.0 };
            px[1] = 4.5;
            px[2] = 0.0;
            if n > 3 {
                px[3] = 1.0;
            }
        }
        surf.write_region(Rect::new(0, 0, 1024, 512), &buf);
        s
    }

    fn sky_mismatch(s: &Session) -> f64 {
        let d = s.active().unwrap();
        let surf = d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap();
        let mut bad = 0usize;
        for y in 0..512 {
            for x in 0..1024 {
                let sky = y < 256;
                if (surf.rgba(x, y)[0] > 0.5) != sky {
                    bad += 1;
                }
            }
        }
        bad as f64 / (1024.0 * 512.0)
    }

    #[test]
    fn level_panorama_straightens_the_latlong_and_undoes() {
        let tilt = mul(&rot_x(8.0), &rot_z(-11.0));
        let mut s = tilted_session(&tilt);
        let before = sky_mismatch(&s);
        assert!(before > 0.03, "the test image is tilted: {before}");
        let pts: Vec<[f64; 3]> = [10.0, 95.0, 200.0, 290.0].iter().map(|&a: &f64| rot(&tilt, [a.to_radians().sin(), 0.0, a.to_radians().cos()])).collect();
        let q = level_from_points(&pts).unwrap();
        let r = s.execute("image.levelPanorama", json!({"rotation": q.concat()})).unwrap();
        assert_eq!(r["skipped"], json!([]));
        let after = sky_mismatch(&s);
        assert!(after < 0.003, "levelled: {after}");
        // Values above 1 survive the resampling.
        let d = s.active().unwrap();
        let g = d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().rgba(500, 100)[1];
        assert!((g - 4.5).abs() < 1e-4, "{g}");
        s.execute("edit.undo", json!({})).unwrap();
        assert!((sky_mismatch(&s) - before).abs() < 1e-9);
        // Yaw/pitch/roll form: a 90° turn moves every column a quarter of the width right.
        let col = |s: &Session, x: i32| {
            let d = s.active().unwrap();
            let surf = d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap();
            (0..512).map(|y| surf.rgba(x, y)[0]).collect::<Vec<f32>>()
        };
        let was = col(&s, 100);
        s.execute("image.levelPanorama", json!({"yaw": 90.0})).unwrap();
        let now = col(&s, 356);
        assert!(was.iter().zip(&now).all(|(a, b)| (a - b).abs() < 1e-4));
    }

    #[test]
    fn export_projection_view_writes_a_32_bit_exr_of_the_view() {
        // As in production: a latlong opened from a 32-bit EXR (a linear document).
        let mut s = tilted_session(&IDENTITY);
        let dir = std::env::temp_dir().join(format!("pc-export-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("latlong.exr");
        crate::cmd::file_cmds::save_doc(&s.active().unwrap().doc, &src.to_string_lossy(), crate::cmd::file_cmds::SaveOpts::default()).unwrap();
        let mut s = Session::new();
        crate::cmd::file_cmds::open_bytes_as(&mut s, "latlong.exr", &std::fs::read(&src).unwrap(), None, None).unwrap();
        let green = {
            let d = s.active().unwrap();
            d.doc.walk().into_iter().find_map(|(_, _, l)| l.surface().map(|x| x.rgba(10, 10)[1])).unwrap()
        };
        assert!(green > 1.0, "the source keeps values above 1: {green}");
        let exr = dir.join("view.exr");
        let r = s
            .execute(
                "file.exportProjectionView",
                json!({"path": exr.to_string_lossy(), "projection": {"yaw": 20.0, "pitch": 0.0, "fov": 70.0, "width": 320, "height": 200}}),
            )
            .unwrap();
        assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(320), Some(200)));
        let bytes = std::fs::read(&exr).unwrap();
        crate::cmd::file_cmds::open_bytes_as(&mut s, "view.exr", &bytes, None, None).unwrap();
        let d = s.active().unwrap();
        assert_eq!((d.doc.size.width, d.doc.size.height), (320, 200));
        assert_eq!(d.doc.depth, photocraft_color::SampleType::F32, "EXR stays 32-bit float");
        let surf = d.doc.walk().into_iter().find_map(|(_, _, l)| l.surface().cloned()).unwrap();
        let (top, bottom) = (surf.rgba(160, 40), surf.rgba(160, 160));
        assert!(top[0] > 0.99 && bottom[0] < 0.01, "sky above, ground below: {top:?} {bottom:?}");
        assert!((top[1] - green).abs() < 1e-3 * green, "the view's values are the latlong's exactly: {top:?} vs {green}");
        // PNG and TIFF too.
        for ext in ["png", "tif"] {
            let p = dir.join(format!("view.{ext}"));
            s.execute(
                "file.exportProjectionView",
                json!({"path": p.to_string_lossy(), "projection": {"yaw": 0.0, "pitch": 0.0, "fov": 90.0, "width": 64, "height": 48}}),
            )
            .unwrap();
            assert!(std::fs::metadata(&p).unwrap().len() > 0);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

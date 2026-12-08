//! Window › Spherical › Camera Coverage Map: `spherical.cameraCoverage` reads a shot camera's animation
//! ([`crate::shot_camera`]) and gives the layer a soft layer mask of the part of the latlong
//! document the shot sees: white where any frame looks (overscan included), easing to black over
//! a safety margin, as Layer › Layer Mask would (the Background becomes Layer 0).

use photocraft_color::PixelFormat;
use photocraft_doc::LayerMask;
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::equirect::equirect_to_dir;
use crate::shot_camera::{CameraFrame, Lens, frame_axes, frame_outline, latlong_to_world, outside_deg, parse_chan, parse_order, soft, world_to_latlong};
use crate::{EngineError, Result, Session};

const ID: &str = "spherical.cameraCoverage";
const BOUNDS: &str = "spherical.coverageBounds";
const STATE: &str = "spherical.setState";

/// The largest Window › Spherical setup a document keeps (16 shots of a long take as JSON is
/// well under this).
const MAX_STATE: usize = 32 << 20;

/// Keep Window › Spherical's setup in the active document (`Document::spherical`, saved in
/// `.pcraft` only): no history step and no pixels. `modified` marks the file changed, as a
/// new camera or crop should; the view turning shouldn't.
fn run_state(s: &mut Session, p: &Value) -> Result<Value> {
    let bad = |msg: &str| EngineError::BadParams { cmd: STATE.into(), msg: msg.into() };
    let state = match p.get("state") {
        None | Some(Value::Null) => None,
        Some(v @ Value::Object(_)) => Some(v.to_string()),
        Some(_) => return Err(bad("`state` must be an object or null")),
    };
    if state.as_ref().is_some_and(|t| t.len() > MAX_STATE) {
        return Err(bad("`state` is too large"));
    }
    let modified = p.get("modified").and_then(Value::as_bool).unwrap_or(false);
    let st = s.active_mut().ok_or(EngineError::NoDocument)?;
    if st.doc.spherical.as_deref() == state.as_deref() {
        return Ok(json!({"changed": false}));
    }
    std::sync::Arc::make_mut(st.doc_mut()).spherical = state.map(std::sync::Arc::from);
    // As view state does (Color Samplers): a new revision so the UI refreshes, nothing to redraw.
    let clean = st.saved_revision == st.revision;
    st.bump_view_revision(clean && !modified);
    Ok(json!({"changed": true}))
}

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: ID.into(), msg: msg.into() }
}

/// What the mask shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    /// Seen by any frame.
    Coverage,
    /// The share of the frames that see it (where the shot dwells is brightest).
    Frames,
}

/// A coverage call's params, checked.
struct Setup {
    frames: Vec<CameraFrame>,
    /// Per frame: the camera's right, up and forward, and its lens.
    views: Vec<([[f64; 3]; 3], Lens)>,
    margin: f64,
    yaw_offset: f64,
    flip: bool,
    mode: Mode,
}

fn num(p: &Value, k: &str, d: f64, lo: f64, hi: f64) -> Result<f64> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(d),
        Some(v) => v.as_f64().filter(|x| x.is_finite() && (lo..=hi).contains(x)).ok_or_else(|| bad(format!("`{k}` must be a number from {lo} to {hi}"))),
    }
}

/// `camera`: frames as an Alembic camera gives them, `[{"frame", "translate":[x,y,z],
/// "axes":[[right],[up],[forward]], "hfov"?, "vfov"?}, …]` (world directions; degrees).
fn camera_frames(v: Option<&Value>) -> Result<Vec<CameraFrame>> {
    let rows = v.and_then(Value::as_array).ok_or_else(|| bad("`camera` must be a list of frames"))?;
    if rows.is_empty() {
        return Err(bad("`camera` has no frames"));
    }
    if rows.len() > crate::shot_camera::MAX_FRAMES {
        return Err(bad("`camera` has too many frames"));
    }
    let v3 = |v: Option<&Value>| -> Option<[f64; 3]> {
        let a = v?.as_array()?;
        let f = |i: usize| a.get(i)?.as_f64().filter(|x| x.is_finite());
        Some([f(0)?, f(1)?, f(2)?])
    };
    let deg = |v: Option<&Value>| v.and_then(Value::as_f64).filter(|d| *d > 0.0 && *d < 180.0);
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            let frame = r.get("frame").and_then(Value::as_f64).filter(|f| f.is_finite()).ok_or_else(|| bad(format!("camera frame {i}: no `frame`")))?;
            let translate = v3(r.get("translate")).unwrap_or([0.0; 3]);
            let a = r.get("axes").and_then(Value::as_array).ok_or_else(|| bad(format!("camera frame {i}: no `axes`")))?;
            let axes = [v3(a.first()), v3(a.get(1)), v3(a.get(2))];
            let [Some(rt), Some(up), Some(fw)] = axes else { return Err(bad(format!("camera frame {i}: `axes` must be three directions"))) };
            let len = |d: [f64; 3]| (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if [rt, up, fw].iter().any(|d| len(*d).is_nan() || len(*d) <= 1e-9) {
                return Err(bad(format!("camera frame {i}: an axis has no length")));
            }
            let n = |d: [f64; 3]| d.map(|x| x / len(d));
            Ok(CameraFrame { frame, translate, rotate: [0.0; 3], vfov: deg(r.get("vfov")), hfov: deg(r.get("hfov")), axes: Some([n(rt), n(up), n(fw)]) })
        })
        .collect()
}

/// An Alembic camera's frames from [`crate::alembic::frames_json`]'s JSON (as kept in a
/// document's Window › Spherical setup).
pub fn frames_from_json(v: &Value) -> Result<Vec<CameraFrame>> {
    camera_frames(Some(v))
}

fn parse(p: &Value) -> Result<Setup> {
    let mut frames = match (p.get("chan").and_then(Value::as_str), p.get("frames").and_then(Value::as_array)) {
        _ if p.get("camera").is_some() => camera_frames(p.get("camera"))?,
        (Some(text), _) => parse_chan(text).map_err(bad)?,
        (None, Some(rows)) => {
            let text: Vec<String> = rows
                .iter()
                .map(|r| {
                    r.as_array().map(|a| a.iter().map(|v| v.as_f64().map_or("x".into(), |f| f.to_string())).collect::<Vec<_>>().join(" ")).unwrap_or_default()
                })
                .collect();
            parse_chan(&text.join("\n")).map_err(bad)?
        }
        _ => return Err(bad("give the camera as `chan` (the text of a .chan file), `frames` or `camera` (Alembic frames)")),
    };
    if let Some(r) = p.get("range").and_then(Value::as_array) {
        let (a, b) = (r.first().and_then(Value::as_f64), r.get(1).and_then(Value::as_f64));
        let (Some(a), Some(b)) = (a, b) else { return Err(bad("`range` must be [first, last]")) };
        frames.retain(|f| f.frame >= a.min(b) && f.frame <= a.max(b));
        if frames.is_empty() {
            return Err(bad("no camera frames in `range`"));
        }
    }
    let order = match p.get("rotationOrder").and_then(Value::as_str) {
        None => [2, 0, 1],
        Some(o) => parse_order(o).ok_or_else(|| bad("`rotationOrder` must be three different axes, such as ZXY"))?,
    };
    // The lens: the file's vertical field of view, else `vfov`, else focal length and film back.
    let film = p.get("filmBack").and_then(Value::as_array).and_then(|a| Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?])).filter(|f| f[0] > 0.0 && f[1] > 0.0);
    let aspect = match (p.get("aspect"), film) {
        (Some(v), _) if !v.is_null() => num(p, "aspect", 16.0 / 9.0, 0.05, 20.0)?,
        (_, Some(f)) => f[0] / f[1],
        _ => 16.0 / 9.0,
    };
    let given_vfov = match (p.get("vfov").and_then(Value::as_f64), p.get("focal").and_then(Value::as_f64), film) {
        (Some(v), _, _) if v > 0.0 && v < 180.0 => Some(v),
        (_, Some(f), Some(fb)) if f > 0.0 => Some(2.0 * (fb[1] / (2.0 * f)).atan().to_degrees()),
        _ => None,
    };
    let overscan = num(p, "overscan", 0.0, 0.0, 4.0)?;
    // A scene with Z up (Blender, 3ds Max, Unreal) turned to Nuke's Y up: Z becomes Y, Y
    // becomes −Z (forward, away from the viewer).
    let z_up = match p.get("upAxis").and_then(Value::as_str) {
        None | Some("y" | "Y") => false,
        Some("z" | "Z") => true,
        Some(a) => return Err(bad(format!("`upAxis` must be y or z, not {a}"))),
    };
    let to_y_up = |d: [f64; 3]| if z_up { [d[0], d[2], -d[1]] } else { d };
    let mut views = Vec::with_capacity(frames.len());
    for f in &frames {
        let lens = Lens::for_frame(f, given_vfov, aspect, overscan)
            .ok_or_else(|| bad("the camera file has no field of view: give `vfov`, or `focal` with `filmBack`"))?;
        views.push((frame_axes(f, order).map(to_y_up), lens));
    }
    let mode = match p.get("mode").and_then(Value::as_str) {
        None | Some("coverage") => Mode::Coverage,
        Some("frames") => Mode::Frames,
        Some(m) => return Err(bad(format!("`mode` must be coverage or frames, not {m}"))),
    };
    Ok(Setup {
        frames,
        views,
        margin: num(p, "margin", 5.0, 0.0, 90.0)?,
        yaw_offset: num(p, "yawOffset", 0.0, -360.0, 360.0)?,
        flip: p.get("flip").and_then(Value::as_bool).unwrap_or(false),
        mode,
    })
}

/// The most shots one call takes.
const MAX_SHOTS: usize = 16;

/// Each shot's params: `p` itself for one camera, or with `shots` (several shots of one
/// environment) each shot's object over the shared settings of `p` (its camera keys and
/// `shots`, `combine` aside).
fn shot_list(p: &Value) -> Result<Vec<Value>> {
    let shots = match p.get("shots") {
        None | Some(Value::Null) => return Ok(vec![p.clone()]),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(bad("`shots` must be a list of shots")),
    };
    if shots.is_empty() {
        return Err(bad("`shots` has no shots"));
    }
    if shots.len() > MAX_SHOTS {
        return Err(bad(format!("at most {MAX_SHOTS} shots")));
    }
    let mut shared = p.as_object().cloned().unwrap_or_default();
    for k in ["shots", "combine", "chan", "frames", "camera"] {
        shared.remove(k);
    }
    shots
        .iter()
        .enumerate()
        .map(|(i, shot)| {
            let o = shot.as_object().ok_or_else(|| bad(format!("shot {i} must be an object")))?;
            let mut m = shared.clone();
            m.extend(o.iter().map(|(k, v)| (k.clone(), v.clone())));
            Ok(Value::Object(m))
        })
        .collect()
}

/// Every shot of params `p`, checked (see [`shot_list`]), and whether `combine` is `overlap`.
fn parse_all(p: &Value) -> Result<(Vec<Setup>, bool)> {
    let overlap = match p.get("combine").and_then(Value::as_str) {
        None | Some("union") => false,
        Some("overlap") => true,
        Some(c) => return Err(bad(format!("`combine` must be union or overlap, not {c}"))),
    };
    let many = p.get("shots").is_some();
    let setups = shot_list(p)?
        .iter()
        .enumerate()
        .map(|(i, q)| {
            parse(q).map_err(|e| match e {
                EngineError::BadParams { msg, .. } if many => bad(format!("shot {i}: {msg}")),
                e => e,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((setups, overlap))
}

/// The shots' masks on one grid: seen by any (union), or the share of the shots that see it
/// (overlap: brightest where most shots look).
fn combined(setups: &[Setup], overlap: bool, gw: usize, gh: usize) -> Vec<f32> {
    let mut acc: Option<Vec<f32>> = None;
    for s in setups {
        let g = grid(s, gw, gh);
        acc = Some(match acc {
            None => g,
            Some(mut a) => {
                for (a, v) in a.iter_mut().zip(&g) {
                    *a = if overlap { *a + v } else { a.max(*v) };
                }
                a
            }
        });
    }
    let mut acc = acc.unwrap_or_else(|| vec![0.0; gw * gh]);
    if overlap && setups.len() > 1 {
        let n = setups.len() as f32;
        acc.iter_mut().for_each(|a| *a /= n);
    }
    acc
}

/// How far apart the shots' cameras are: the largest distance between two shots' mean
/// positions (scene units). A latlong fits exactly only shots from about one place.
pub fn spread(p: &Value) -> Result<f64> {
    let (setups, _) = parse_all(p)?;
    let means: Vec<[f64; 3]> = setups
        .iter()
        .map(|s| {
            let n = s.frames.len().max(1) as f64;
            let t = s.frames.iter().fold([0.0; 3], |a, f| [a[0] + f.translate[0], a[1] + f.translate[1], a[2] + f.translate[2]]);
            t.map(|v| v / n)
        })
        .collect();
    let mut far = 0f64;
    for (i, a) in means.iter().enumerate() {
        for b in means.iter().skip(i + 1) {
            far = far.max(((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt());
        }
    }
    Ok(far)
}

/// The mask on a `gw` × `gh` latlong grid (row-major, 0..1).
fn grid(s: &Setup, gw: usize, gh: usize) -> Vec<f32> {
    use rayon::prelude::*;
    // Each frame's view direction and the widest angle from it that can still count.
    let reach: Vec<([f64; 3], f64)> = s
        .views
        .iter()
        .map(|(axes, lens)| {
            let corner = (lens.half[0].tan().hypot(lens.half[1].tan())).atan().to_degrees();
            (axes[2], (corner + s.margin + 0.5).min(180.0).to_radians().cos())
        })
        .collect();
    let n = s.views.len().max(1) as f32;
    let mut out = vec![0f32; gw * gh];
    out.par_chunks_mut(gw).enumerate().for_each(|(j, row)| {
        for (i, v) in row.iter_mut().enumerate() {
            let d = equirect_to_dir((i as f64 + 0.5) / gw as f64, (j as f64 + 0.5) / gh as f64, 1.0, 1.0);
            let w = latlong_to_world(d, s.yaw_offset, s.flip);
            let mut acc = 0f32;
            for ((axes, lens), (fwd, cos_reach)) in s.views.iter().zip(&reach) {
                if fwd[0] * w[0] + fwd[1] * w[1] + fwd[2] * w[2] < *cos_reach {
                    continue;
                }
                let k = soft(outside_deg(axes, lens, w), s.margin) as f32;
                match s.mode {
                    Mode::Coverage => {
                        acc = acc.max(k);
                        if acc >= 1.0 {
                            break;
                        }
                    }
                    Mode::Frames => acc += k,
                }
            }
            *v = if s.mode == Mode::Frames { acc / n } else { acc };
        }
    });
    out
}

/// The grid size for a `iw` × `ih` document and `frames` frames: at most 2048 wide, smaller for
/// very long shots, never wider than the document.
fn grid_size(iw: u32, ih: u32, frames: usize) -> (usize, usize) {
    let mut gw = (iw as usize).clamp(2, 2048);
    while gw > 256 && (gw * gw / 2).saturating_mul(frames) > 4_000_000_000 {
        gw /= 2;
    }
    let gh = ((gw as f64 * f64::from(ih) / f64::from(iw.max(1))).round() as usize).max(1);
    (gw, gh)
}

/// The mask at full size: `g` sampled bilinearly (wrapping across the seam), written in bands.
fn mask_surface(g: &[f32], gw: usize, gh: usize, iw: u32, ih: u32, format: PixelFormat) -> Surface {
    use rayon::prelude::*;
    let mut surf = Surface::with_default(format, &[0.0]);
    let (w, h) = (iw as usize, ih as usize);
    let at = |x: isize, y: isize| -> f32 {
        let x = x.rem_euclid(gw as isize) as usize;
        let y = y.clamp(0, gh as isize - 1) as usize;
        g.get(y * gw + x).copied().unwrap_or(0.0)
    };
    const BAND: usize = 64;
    for y0 in (0..h).step_by(BAND) {
        let rows = BAND.min(h - y0);
        let mut band = vec![0f32; rows * w];
        band.par_chunks_mut(w).enumerate().for_each(|(j, row)| {
            let gy = ((y0 + j) as f64 + 0.5) / h as f64 * gh as f64 - 0.5;
            let (y, fy) = (gy.floor() as isize, (gy - gy.floor()) as f32);
            for (i, v) in row.iter_mut().enumerate() {
                let gx = (i as f64 + 0.5) / w as f64 * gw as f64 - 0.5;
                let (x, fx) = (gx.floor() as isize, (gx - gx.floor()) as f32);
                let top = at(x, y) * (1.0 - fx) + at(x + 1, y) * fx;
                let bottom = at(x, y + 1) * (1.0 - fx) + at(x + 1, y + 1) * fx;
                *v = (top * (1.0 - fy) + bottom * fy).clamp(0.0, 1.0);
            }
        });
        if band.iter().any(|v| *v > 0.0) {
            surf.write_region(Rect::new(0, y0 as i32, w as i32, (y0 + rows) as i32), &band);
        }
    }
    surf
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let (setups, overlap) = parse_all(p)?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let (iw, ih) = (st.doc.size.width, st.doc.size.height);
    if iw < 2 || ih < 1 {
        return Err(bad("the document is too small for a latlong"));
    }
    let frames: usize = setups.iter().map(|s| s.frames.len()).sum();
    let (gw, gh) = grid_size(iw, ih, frames);
    let g = combined(&setups, overlap, gw, gh);
    // What any shot sees, whatever the mask shows.
    let coverage =
        if overlap { crate::shot_camera::sphere_fraction(&combined(&setups, false, gw, gh), gw, gh) } else { crate::shot_camera::sphere_fraction(&g, gw, gh) };
    let (first, last) = setups.iter().flat_map(|s| &s.frames).fold((f64::MAX, f64::MIN), |(a, b), f| (a.min(f.frame), b.max(f.frame)));
    let travel = setups.iter().map(|s| crate::shot_camera::travel(&s.frames)).fold(0f64, f64::max);
    let id = crate::commands::layer_param(s, p)?;
    let replaced = s.edit("Camera Coverage Mask", |doc, _| {
        crate::commands::check_all_unlocked(doc, id)?;
        let format = PixelFormat::GRAY8.with_sample(doc.depth);
        let surface = mask_surface(&g, gw, gh, iw, ih, format);
        crate::extra_cmds::background_to_layer_for_mask(doc, id);
        let layer = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
        let replaced = layer.mask.is_some();
        layer.mask = Some(LayerMask { surface, linked: true, ..LayerMask::reveal_all() });
        Ok(replaced)
    })?;
    Ok(json!({
        "layer": id.0,
        "replaced": replaced,
        "frames": frames,
        "shots": setups.len(),
        "first": first,
        "last": last,
        "coverage": coverage,
        "travel": travel,
    }))
}

/// Lines on a unit latlong (u and v from 0 to 1), each a list of points.
pub type Outlines = Vec<Vec<[f64; 2]>>;

/// The views of up to `max` evenly spread frames of camera params `p` (as for
/// `spherical.cameraCoverage`) as outlines on a unit latlong (u and v from 0 to 1), split at the
/// seam: the Spherical panel draws the shot's path with them. Also the frame range.
pub fn outlines(p: &Value, max: usize) -> Result<(Outlines, [f64; 2], usize)> {
    let s = parse(p)?;
    let n = s.views.len();
    let step = n.div_ceil(max.max(1)).max(1);
    let mut lines = Vec::new();
    for (k, (axes, lens)) in s.views.iter().enumerate() {
        if k % step == 0 || k + 1 == n {
            lines.extend(frame_outline(axes, lens, s.yaw_offset, s.flip, 1.0, 1.0, 12));
        }
    }
    let (first, last) = s.frames.iter().fold((f64::MAX, f64::MIN), |(a, b), f| (a.min(f.frame), b.max(f.frame)));
    Ok((lines, [first, last], n))
}

/// The coverage of the camera in params `p` on a small `gw` × `gh` latlong (row-major, 0..1):
/// the panel's live preview of the mask, worked out again as its settings change.
pub fn preview_grid(p: &Value, gw: usize, gh: usize) -> Result<Vec<f32>> {
    let (setups, overlap) = parse_all(p)?;
    Ok(combined(&setups, overlap, gw.clamp(2, 1024), gh.clamp(1, 512)))
}

/// Looking through frame `k` (an index into the camera's frames, clamped) of the camera in
/// params `p`, as the Spherical panel's perspective view would: where it looks and its field of
/// view, and its outline on a unit latlong.
#[derive(Clone, Debug, PartialEq)]
pub struct ShotView {
    /// The frame number.
    pub frame: f64,
    /// Degrees, as `equirect::Camera` has them: yaw (0 = the latlong's middle, + right), pitch
    /// (+ up), and the vertical field of view, overscan included.
    pub yaw: f64,
    pub pitch: f64,
    pub vfov: f64,
    /// The camera's roll about its view direction, as `ViewProjection::rolled` takes it.
    pub roll: f64,
    /// The plate's half width and half height as tangents (on a plane a unit in front of the
    /// camera), without and with overscan: a resolution gate drawn in the view.
    pub plate: [f64; 2],
    pub overscan: [f64; 2],
    pub outline: Vec<Vec<[f64; 2]>>,
}

/// See [`ShotView`].
pub fn look_through(p: &Value, k: usize) -> Result<ShotView> {
    let s = parse(p)?;
    let k = k.min(s.views.len().saturating_sub(1));
    let ((axes, lens), f) = s.views.get(k).zip(s.frames.get(k)).ok_or_else(|| bad("the camera has no frames"))?;
    let d = world_to_latlong(axes[2], s.yaw_offset, s.flip);
    let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if len.is_nan() || len <= 1e-9 {
        return Err(bad("the camera has no view direction"));
    }
    let over = [lens.half[0].tan(), lens.half[1].tan()];
    let o = 1.0 + num(p, "overscan", 0.0, 0.0, 4.0)?;
    let (yaw, pitch) = (d[0].atan2(d[2]).to_degrees(), (d[1] / len).clamp(-1.0, 1.0).asin().to_degrees());
    // The roll: the camera's up against a level view's, looking the same way (the latlong's
    // mirror, with Flip, is in both).
    let [_, r0, u0] = crate::equirect::Camera { yaw, pitch, fov: 90.0 }.basis();
    let up = world_to_latlong(axes[1], s.yaw_offset, s.flip);
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let roll = dot(up, r0).atan2(dot(up, u0)).to_degrees();
    Ok(ShotView {
        plate: [over[0] / o, over[1] / o],
        overscan: over,
        frame: f.frame,
        yaw,
        pitch,
        roll: if roll.is_finite() { roll } else { 0.0 },
        vfov: (2.0 * lens.half[1]).to_degrees(),
        outline: frame_outline(axes, lens, s.yaw_offset, s.flip, 1.0, 1.0, 12),
    })
}

/// The document pixels a coverage grid's seen cells span, padded by a cell: `[x, y, w, h]`, and
/// whether the seen columns wrap across the ±180° seam (then the box is the full width, as one
/// rectangle can't hold both ends). `None` when nothing is seen.
fn bounds(g: &[f32], gw: usize, gh: usize, iw: u32, ih: u32) -> Option<([u32; 4], bool)> {
    const SEEN: f32 = 0.002;
    let col_seen: Vec<bool> = (0..gw).map(|i| (0..gh).any(|j| g.get(j * gw + i).is_some_and(|v| *v > SEEN))).collect();
    let rows: Vec<usize> = (0..gh).filter(|j| g.get(j * gw..(j + 1) * gw).is_some_and(|r| r.iter().any(|v| *v > SEEN))).collect();
    let (top, bottom) = (*rows.first()?, *rows.last()?);
    // The widest run of unseen columns, going round: the seen arc is everything else.
    let (mut best, mut best_start) = (0usize, 0usize);
    let (mut run, mut run_start) = (0usize, 0usize);
    for k in 0..2 * gw {
        if col_seen[k % gw] {
            run = 0;
        } else {
            if run == 0 {
                run_start = k;
            }
            run += 1;
            if run > best && run <= gw {
                (best, best_start) = (run, run_start % gw);
            }
        }
    }
    let (c0, c1, wraps) = if best == 0 {
        (0, gw - 1, false)
    } else {
        let start = (best_start + best) % gw;
        let end = (best_start + gw - 1) % gw;
        if start <= end { (start, end, false) } else { (0, gw - 1, true) }
    };
    let to_x = |c: usize| (c as f64 * f64::from(iw) / gw as f64).round() as i64;
    let to_y = |r: usize| (r as f64 * f64::from(ih) / gh as f64).round() as i64;
    let full_w = c0 == 0 && c1 == gw - 1;
    let x0 = if full_w { 0 } else { to_x(c0.saturating_sub(1)) };
    let x1 = if full_w { i64::from(iw) } else { to_x((c1 + 2).min(gw)) };
    let y0 = to_y(top.saturating_sub(1));
    let y1 = to_y((bottom + 2).min(gh));
    let (x0, x1) = (x0.clamp(0, i64::from(iw)), x1.clamp(0, i64::from(iw)));
    let (y0, y1) = (y0.clamp(0, i64::from(ih)), y1.clamp(0, i64::from(ih)));
    (x1 > x0 && y1 > y0).then(|| ([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32], wraps))
}

fn run_bounds(s: &mut Session, p: &Value) -> Result<Value> {
    let (setups, _) = parse_all(p)?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let (iw, ih) = (st.doc.size.width, st.doc.size.height);
    if iw < 2 || ih < 1 {
        return Err(bad("the document is too small for a latlong"));
    }
    let frames: usize = setups.iter().map(|s| s.frames.len()).sum();
    let (gw, gh) = grid_size(iw, ih, frames);
    // What any shot sees: an overlap mask is zero exactly where this is.
    let g = combined(&setups, false, gw, gh);
    let Some(([x, y, w, h], wraps)) = bounds(&g, gw, gh, iw, ih) else {
        return Err(bad("the camera sees none of the latlong"));
    };
    // How much of the crop's width no shot sees (the gap between shots looking apart).
    let cols = |x0: u32, x1: u32| -> (usize, usize) {
        let (c0, c1) = ((x0 as usize * gw) / iw.max(1) as usize, (x1 as usize * gw).div_ceil(iw.max(1) as usize).min(gw));
        let seen = (c0..c1).filter(|i| (0..gh).any(|j| g.get(j * gw + i).is_some_and(|v| *v > 0.002))).count();
        (seen, c1.saturating_sub(c0))
    };
    let (seen, all) = cols(x, x + w);
    let unseen = if all > 0 { 1.0 - seen as f64 / all as f64 } else { 0.0 };
    Ok(json!({
        "x": x, "y": y, "width": w, "height": h, "wraps": wraps, "unseen": unseen,
        "docWidth": iw, "docHeight": ih,
        "nuke": nuke_uncrop([x, y, w, h], iw, ih),
    }))
}

/// Nuke nodes that put an image cropped from an `iw` × `ih` latlong at `[x, y, w, h]` (pixels,
/// top-left origin) back in place in the full latlong: a Position by whole pixels (no
/// filtering; Nuke's origin is bottom-left) and a Crop to the full frame that sets the format.
/// Pasted into Nuke below the cropped image's Read, they connect in order.
pub fn nuke_uncrop(r: [u32; 4], iw: u32, ih: u32) -> String {
    let [x, y, _, h] = r;
    let ny = i64::from(ih) - i64::from(y) - i64::from(h);
    format!(
        "set cut_paste_input [stack 0]\nPosition {{\n translate {{{x} {ny}}}\n name PhotoCraft_uncrop_position\n label \"crop {x},{y} {w}x{h} of {iw}x{ih}\"\n}}\nCrop {{\n box {{0 0 {iw} {ih}}}\n reformat true\n crop false\n name PhotoCraft_uncrop_to_latlong\n}}\n",
        w = r[2]
    )
}

fn enabled(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no document open".into())
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: BOUNDS,
            label: "Camera Coverage Bounds",
            menu: &[],
            shortcut: None,
            params: r##"{…spherical.cameraCoverage params…} — the rectangle of the latlong the shot camera sees (soft edge included): {"x","y","width","height","wraps" (the seen part crosses the ±180° seam: the full width),"docWidth","docHeight","unseen" (the share of the crop's columns no shot sees),"nuke" (Position and Crop nodes that put the cropped image back in the full latlong)}; pair with image.crop"##,
            enabled,
            run: run_bounds,
            journal: false,
        },
        CommandSpec {
            id: STATE,
            label: "Spherical Setup",
            menu: &[],
            shortcut: None,
            params: r##"{"state":object|null (the app's Window › Spherical setup: shot cameras, crop, view; null clears it),"modified":bool=false (mark the file changed)} — kept in the document and saved in .pcraft only; no history step, no pixels. {"changed":bool}"##,
            enabled,
            run: run_state,
            journal: false,
        },
        CommandSpec {
            id: ID,
            label: "Camera Coverage",
            menu: &[],
            shortcut: None,
            params: r##"{"chan":text? (the text of a Nuke .chan camera: frame tx ty tz rx ry rz [vfov] per line),"frames":json? ([[frame,tx,ty,tz,rx,ry,rz,vfov?],…]),"camera":json? ([{"frame","translate":[x,y,z],"axes":[[right],[up],[forward]],"hfov"?,"vfov"?},…]: an Alembic camera, engine::alembic),"range":json? ([first,last]),"vfov":number? (degrees, when the file has none),"focal":number? (mm),"filmBack":json? ([h,v] mm),"aspect":number? (plate width/height=16/9, or from filmBack),"rotationOrder":text="ZXY","overscan":number=0 (0..4, the fraction added per side),"margin":number=5 (0..90°, the soft edge),"mode":text="coverage" (coverage|frames),"yawOffset":number=0 (degrees),"flip":bool=false,"upAxis":text="y" (y|z: z is a Z-up scene, Blender, 3ds Max, Unreal),"layer":id? (the active layer),"shots":json? ([{camera and lens keys of one shot},…]: several shots of one environment, up to 16, each over the shared keys here),"combine":text="union" (union|overlap: with shots, seen by any shot, or the share of the shots that see it)} — Window › Spherical › Camera Coverage Map: the layer's mask becomes the part of the latlong the shot camera sees, soft-edged (replacing a mask it had; the Background becomes Layer 0)"##,
            enabled,
            run,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spherical_setup_is_kept_in_the_document_without_a_history_step() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 64, "height": 32, "background": "white"})).unwrap();
        let st = s.active_mut().unwrap();
        st.saved_revision = st.revision;
        let steps = s.active().unwrap().history.undo_label().map(str::to_string);
        // The view turning: kept, the file still clean.
        let r = s.execute(STATE, json!({"state": {"view": {"yaw": 10}}})).unwrap();
        assert_eq!(r["changed"], true);
        let st = s.active().unwrap();
        assert_eq!(st.doc.spherical.as_deref(), Some(r#"{"view":{"yaw":10}}"#));
        assert!(!st.is_dirty());
        assert_eq!(st.history.undo_label().map(str::to_string), steps);
        // The same again changes nothing; a new camera marks the file changed.
        assert_eq!(s.execute(STATE, json!({"state": {"view": {"yaw": 10}}})).unwrap()["changed"], false);
        s.execute(STATE, json!({"state": {"shots": []}, "modified": true})).unwrap();
        assert!(s.active().unwrap().is_dirty());
        s.execute(STATE, json!({"state": null})).unwrap();
        assert!(s.active().unwrap().doc.spherical.is_none());
        assert!(s.execute(STATE, json!({"state": 3})).is_err());
        assert!(s.execute(STATE, json!({"state": "x"})).is_err());
    }

    #[test]
    fn looking_through_the_camera_points_where_it_looks() {
        // At rest a Nuke camera looks down −Z: the latlong's middle.
        let v = look_through(&json!({"chan": "1001 0 0 0 0 0 0 40\n1002 0 0 0 10 90 0 30", "aspect": 1.5}), 0).unwrap();
        assert_eq!(v.frame, 1001.0);
        assert!(v.yaw.abs() < 1e-9 && v.pitch.abs() < 1e-9, "{v:?}");
        assert!((v.vfov - 40.0).abs() < 1e-9);
        // The gate: the plate's tangents, 1.5 wide for 1 high; no overscan, the same.
        assert!((v.plate[1] - 20f64.to_radians().tan()).abs() < 1e-9 && (v.plate[0] / v.plate[1] - 1.5).abs() < 1e-9);
        assert_eq!(v.plate, v.overscan);
        let o = look_through(&json!({"chan": "1 0 0 0 0 0 0 40", "aspect": 2.0, "overscan": 0.1}), 0).unwrap();
        assert!((o.overscan[1] / o.plate[1] - 1.1).abs() < 1e-9 && (o.plate[0] / o.plate[1] - 2.0).abs() < 1e-9, "{o:?}");
        assert!(!v.outline.is_empty());
        // Turned +90° about Y it looks left; tilted +10° about X it looks up.
        let v = look_through(&json!({"chan": "1001 0 0 0 0 0 0 40\n1002 0 0 0 10 90 0 30", "aspect": 1.5}), 9).unwrap();
        assert_eq!(v.frame, 1002.0);
        assert!((v.yaw + 90.0).abs() < 1e-6 && (v.pitch - 10.0).abs() < 1e-6, "{v:?}");
        assert!(v.roll.abs() < 1e-9, "level: {v:?}");
        // Rolled +30° about Z in Nuke: the view's up leans left, the picture turned
        // counter-clockwise (−30 as ViewProjection::rolled has it); mirrored with Flip, +30.
        let r = look_through(&json!({"chan": "1 0 0 0 0 0 30 40"}), 0).unwrap();
        assert!((r.roll + 30.0).abs() < 1e-6, "{r:?}");
        let f = look_through(&json!({"chan": "1 0 0 0 0 0 30 40", "flip": true}), 0).unwrap();
        assert!((f.roll - 30.0).abs() < 1e-6, "{f:?}");
        // The yaw offset turns it with the latlong.
        let v = look_through(&json!({"chan": "1 0 0 0 0 0 0 40", "yawOffset": 30.0}), 0).unwrap();
        assert!((v.yaw.abs() - 30.0).abs() < 1e-6, "{v:?}");
        assert!(look_through(&json!({"chan": ""}), 0).is_err());
    }

    #[test]
    fn several_shots_combine_as_union_or_overlap() {
        // Shot A looks at the middle, shot B turned 180° (behind).
        let a = json!({"chan": "1 0 0 0 0 0 0 40"});
        let b = json!({"chan": "1 0 0 0 0 180 0 40", "aspect": 1.0});
        let p = json!({"aspect": 1.5, "margin": 0, "shots": [a, b]});
        let (gw, gh) = (64, 32);
        let g = preview_grid(&p, gw, gh).unwrap();
        let mid = 16 * gw + 32;
        let back = 16 * gw;
        assert!(g[mid] > 0.99 && g[back] > 0.99, "union: both seen");
        let o = preview_grid(&json!({"aspect": 1.5, "margin": 0, "shots": [a, b], "combine": "overlap"}), gw, gh).unwrap();
        assert!((o[mid] - 0.5).abs() < 0.01 && (o[back] - 0.5).abs() < 0.01, "overlap: one shot of two");
        // The shots' own keys win over the shared ones: B is square, A 1.5 wide.
        let (setups, _) = parse_all(&p).unwrap();
        assert!((setups[0].views[0].1.half[0] / setups[0].views[0].1.half[1] - setups[1].views[0].1.half[0] / setups[1].views[0].1.half[1]).abs() > 0.1);
        // One shot alone is the single camera.
        assert_eq!(
            preview_grid(&json!({"aspect": 1.5, "margin": 0, "shots": [a]}), gw, gh).unwrap(),
            preview_grid(&json!({"chan": "1 0 0 0 0 0 0 40", "aspect": 1.5, "margin": 0}), gw, gh).unwrap()
        );
        // Bad shots say which.
        let e = preview_grid(&json!({"shots": [a, {"chan": ""}]}), gw, gh).unwrap_err().to_string();
        assert!(e.contains("shot 1"), "{e}");
        assert!(preview_grid(&json!({"shots": []}), gw, gh).is_err());
        assert!(preview_grid(&json!({"shots": [a], "combine": "most"}), gw, gh).is_err());
        assert!(preview_grid(&json!({"shots": vec![a.clone(); 17]}), gw, gh).is_err());
        assert!(preview_grid(&json!({"shots": [1]}), gw, gh).is_err());
    }

    #[test]
    fn the_spread_is_how_far_apart_the_shots_were_filmed() {
        let a = json!({"chan": "1 0 0 0 0 0 0 40\n2 2 0 0 0 0 0 40"});
        let b = json!({"chan": "1 4 3 0 0 90 0 40"});
        assert!((spread(&json!({"shots": [a, b]})).unwrap() - (9.0f64 + 9.0).sqrt()).abs() < 1e-9);
        assert_eq!(spread(&json!({"chan": "1 5 5 5 0 0 0 40"})).unwrap(), 0.0);
    }

    #[test]
    fn two_shots_apart_crop_round_both_with_the_gap_between() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 720, "height": 360, "background": "white"})).unwrap();
        // A at the middle, B 120° to the right (Nuke: −120 about Y), both 40° high, square.
        let p = json!({"aspect": 1.0, "margin": 0, "shots": [{"chan": "1 0 0 0 0 0 0 40"}, {"chan": "1 0 0 0 0 -120 0 40"}]});
        let b = s.execute(BOUNDS, p).unwrap();
        let (x, w) = (b["x"].as_f64().unwrap(), b["width"].as_f64().unwrap());
        // From about −20° to about 140°: 160° of 360 → about 320 px of 720, starting near 320.
        assert!((w - 320.0).abs() < 20.0 && (x - 320.0).abs() < 15.0, "{b}");
        let unseen = b["unseen"].as_f64().unwrap();
        assert!(unseen > 0.4 && unseen < 0.6, "the 80° gap of 160°: {unseen}");
    }

    #[test]
    fn the_preview_grid_sees_the_middle_and_not_behind() {
        let g = preview_grid(&json!({"chan": "1 0 0 0 0 0 0 40", "aspect": 1.5, "margin": 0}), 64, 32).unwrap();
        assert_eq!(g.len(), 64 * 32);
        assert!(g[16 * 64 + 32] > 0.99, "the middle is seen");
        assert!(g[16 * 64] < 0.01, "behind is not");
        assert_eq!(preview_grid(&json!({"chan": "1 0 0 0 0 0 0 40"}), 0, 0).unwrap().len(), 2);
    }

    fn latlong(s: &mut Session) {
        s.execute("file.new", json!({"width": 720, "height": 360, "background": "white"})).unwrap();
    }

    /// Fills `r` of the active layer with `rgb` (opaque). On 0.24 `edit.fill` lives in engine-paint, which this
    /// crate's tests don't install, so the pixels are written directly.
    fn fill(s: &mut Session, r: photocraft_geom::Rect, rgb: [f32; 3]) {
        s.edit("test fill", |doc, active| {
            let id = active.expect("an active layer");
            let surf = crate::pixels_mut(doc.layer_mut(id).expect("the active layer"))?;
            let px: Vec<f32> = [rgb[0], rgb[1], rgb[2], 1.0].into_iter().take(surf.channels()).collect();
            surf.fill_rect(r, &px);
            Ok(())
        })
        .unwrap();
    }

    fn mask_at(s: &Session, id: u64, x: i32, y: i32) -> f32 {
        let d = s.active().unwrap();
        let l = d.doc.layer(photocraft_doc::LayerId(id)).unwrap();
        l.mask.as_ref().unwrap().surface.sample_channel(x, y, 0)
    }

    #[test]
    fn a_still_camera_masks_the_layer_softly() {
        let mut s = Session::new();
        latlong(&mut s);
        let before = s.active().unwrap().doc.layers.len();
        // Looking straight ahead: 40° tall, 1.5 wide (60° across), a 10° soft edge.
        let r = s.execute(ID, json!({"chan": "1001 0 0 0 0 0 0 40\n", "aspect": 1.5, "margin": 10})).unwrap();
        let id = r["layer"].as_u64().unwrap();
        // The image's own layer takes the mask: the Background becomes Layer 0, nothing is added.
        assert_eq!(s.active().unwrap().doc.layers.len(), before);
        assert_eq!(r["frames"], 1);
        assert_eq!(r["replaced"], false);
        assert!(s.active().unwrap().doc.background().is_none());
        // The middle of the latlong (2 px per degree) is seen, the back is not.
        assert!(mask_at(&s, id, 360, 180) > 0.99);
        assert!(mask_at(&s, id, 360 + 50, 180) > 0.99, "25° right is inside the 30° half width");
        assert!(mask_at(&s, id, 0, 180) < 0.01, "behind the camera");
        // Softly outside: 35° right is 5° past the edge, half way through the margin.
        let edge = mask_at(&s, id, 360 + 70, 180);
        assert!(edge > 0.2 && edge < 0.8, "{edge}");
        assert!(mask_at(&s, id, 360 + 100, 180) < 0.01);
        // Again: the mask is replaced, not stacked.
        assert_eq!(s.execute(ID, json!({"chan": "1001 0 0 0 0 0 0 40", "aspect": 1.5})).unwrap()["replaced"], true);
        // One History step each.
        s.execute("edit.undo", json!({})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.active().unwrap().doc.background().is_some(), "back to the Background, no mask");
    }

    #[test]
    fn a_pan_covers_its_path_and_frames_mode_shows_the_dwell() {
        let mut s = Session::new();
        latlong(&mut s);
        // Nuke's +Y turns left: a pan from straight ahead to 90° left over 10 frames.
        let chan: String = (0..=10).map(|k| format!("{} 0 0 0 0 {} 0 30\n", 1000 + k, k * 9)).collect();
        let r = s.execute(ID, json!({"chan": chan, "aspect": 1.0, "margin": 0})).unwrap();
        let id = r["layer"].as_u64().unwrap();
        for lon in [0, -30, -60, -90] {
            assert!(mask_at(&s, id, 360 + lon * 2, 180) > 0.99, "{lon}°");
        }
        assert!(mask_at(&s, id, 360 + 60, 180) < 0.01, "30° right is never seen");
        let c = r["coverage"].as_f64().unwrap();
        assert!(c > 0.05 && c < 0.3, "{c}");
        // Frames: the start is seen by a few frames, the middle of the pan by more.
        let r = s.execute(ID, json!({"chan": chan, "aspect": 1.0, "margin": 0, "mode": "frames"})).unwrap();
        let id = r["layer"].as_u64().unwrap();
        let (start, middle) = (mask_at(&s, id, 360 + 20, 180), mask_at(&s, id, 360 - 90, 180));
        assert!(middle > start, "{middle} {start}");
        assert!(middle < 1.0);
    }

    #[test]
    fn bad_camera_params_are_errors_not_crashes() {
        let mut s = Session::new();
        assert!(s.execute(ID, json!({"chan": "1 0 0 0 0 0 0 40"})).is_err(), "no document");
        latlong(&mut s);
        for p in [
            json!({}),
            json!({"chan": ""}),
            json!({"chan": "1 0 0 0 0 0 0"}),
            json!({"chan": "1 0 0 0 0 0 0 40", "range": [5, 9]}),
            json!({"chan": "1 0 0 0 0 0 0 40", "rotationOrder": "XXZ"}),
            json!({"chan": "1 0 0 0 0 0 0 40", "mode": "bogus"}),
            json!({"chan": "1 0 0 0 0 0 0 40", "margin": -1}),
            json!({"frames": [[1, 0, 0, 0, 0, "x", 0, 40]]}),
        ] {
            assert!(s.execute(ID, p.clone()).is_err(), "{p}");
        }
        // A focal length and film back stand in for a missing field of view.
        assert!(s.execute(ID, json!({"chan": "1 0 0 0 0 0 0", "focal": 35, "filmBack": [36, 24]})).is_ok());
        assert!(s.execute(ID, json!({"frames": [[1, 0, 0, 0, 0, 0, 0, 40]]})).is_ok());
    }

    #[test]
    fn bounds_wrap_the_seen_part_and_nuke_puts_it_back() {
        let mut s = Session::new();
        latlong(&mut s);
        // 60° wide, 40° tall, straight ahead (2 px per degree), no soft edge.
        let b = s.execute(BOUNDS, json!({"chan": "1 0 0 0 0 0 0 40", "aspect": 1.5, "margin": 0})).unwrap();
        let (x, w) = (b["x"].as_u64().unwrap(), b["width"].as_u64().unwrap());
        let (y, h) = (b["y"].as_u64().unwrap(), b["height"].as_u64().unwrap());
        assert_eq!(b["wraps"], false);
        // About ±28.6° across and ±20° (wider at the corners' latitude) tall, a pixel of padding.
        assert!((295..=305).contains(&x) && (415..=425).contains(&(x + w)), "{x} {w}");
        assert!((130..=142).contains(&y) && (218..=230).contains(&(y + h)), "{y} {h}");
        let nk = b["nuke"].as_str().unwrap();
        assert!(nk.contains(&format!("translate {{{x} {}}}", 360 - y - h)), "{nk}");
        assert!(nk.contains("box {0 0 720 360}"));
        // Looking back over the seam: the box is the full width.
        let back = s.execute(BOUNDS, json!({"chan": "1 0 0 0 0 180 0 40", "aspect": 1.5, "margin": 0})).unwrap();
        assert_eq!(back["wraps"], true);
        assert_eq!((back["x"].as_u64(), back["width"].as_u64()), (Some(0), Some(720)));
        // Bounds change nothing.
        let n = s.active().unwrap().doc.layers.len();
        assert_eq!(n, 1);
    }

    #[test]
    fn a_z_up_scene_is_turned_to_y_up() {
        let mut s = Session::new();
        latlong(&mut s);
        // Looking along +Y with Z up: forward, in a Z-up scene.
        let cam = json!([{"frame": 1, "axes": [[1, 0, 0], [0, 0, 1], [0, 1, 0]], "hfov": 60}]);
        let r = s.execute(ID, json!({"camera": cam, "aspect": 1.0, "margin": 0, "upAxis": "z"})).unwrap();
        let id = r["layer"].as_u64().unwrap();
        assert!(mask_at(&s, id, 360, 180) > 0.99, "the middle of the latlong");
        assert!(mask_at(&s, id, 360, 5) < 0.01);
        // Read as Y up, the same camera looks straight up.
        let r = s.execute(ID, json!({"camera": cam, "aspect": 1.0, "margin": 0})).unwrap();
        let id = r["layer"].as_u64().unwrap();
        assert!(mask_at(&s, id, 360, 2) > 0.99 && mask_at(&s, id, 360, 180) < 0.01);
        assert!(s.execute(ID, json!({"camera": cam, "upAxis": "x"})).is_err());
    }

    #[test]
    fn a_crop_to_coverage_keeps_the_latlong_and_grows_back_to_it() {
        // The Coverage tab's Crop Image and Uncrop: image.crop without deleting the cropped
        // pixels, then growing the canvas back around it.
        let mut s = Session::new();
        latlong(&mut s);
        fill(&mut s, photocraft_geom::Rect::new(10, 20, 40, 60), [1.0, 0.0, 0.0]);
        let b = s.execute(BOUNDS, json!({"chan": "1 0 0 0 0 0 0 40", "aspect": 1.5, "margin": 0})).unwrap();
        let g = |k: &str| b[k].as_i64().unwrap();
        let (x, y, w, h) = (g("x"), g("y"), g("width"), g("height"));
        s.execute("image.crop", json!({"x": x, "y": y, "width": w, "height": h, "deleteCroppedPixels": false})).unwrap();
        assert_eq!((s.active().unwrap().doc.size.width as i64, s.active().unwrap().doc.size.height as i64), (w, h));
        // Paint while cropped.
        fill(&mut s, photocraft_geom::Rect::new(0, 0, 4, 4), [0.0, 1.0, 0.0]);
        s.execute("image.crop", json!({"x": -x, "y": -y, "width": 720, "height": 360, "deleteCroppedPixels": false})).unwrap();
        let d = s.active().unwrap();
        assert_eq!((d.doc.size.width, d.doc.size.height), (720, 360));
        let px = |px: i32, py: i32| {
            let id = d.active_layer.unwrap();
            let l = d.doc.layer(id).unwrap();
            let surf = l.surface().unwrap();
            [0, 1, 2].map(|c| surf.sample_channel(px, py, c))
        };
        // The red kept outside the crop is back where it was; the green lands at the crop's corner.
        assert!(px(20, 30)[0] > 0.99 && px(20, 30)[1] < 0.01, "{:?}", px(20, 30));
        let (cx, cy) = (x as i32 + 1, y as i32 + 1);
        assert!(px(cx, cy)[1] > 0.99 && px(cx, cy)[0] < 0.01, "{:?}", px(cx, cy));
    }

    #[test]
    fn outlines_follow_the_frames() {
        let chan: String = (0..100).map(|k| format!("{} 0 0 0 0 {} 0 30\n", k, k)).collect();
        let (lines, range, n) = outlines(&json!({"chan": chan}), 10).unwrap();
        assert_eq!(n, 100);
        assert_eq!(range, [0.0, 99.0]);
        assert!(lines.len() >= 10 && lines.len() <= 14, "{}", lines.len());
        assert!(lines.iter().flatten().all(|p| (0.0..=1.0).contains(&p[0]) && (0.0..=1.0).contains(&p[1])));
    }
}

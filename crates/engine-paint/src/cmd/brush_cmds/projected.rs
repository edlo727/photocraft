//! `paint.projectedStroke`: a Brush or Eraser stroke drawn in the View › Equirectangular Live
//! Projection perspective view, written back to the equirect (latlong) pixels of the target.
//!
//! The stroke is rendered by the ordinary brush engine in *view* space, over the target's pixels
//! resampled into that view (`pre`); the result is `post`. Every target pixel whose direction
//! falls inside the stroke's view-space damage is then moved by `post − pre` sampled at its own
//! view position, so untouched detail is kept exactly and every blend mode, opacity and the
//! eraser work as they do on the flat canvas. One `edit` makes it one History step.

use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use super::{bad, damage_json, erase_locked, parse_points, resolve_brush, stroke_target, with_blend_mode};
use crate::equirect::{ViewProjection, view_rect_to_equirect};
use crate::{EngineError, Result, Session};

/// The view the stroke was drawn in, from `"projection": {"yaw", "pitch", "fov", "width", "height"}`
/// (or a rotated latlong view: [`ViewProjection::from_json`]).
fn projection(p: &Value) -> Result<ViewProjection> {
    let q = p.get("projection").ok_or_else(|| bad("paint.projectedStroke", "missing `projection`"))?;
    let g = |k: &str, d: f64| q.get(k).and_then(Value::as_f64).unwrap_or(d);
    let (w, h) = (g("width", 0.0), g("height", 0.0));
    if !(w >= 1.0 && h >= 1.0 && w <= 16384.0 && h <= 16384.0) {
        return Err(bad("paint.projectedStroke", "`projection.width` and `height` must be 1..=16384"));
    }
    Ok(ViewProjection::from_json(q, w, h))
}

/// Bilinear sample of `s` at pixel-centre position (x, y) (pixel i's centre is i + 0.5), wrapping
/// x around `w` and clamping y to the image rows.
pub(crate) fn sample_wrapped(s: &Surface, x: f64, y: f64, w: i32, h: i32, out: &mut [f32], tmp: &mut [f32]) {
    let (fx, fy) = (x - 0.5, y - 0.5);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
    let (x0, y0) = (x0 as i64, y0 as i64);
    out.iter_mut().for_each(|o| *o = 0.0);
    for (dy, wy) in [(0, 1.0 - ty), (1, ty)] {
        let yy = (y0 + dy).clamp(0, i64::from(h) - 1) as i32;
        for (dx, wx) in [(0, 1.0 - tx), (1, tx)] {
            let xx = (x0 + dx).rem_euclid(i64::from(w)) as i32;
            s.read_pixel(xx, yy, tmp);
            let k = wx * wy;
            for (o, v) in out.iter_mut().zip(tmp.iter()) {
                *o += v * k;
            }
        }
    }
}

/// Bilinear sample of a row-major `n`-channel buffer covering `r`, at a pixel-centre position;
/// edges clamp.
pub(crate) fn sample_buf(buf: &[f32], r: Rect, n: usize, x: f64, y: f64, out: &mut [f32]) {
    let (w, h) = (r.width() as i64, r.height() as i64);
    let (fx, fy) = (x - 0.5 - f64::from(r.x0), y - 0.5 - f64::from(r.y0));
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
    let (x0, y0) = (x0 as i64, y0 as i64);
    out.iter_mut().for_each(|o| *o = 0.0);
    for (dy, wy) in [(0, 1.0 - ty), (1, ty)] {
        let yy = (y0 + dy).clamp(0, h - 1) as usize;
        for (dx, wx) in [(0, 1.0 - tx), (1, tx)] {
            let xx = (x0 + dx).clamp(0, w - 1) as usize;
            let i = (yy * w as usize + xx) * n;
            let k = wx * wy;
            for (c, o) in out.iter_mut().enumerate() {
                *o += buf[i + c] * k;
            }
        }
    }
}

/// Resample the equirect target into view space over `r`.
pub(crate) fn to_view(target: &Surface, proj: &ViewProjection, r: Rect, iw: i32, ih: i32) -> Surface {
    use rayon::prelude::*;
    let n = target.channels();
    let row = r.width() as usize * n;
    let mut data = vec![0f32; row * r.height() as usize];
    if row > 0 {
        data.par_chunks_mut(row).enumerate().for_each(|(j, line)| {
            let y = r.y0 + j as i32;
            let (mut px, mut tmp) = (vec![0f32; n], vec![0f32; n]);
            for (i, x) in (r.x0..r.x1).enumerate() {
                let [u, v] = proj.view_to_equirect(f64::from(x) + 0.5, f64::from(y) + 0.5, f64::from(iw), f64::from(ih));
                sample_wrapped(target, u, v, iw, ih, &mut px, &mut tmp);
                line[i * n..(i + 1) * n].copy_from_slice(&px);
            }
        });
    }
    let mut s = Surface::new(target.format());
    s.write_region(r, &data);
    s
}

/// Write `post − pre` (view space, over `damage`) back into the equirect `target`, scaled by the
/// equirect `selection` coverage when there is one. Returns the equirect damage.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_back(
    target: &mut Surface,
    proj: &ViewProjection,
    pre: &Surface,
    post: &Surface,
    damage: Rect,
    iw: i32,
    ih: i32,
    selection: Option<&Surface>,
) -> Rect {
    write_back_sloped(target, proj, pre, post, None, damage, iw, ih, selection)
}

/// [`write_back`] with the change's `slope` per view pixel and channel over `damage` (row-major,
/// `d post / d pre − 1`, see [`stroke_slope`]): each target pixel moves by
/// `(post − pre) + slope · (target − pre)`, so what a stroke covers is covered at the target's
/// own resolution. Without it, the change is the same everywhere under a view pixel, and a view
/// showing the target smaller than its pixels left their detail showing through opaque paint.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_back_sloped(
    target: &mut Surface,
    proj: &ViewProjection,
    pre: &Surface,
    post: &Surface,
    slope: Option<&[f32]>,
    damage: Rect,
    iw: i32,
    ih: i32,
    selection: Option<&Surface>,
) -> Rect {
    if damage.is_empty() {
        return Rect::EMPTY;
    }
    let n = target.channels();
    // The change once, in view space (bilinear is linear: sampling post − pre is sampling post
    // minus sampling pre); non-finite differences (inf/NaN pixels) change nothing.
    let pre_px = pre.read_region(damage);
    let mut diff = post.read_region(damage);
    for (d, p) in diff.iter_mut().zip(&pre_px) {
        *d -= p;
        if !d.is_finite() {
            *d = 0.0;
        }
    }
    let slope = slope.filter(|s| s.len() == diff.len()).map(|s| s.iter().map(|v| if v.is_finite() { *v } else { 0.0 }).collect::<Vec<f32>>());
    // Which 8 × 8 view blocks changed at all: most of a long stroke's bounding box didn't.
    const B: i64 = 8;
    let (dw, dh) = (i64::from(damage.width()), i64::from(damage.height()));
    let (bw, bh) = ((dw + B - 1) / B, (dh + B - 1) / B);
    let mut blocks = vec![false; (bw * bh).max(0) as usize];
    for (i, px) in diff.chunks(n).enumerate() {
        let sloped = slope.as_ref().and_then(|s| s.get(i * n..(i + 1) * n)).is_some_and(|s| s.iter().any(|v| *v != 0.0));
        if sloped || px.iter().any(|v| *v != 0.0) {
            let (x, y) = (i as i64 % dw, i as i64 / dw);
            blocks[((y / B) * bw + x / B) as usize] = true;
        }
    }
    // A sample reads the 2 × 2 taps around it: grow the marks by one block.
    let marked = blocks.clone();
    for by in 0..bh {
        for bx in 0..bw {
            if marked[(by * bw + bx) as usize] {
                for (ox, oy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                    let (x, y) = (bx + ox, by + oy);
                    if x >= 0 && y >= 0 && x < bw && y < bh {
                        blocks[(y * bw + x) as usize] = true;
                    }
                }
            }
        }
    }
    let changed = |vx: f64, vy: f64| {
        let (x, y) = ((vx.floor() as i64 - i64::from(damage.x0)).clamp(0, dw - 1), (vy.floor() as i64 - i64::from(damage.y0)).clamp(0, dh - 1));
        blocks[((y / B) * bw + x / B) as usize]
    };
    let alpha = target.format().alpha.then(|| n - 1);
    let r = [f64::from(damage.x0), f64::from(damage.y0), f64::from(damage.x1), f64::from(damage.y1)];
    let mut total = Rect::EMPTY;
    for q in view_rect_to_equirect(proj, r, iw as u32, ih as u32, 1.0) {
        let rect = Rect::new(q[0] as i32, q[1] as i32, q[2] as i32, q[3] as i32);
        if rect.is_empty() {
            continue;
        }
        let mut buf = target.read_region(rect);
        let sel_buf = selection.map(|m| (m.read_region(rect), m.channels()));
        // Rows in parallel: a stroke near a pole touches the full image width.
        use rayon::prelude::*;
        let row = rect.width() as usize * n;
        let touched = buf
            .par_chunks_mut(row)
            .enumerate()
            .map(|(j, line)| {
                let y = rect.y0 + j as i32;
                let (mut b, mut sb, mut pb) = (vec![0f32; n], vec![0f32; n], vec![0f32; n]);
                let mut touched = false;
                for (i, x) in (rect.x0..rect.x1).enumerate() {
                    let Some([vx, vy]) = proj.equirect_to_view(f64::from(x) + 0.5, f64::from(y) + 0.5, f64::from(iw), f64::from(ih)) else { continue };
                    if !(vx >= r[0] && vx < r[2] && vy >= r[1] && vy < r[3]) || !changed(vx, vy) {
                        continue;
                    }
                    let k = match &sel_buf {
                        Some((m, mn)) => m[(j * rect.width() as usize + i) * mn].clamp(0.0, 1.0),
                        None => 1.0,
                    };
                    if k <= 0.0 {
                        continue;
                    }
                    sample_buf(&diff, damage, n, vx, vy, &mut b);
                    if let Some(s) = &slope {
                        sample_buf(s, damage, n, vx, vy, &mut sb);
                        sample_buf(&pre_px, damage, n, vx, vy, &mut pb);
                    }
                    for c in 0..n {
                        // The target's own detail against the view's: what the stroke keeps of it.
                        let detail = if slope.is_some() { sb[c] * (line[i * n + c] - pb[c]) } else { 0.0 };
                        let d = (b[c] + if detail.is_finite() { detail } else { 0.0 }) * k;
                        if d != 0.0 && d.is_finite() {
                            touched = true;
                            let v = line[i * n + c] + d;
                            line[i * n + c] = if Some(c) == alpha { v.clamp(0.0, 1.0) } else { v.max(0.0) };
                        }
                    }
                }
                touched
            })
            .reduce(|| false, |x, y| x || y);
        if touched {
            target.write_region(rect, &buf);
            total = if total.is_empty() { rect } else { total.union(&rect) };
        }
    }
    total
}

/// What a live projected stroke paints with.
pub(crate) enum PreviewKind {
    Brush {
        brush: Box<photocraft_paint::BrushSettings>,
        lock: bool,
    },
    /// The Clone Stamp: the rotated source in view space, painted through the stroke coverage.
    Clone {
        source: Surface,
        brush: Box<photocraft_paint::BrushSettings>,
        mode: photocraft_color::BlendMode,
        lock: bool,
    },
}

/// A projected stroke shown while it is drawn (View › Equirectangular Live Projection): the
/// target resampled into the whole view once, then every update renders the stroke so far with
/// the real brush engine (or the Clone Stamp's coverage and source) on a copy, and hands back an
/// RGBA8 overlay of what changed. Only view-sized buffers are touched, whatever the document
/// size; the commit (`paint.projectedStroke` / `paint.projectedClone`) reprojects on release.
pub struct ProjectedPreview {
    pre: Surface,
    view: Rect,
    /// The active selection resampled into the view: strokes are clipped by it.
    sel: Option<Surface>,
    pub(crate) kind: PreviewKind,
    /// A Brush or Eraser stroke rendered so far: each frame adds only its new points.
    live: Option<LiveBrush>,
}

/// The Brush preview's running stroke: its renderer, the view with the stroke so far, how many
/// points it has taken, the smoothing tail drawn last frame and everything it has changed.
struct LiveBrush {
    r: photocraft_paint::StrokeRenderer,
    post: Surface,
    taken: usize,
    tail: Rect,
    damage: Rect,
}

/// One preview frame: `px` (unmultiplied sRGB RGBA8, row-major) covers view pixels `rect`.
pub struct PreviewOverlay {
    pub rect: Rect,
    pub px: Vec<[u8; 4]>,
}

impl ProjectedPreview {
    /// A Brush or Eraser preview from `paint.projectedStroke` params (points unused).
    pub fn brush(s: &Session, p: &Value) -> Result<Self> {
        let proj = projection(p)?;
        let brush = with_blend_mode(resolve_brush(s, p, "paint.projectedStroke")?, p);
        let bg = s.tools.background;
        let bg_inks = s.tools.picked_role_cmyk(1);
        let (id, mut brush, _) = stroke_target(s, p, brush)?;
        let st = s.active().ok_or(EngineError::NoDocument)?;
        let mut doc = (*st.doc).clone();
        let (iw, ih) = (doc.size.width as i32, doc.size.height as i32);
        let view = Rect::new(0, 0, proj.w as i32, proj.h as i32);
        let sel = doc.selection.clone().map(|m| to_view(&m, &proj, view, iw, ih));
        let (surf, lock) = crate::channel_cmds::target_surface(&mut doc, id, p)?;
        erase_locked(&mut brush, lock, bg, bg_inks);
        Ok(Self { pre: to_view(surf, &proj, view, iw, ih), view, sel, kind: PreviewKind::Brush { brush: Box::new(brush), lock }, live: None })
    }

    pub(crate) fn with(pre: Surface, view: Rect, sel: Option<Surface>, kind: PreviewKind) -> Self {
        Self { pre, view, sel, kind, live: None }
    }

    /// Render `points` (view pixels, `[x, y, pressure]`). `None` when nothing shows yet or the
    /// target isn't RGB/gray.
    pub fn render(&mut self, points: &[[f64; 3]]) -> Option<PreviewOverlay> {
        self.render_toned(points, None)
    }

    /// [`Self::render`] shown through the view's 32-bit preview `tone` (exposure stops, gamma),
    /// as the canvas shows the document under it.
    ///
    /// A Brush or Eraser stroke is rendered incrementally: `points` must be the stroke so far, each
    /// call extending the last (only the new points are rendered, as the flat canvas's live
    /// stroke does). Re-rendering the whole stroke every frame made a big brush slow down as the
    /// stroke grew.
    pub fn render_toned(&mut self, points: &[[f64; 3]], tone: Option<[f32; 2]>) -> Option<PreviewOverlay> {
        let pts: Vec<photocraft_paint::StrokePoint> = points.iter().map(|q| photocraft_paint::StrokePoint::new(q[0], q[1], q[2] as f32)).collect();
        if pts.is_empty() {
            return None;
        }
        if let PreviewKind::Brush { brush, lock } = &self.kind {
            let lock = *lock;
            // A shorter stroke than before is a new one.
            if self.live.as_ref().is_none_or(|l| l.taken > pts.len()) {
                self.live = Some(LiveBrush {
                    r: photocraft_paint::StrokeRenderer::new(brush, Some(self.pre.format()), 1.0),
                    post: self.pre.clone(),
                    taken: 0,
                    tail: Rect::EMPTY,
                    damage: Rect::EMPTY,
                });
            }
            let live = self.live.as_mut()?;
            if let Some(new) = pts.get(live.taken..)
                && !new.is_empty()
            {
                live.r.push(new);
            }
            live.taken = pts.len();
            let (dmg, tail) = live.r.composite_live(live.tail, &self.pre, &mut live.post, self.sel.as_ref(), lock);
            live.tail = tail;
            live.damage = live.damage.union(&dmg).intersect(&self.view);
            if live.damage.is_empty() {
                return None;
            }
            return overlay_toned(&self.pre, &live.post, live.damage, tone);
        }
        let mut post = self.pre.clone();
        let damage = match &self.kind {
            PreviewKind::Brush { .. } => Rect::EMPTY,
            PreviewKind::Clone { source, brush, mode, lock } => {
                let stroke = photocraft_paint::Stroke { brush: (**brush).clone(), points: pts };
                let (bounds, cov) = photocraft_paint::retouch::stroke_coverage(&stroke);
                let work = bounds.intersect(&self.view);
                if work.is_empty() {
                    return None;
                }
                let cov = crop_cov(&cov, bounds, work);
                let paint = photocraft_paint::retouch::Region::read(source, work);
                photocraft_paint::retouch::apply_coverage(&mut post, work, &cov, brush.opacity, self.sel.as_ref(), *lock, &paint, *mode)
            }
        }
        .intersect(&self.view);
        if damage.is_empty() {
            return None;
        }
        overlay_toned(&self.pre, &post, damage, tone)
    }
}

/// `cov` (row-major over `from`) cut to `to` (inside `from`).
pub(crate) fn crop_cov(cov: &[f32], from: Rect, to: Rect) -> Vec<f32> {
    if from == to {
        return cov.to_vec();
    }
    let fw = from.width() as usize;
    let mut out = Vec::with_capacity(to.width() as usize * to.height() as usize);
    for y in to.y0..to.y1 {
        let row = (y - from.y0) as usize * fw;
        out.extend_from_slice(&cov[row + (to.x0 - from.x0) as usize..row + (to.x1 - from.x0) as usize]);
    }
    out
}

/// What the stroke changed over `r`, as an overlay: painted pixels as they now are (their own
/// alpha), erased ones as a translucent grey veil by how much was removed, unchanged ones clear.
pub(crate) fn overlay(pre: &Surface, post: &Surface, r: Rect) -> Option<PreviewOverlay> {
    overlay_toned(pre, post, r, None)
}

/// [`overlay`] through View › 32-bit Preview Options `tone` (exposure in stops, gamma), applied
/// to linear 32-bit values before they are encoded and clipped, as the GPU canvas applies it: a
/// stroke on an exposed-down HDR panorama otherwise showed at the unexposed brightness (and any
/// pixel a Screen or Add brush lifted slightly, at full brightness).
pub(crate) fn overlay_toned(pre: &Surface, post: &Surface, r: Rect, tone: Option<[f32; 2]>) -> Option<PreviewOverlay> {
    use photocraft_color::{ColorMode, SampleType};
    let f = pre.format();
    let n = f.channels();
    let gray = match f.mode {
        ColorMode::Rgb => false,
        ColorMode::Grayscale => true,
        _ => return None,
    };
    let linear = f.sample == SampleType::F32;
    // Linear-light gain 2^exposure and 1 / gamma (the canvas shader's `hdr`); only 32-bit
    // documents have the preview.
    let (gain, inv_gamma) = match tone {
        Some([e, g]) if linear && e.is_finite() && g.is_finite() && g > 0.0 => (2f32.powf(e.clamp(-20.0, 20.0)), 1.0 / g.max(0.01)),
        _ => (1.0, 1.0),
    };
    let (a, b) = (pre.read_region(r), post.read_region(r));
    let enc = |v: f32| -> u8 {
        let v = v.max(0.0);
        let v = if gain != 1.0 || inv_gamma != 1.0 { (v * gain).powf(inv_gamma) } else { v };
        let v = if linear { if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.min(1.0).powf(1.0 / 2.4) - 0.055 } } else { v };
        (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    };
    let px = a
        .chunks_exact(n)
        .zip(b.chunks_exact(n))
        .map(|(p, q)| {
            if p == q {
                return [0, 0, 0, 0];
            }
            let (pa, qa) = if f.alpha { (p[n - 1], q[n - 1]) } else { (1.0, 1.0) };
            if qa + 1e-4 < pa {
                let lost = ((pa - qa) * 0.6 * 255.0) as u8;
                return [150, 150, 150, lost];
            }
            let (r, g, b) = if gray { (q[0], q[0], q[0]) } else { (q[0], q[1], q[2]) };
            [enc(r), enc(g), enc(b), (qa.clamp(0.0, 1.0) * 255.0 + 0.5) as u8]
        })
        .collect();
    Some(PreviewOverlay { rect: r, px })
}

/// `paint.projectedStroke`: `paint.stroke` params with `points` in view pixels and the view's
/// `projection` camera; the brush size is in view pixels.
pub fn paint_projected_stroke(s: &mut Session, p: &Value) -> Result<Value> {
    let proj = projection(p)?;
    let pts = parse_points(p, "paint.projectedStroke")?;
    if pts.is_empty() {
        return Err(bad("paint.projectedStroke", "no points"));
    }
    let brush = with_blend_mode(resolve_brush(s, p, "paint.projectedStroke")?, p);
    let label = if brush.erase { "Eraser" } else { "Brush Tool" };
    let bg = s.tools.background;
    let bg_inks = s.tools.picked_role_cmyk(1);
    let (id, brush, _) = stroke_target(s, p, brush)?;
    // The stroke as the canvas already wrote it on a worker thread, for exactly these params
    // and this document: take its pixels instead of writing it again (the pause at pen-up).
    let live = s.live_commit.take().filter(|l| l.matches(s, "paint.projectedStroke", p, &pts));
    let dmg = s.edit(label, |doc, _| {
        let (iw, ih) = (doc.size.width as i32, doc.size.height as i32);
        let selection = doc.selection.clone();
        if iw < 2 || ih < 1 {
            return Err(EngineError::Other("document too small for a projected stroke".into()));
        }
        let (surf, lock) = crate::channel_cmds::target_surface(doc, id, p)?;
        if let Some(l) = live {
            *surf = l.surface;
            return Ok(l.bounds);
        }
        let mut brush = brush;
        erase_locked(&mut brush, lock, bg, bg_inks);
        Ok(project_stroke(surf, &proj, &pts, &brush, lock, selection.as_ref(), iw, ih))
    })?;
    Ok(damage_json(s, dmg))
}

/// Render `pts` (view pixels) with `brush` in view `proj` and write the change back into the
/// equirect `surf` (`iw` × `ih`), clipped by the equirect `selection`. Returns the equirect damage.
#[allow(clippy::too_many_arguments)]
fn project_stroke(
    surf: &mut Surface,
    proj: &ViewProjection,
    pts: &[photocraft_paint::StrokePoint],
    brush: &photocraft_paint::BrushSettings,
    lock: bool,
    selection: Option<&Surface>,
    iw: i32,
    ih: i32,
) -> Rect {
    // The view-space area the stroke can reach: its points, padded by the brush.
    let reach = (f64::from(brush.size) * 0.75 + 4.0).ceil();
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for q in pts {
        (x0, y0, x1, y1) = (x0.min(q.x), y0.min(q.y), x1.max(q.x), y1.max(q.y));
    }
    let work = Rect::new((x0 - reach).floor() as i32, (y0 - reach).floor() as i32, (x1 + reach).ceil() as i32, (y1 + reach).ceil() as i32)
        .intersect(&Rect::new(0, 0, proj.w as i32, proj.h as i32));
    if work.is_empty() {
        return Rect::EMPTY;
    }
    let pre = to_view(surf, proj, work, iw, ih);
    // The stroke once (its coverage), composited over the view and over a nudged copy of it:
    // how much of what is under it the stroke keeps (`stroke_slope`).
    let mut r = photocraft_paint::StrokeRenderer::new(brush, Some(pre.format()), 1.0);
    r.push(pts);
    r.finish();
    let mut post = pre.clone();
    let damage = r.composite(&pre, &mut post, None, lock, true).intersect(&work);
    if damage.is_empty() {
        return Rect::EMPTY;
    }
    let slope = stroke_slope(&mut r, &pre, &post, damage, lock);
    write_back_sloped(surf, proj, &pre, &post, Some(&slope), damage, iw, ih, selection)
}

/// `d post / d pre − 1` per view pixel and channel over `damage`: the stroke composited again
/// over `pre` nudged by a step (down from bright values, up from dark ones), so the target's
/// detail under the stroke is kept as the stroke keeps the view's: none under opaque Normal
/// paint, all of it outside the stroke. Exact for the blend modes that are linear in what is
/// under them (Normal, the Eraser, Screen, Multiply, Add...), to first order for the rest.
fn stroke_slope(r: &mut photocraft_paint::StrokeRenderer, pre: &Surface, post: &Surface, damage: Rect, lock: bool) -> Vec<f32> {
    let step = if pre.format().sample == photocraft_color::SampleType::U8 { 0.25 } else { 1.0 / 64.0 };
    let base = pre.read_region(damage);
    let mut nudged = pre.clone();
    nudged.write_region(damage, &base.iter().map(|v| if *v > 0.5 { v - step } else { v + step }).collect::<Vec<f32>>());
    // The nudge as stored (8- and 16-bit values round).
    let moved = nudged.read_region(damage);
    let mut after = nudged.clone();
    r.composite(&nudged, &mut after, None, lock, true);
    let (a, b) = (post.read_region(damage), after.read_region(damage));
    (0..base.len())
        .map(|i| {
            let dx = moved[i] - base[i];
            let k = if dx.abs() > 1e-6 { (b[i] - a[i]) / dx } else { 1.0 };
            if k.is_finite() { (k - 1.0).clamp(-1.0, 0.0) } else { 0.0 }
        })
        .collect()
}

/// The write a [`ProjectedStrokeJob`] runs on the target's pixels: returns what it changed.
pub(crate) type Write = Box<dyn FnOnce(&mut Surface) -> Result<Rect> + Send>;

/// A released projected stroke (`paint.projectedStroke` or `paint.projectedClone`), ready to be
/// written on a worker thread ([`ProjectedStrokeJob::run`]) while the canvas carries on: the
/// brush, the target's pixels and the selection as they were when it was prepared. Its result
/// is offered to the command ([`Session::offer_projected_stroke`]), which takes it when nothing
/// changed meanwhile.
pub struct ProjectedStrokeJob {
    commit: super::LiveCommit,
    write: Write,
}

/// A finished [`ProjectedStrokeJob`]: the target's new pixels.
pub struct ProjectedCommit(pub(crate) super::LiveCommit);

impl ProjectedCommit {
    /// The target's pixels with the stroke written.
    pub fn surface(&self) -> &Surface {
        &self.0.surface
    }
}

impl ProjectedStrokeJob {
    /// Prepare the stroke `p` (`paint.projectedStroke` params with its points) on the active
    /// document. Cheap: the pixels are shared until the job writes.
    pub fn prepare(s: &Session, p: &Value) -> Result<Self> {
        let proj = projection(p)?;
        let points = parse_points(p, "paint.projectedStroke")?;
        if points.is_empty() {
            return Err(bad("paint.projectedStroke", "no points"));
        }
        let brush = with_blend_mode(resolve_brush(s, p, "paint.projectedStroke")?, p);
        let bg = s.tools.background;
        let bg_inks = s.tools.picked_role_cmyk(1);
        let (id, mut brush, _) = stroke_target(s, p, brush)?;
        let st = s.active().ok_or(EngineError::NoDocument)?;
        let mut doc = (*st.doc).clone();
        let (iw, ih) = (doc.size.width as i32, doc.size.height as i32);
        if iw < 2 || ih < 1 {
            return Err(EngineError::Other("document too small for a projected stroke".into()));
        }
        let selection = doc.selection.clone();
        let (surf, lock) = crate::channel_cmds::target_surface(&mut doc, id, p)?;
        erase_locked(&mut brush, lock, bg, bg_inks);
        let surface = surf.clone();
        let pts = points.clone();
        let write: Write = Box::new(move |surf| Ok(project_stroke(surf, &proj, &pts, &brush, lock, selection.as_ref(), iw, ih)));
        Self::new(s, "paint.projectedStroke", p, points, surface, write)
    }

    /// A job for command `cmd` with params `p` (its `points` parsed as `points`) that runs
    /// `write` on `surface`, the target's pixels in the active document now.
    pub(crate) fn new(s: &Session, cmd: &str, p: &Value, points: Vec<photocraft_paint::StrokePoint>, surface: Surface, write: Write) -> Result<Self> {
        let st = s.active().ok_or(EngineError::NoDocument)?;
        let commit = super::LiveCommit {
            mixer: None,
            cmd: cmd.into(),
            base: (st.doc.id, st.revision),
            base_doc: std::sync::Arc::downgrade(&st.doc),
            params: p.clone(),
            seed: p.get("seed").and_then(Value::as_u64),
            points,
            surface,
            bounds: Rect::EMPTY,
        };
        Ok(Self { commit, write })
    }

    /// Write the stroke (the heavy part: any thread). Also returns the pixels before it and the
    /// changed rectangle, for the caller to prepare its upload. `None` when the write failed (the
    /// command then reports why).
    pub fn run(self) -> Option<(ProjectedCommit, Surface, Rect)> {
        let Self { mut commit, write } = self;
        let before = commit.surface.clone();
        commit.bounds = write(&mut commit.surface).ok()?;
        let bounds = commit.bounds;
        Some((ProjectedCommit(commit), before, bounds))
    }
}

/// The view projection from `projection` params (QA benchmark).
#[cfg(test)]
pub(crate) fn bench_view(q: &Value) -> ViewProjection {
    let g = |k: &str, d: f64| q.get(k).and_then(Value::as_f64).unwrap_or(d);
    ViewProjection::from_json(q, g("width", 1.0), g("height", 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brush_cmds::LiveStrokeExt;

    fn rgba(s: &Session, x: i32, y: i32) -> [f32; 4] {
        let d = s.active().unwrap();
        d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().rgba(x, y)
    }

    #[test]
    fn projected_stroke_paints_where_the_view_looks_and_undoes() {
        let mut s = crate::session();
        s.execute("file.new", json!({"width": 720, "height": 360, "background": "transparent"})).unwrap();
        // Look at yaw 90° (u = 540), straight ahead; dab the view centre in red.
        let p = json!({
            "points": [[200, 150], [200, 150]],
            "size": 20, "hardness": 1.0, "color": "#ff0000",
            "projection": {"yaw": 90.0, "pitch": 0.0, "fov": 90.0, "width": 400, "height": 300}
        });
        let r = s.execute("paint.projectedStroke", p).unwrap();
        let d = r["damage"].as_array().unwrap();
        assert!(d[2].as_u64().unwrap() > 0, "{r}");
        let c = rgba(&s, 540, 180);
        assert!(c[0] > 0.9 && c[3] > 0.9, "centre painted red: {c:?}");
        assert_eq!(rgba(&s, 180, 180)[3], 0.0, "the opposite side is untouched");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(rgba(&s, 540, 180)[3], 0.0, "undone");
    }

    fn red_dab(x: f64) -> Value {
        json!({
            "points": [[x, 150], [x + 40.0, 160]],
            "size": 30, "hardness": 0.8, "color": "#ff0000",
            "projection": {"kind": "latlong", "yaw": 30.0, "docWidth": 720, "docHeight": 360, "width": 400, "height": 300}
        })
    }

    /// The document pixel under view point (x, y) of `red_dab`'s view.
    fn under(x: f64, y: f64) -> (i32, i32) {
        let q = &red_dab(0.0)["projection"];
        let [u, v] = ViewProjection::from_json(q, 400.0, 300.0).view_to_equirect(x, y, 720.0, 360.0);
        (u as i32, v as i32)
    }

    #[test]
    fn a_stroke_written_on_a_worker_thread_lands_as_the_command_would_paint_it() {
        let new = || {
            let mut s = crate::session();
            s.execute("file.new", json!({"width": 720, "height": 360, "background": "transparent"})).unwrap();
            s
        };
        let mut direct = new();
        direct.execute("paint.projectedStroke", red_dab(150.0)).unwrap();
        let mut s = new();
        let job = ProjectedStrokeJob::prepare(&s, &red_dab(150.0)).unwrap();
        let (done, _, bounds) = std::thread::spawn(move || job.run()).join().unwrap().unwrap();
        assert!(!bounds.is_empty());
        s.offer_projected_stroke(done);
        s.execute("paint.projectedStroke", red_dab(150.0)).unwrap();
        assert!(s.live_commit.is_none(), "the offer is used up");
        let hit = under(170.0, 155.0);
        assert!(rgba(&s, hit.0, hit.1)[3] > 0.5, "painted at {hit:?}");
        for (x, y) in [(0, 0), hit, (hit.0 + 12, hit.1 + 6), (hit.0 + 300, hit.1)] {
            assert_eq!(rgba(&s, x, y), rgba(&direct, x, y), "({x}, {y})");
        }
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(rgba(&s, hit.0, hit.1)[3], 0.0, "one History step");
    }

    #[test]
    fn a_worker_stroke_prepared_before_another_edit_is_painted_again() {
        let mut s = crate::session();
        s.execute("file.new", json!({"width": 720, "height": 360, "background": "transparent"})).unwrap();
        let job = ProjectedStrokeJob::prepare(&s, &red_dab(150.0)).unwrap();
        // Another stroke lands first: the job's pixels lack it and must not be taken.
        s.execute("paint.projectedStroke", red_dab(300.0)).unwrap();
        let (other, mine) = (under(320.0, 155.0), under(170.0, 155.0));
        let second = rgba(&s, other.0, other.1);
        assert!(second[3] > 0.5, "{second:?}");
        s.offer_projected_stroke(job.run().unwrap().0);
        s.execute("paint.projectedStroke", red_dab(150.0)).unwrap();
        assert_eq!(rgba(&s, other.0, other.1), second, "the other stroke is kept");
        assert!(rgba(&s, mine.0, mine.1)[3] > 0.5);
    }

    #[test]
    fn an_opaque_stroke_in_a_zoomed_out_view_covers_the_detail_under_it() {
        // A one-pixel checker on an opaque layer, painted at a quarter size: the old detail must
        // not show through the brush colour (it did, as speckle, on a background layer).
        let mut s = crate::session();
        s.execute("file.new", json!({"width": 720, "height": 360, "background": "white"})).unwrap();
        let id = s.active().unwrap().active_layer.unwrap();
        s.edit("checker", |doc, _| {
            let surf = doc.layer_mut(id).unwrap().surface_mut().unwrap();
            let n = surf.channels();
            let mut d = vec![1f32; 720 * 360 * n];
            for y in 0..360 {
                for x in 0..720 {
                    if (x + y) % 2 == 0 {
                        d[(y * 720 + x) * n..][..3].fill(0.0);
                    }
                }
            }
            surf.write_region(Rect::new(0, 0, 720, 360), &d);
            Ok(())
        })
        .unwrap();
        let view = json!({"kind": "latlong", "yaw": 0.0, "scale": 0.25, "centerY": 180.0, "docWidth": 720, "docHeight": 360, "width": 180, "height": 90});
        let p = json!({"points": [[80.0, 45.0], [100.0, 45.0]], "size": 12, "hardness": 100, "color": "#804020", "projection": view});
        s.execute("paint.projectedStroke", p).unwrap();
        // Doc (360, 180) is view (90, 45): the middle of the stroke.
        for (x, y) in [(360, 180), (361, 180), (360, 181), (350, 178)] {
            let c = rgba(&s, x, y);
            assert!((c[0] - 0.502).abs() < 0.02 && (c[1] - 0.251).abs() < 0.02 && (c[2] - 0.125).abs() < 0.02, "({x}, {y}): {c:?}");
        }
        // Outside the stroke the checker is untouched.
        assert_eq!(rgba(&s, 360, 40)[0], 0.0);
        assert_eq!(rgba(&s, 361, 40)[0], 1.0);
    }

    #[test]
    fn the_overlay_shows_32_bit_values_through_the_view_exposure() {
        use photocraft_color::{ColorMode, PixelFormat, SampleType};
        let f = PixelFormat { mode: ColorMode::Rgb, sample: SampleType::F32, alpha: true };
        let r = Rect::new(0, 0, 1, 1);
        let mut pre = Surface::new(f);
        pre.write_region(r, &[0.5, 0.5, 0.5, 1.0]);
        let mut post = Surface::new(f);
        // An HDR value a Screen brush lifted a little.
        post.write_region(r, &[4.0, 0.52, 0.5, 1.0]);
        let plain = overlay(&pre, &post, r).unwrap().px[0];
        assert_eq!(plain[0], 255, "clipped without the preview");
        // Three stops down: 4.0 → 0.5 linear (188 encoded), 0.52 → 0.065 (72).
        let toned = overlay_toned(&pre, &post, r, Some([-3.0, 1.0])).unwrap().px[0];
        assert!((i32::from(toned[0]) - 188).abs() <= 1, "{toned:?}");
        assert!((i32::from(toned[1]) - 72).abs() <= 2, "{toned:?}");
        assert_eq!(toned[3], 255);
        // 8- and 16-bit documents have no 32-bit preview.
        let f8 = PixelFormat { sample: SampleType::U8, ..f };
        let (mut a, mut b) = (Surface::new(f8), Surface::new(f8));
        a.write_region(r, &[0.5, 0.5, 0.5, 1.0]);
        b.write_region(r, &[0.8, 0.5, 0.5, 1.0]);
        assert_eq!(overlay_toned(&a, &b, r, Some([-3.0, 1.0])).unwrap().px, overlay(&a, &b, r).unwrap().px);
    }

    #[test]
    fn live_preview_shows_the_brush_colour_with_its_tip_alpha() {
        let mut s = crate::session();
        s.execute("file.new", json!({"width": 720, "height": 360, "background": "transparent"})).unwrap();
        let p = json!({
            "size": 30, "hardness": 0.0, "color": "#ff0000",
            "projection": {"yaw": 0.0, "pitch": 0.0, "fov": 90.0, "width": 400, "height": 300}
        });
        let mut live = ProjectedPreview::brush(&s, &p).unwrap();
        let o = live.render(&[[200.0, 150.0, 1.0]]).expect("a dab shows");
        let at = |x: i32, y: i32| o.px[((y - o.rect.y0) * o.rect.width() as i32 + (x - o.rect.x0)) as usize];
        let c = at(200, 150);
        assert!(c[0] > 240 && c[1] < 10 && c[3] > 200, "centre is opaque red, not black: {c:?}");
        // A soft tip: the edge is fainter, and the corners of the dab's box stay clear.
        assert!(at(212, 150)[3] < c[3]);
        assert_eq!(at(o.rect.x0, o.rect.y0)[3], 0, "not a square stamp");
        // Nothing was written to the document.
        assert_eq!(rgba(&s, 360, 180)[3], 0.0);
    }

    #[test]
    fn the_live_preview_renders_only_new_points_and_matches_the_whole_stroke() {
        let mut s = crate::session();
        s.execute("file.new", json!({"width": 720, "height": 360, "background": "white"})).unwrap();
        let p = json!({
            "size": 40, "hardness": 50, "color": "#3060c0", "smoothing": 0.3,
            "projection": {"yaw": 0.0, "pitch": 0.0, "fov": 90.0, "width": 400, "height": 300}
        });
        let pts: Vec<[f64; 3]> = (0..30).map(|i| [80.0 + i as f64 * 8.0, 150.0 + (i as f64 * 0.4).sin() * 40.0, 0.4 + i as f64 / 50.0]).collect();
        // Frame by frame, a few points at a time.
        let mut live = ProjectedPreview::brush(&s, &p).unwrap();
        let mut last = None;
        for n in (3..=pts.len()).step_by(4).chain([pts.len()]) {
            last = live.render(&pts[..n]);
        }
        let step = last.expect("the stroke shows");
        // The whole stroke at once, in a fresh preview.
        let whole = ProjectedPreview::brush(&s, &p).unwrap().render(&pts).expect("the stroke shows");
        assert_eq!(step.rect, whole.rect);
        let diff = step.px.iter().zip(&whole.px).map(|(a, b)| (0..4).map(|c| i32::from(a[c]).abs_diff(i32::from(b[c]))).max().unwrap_or(0)).max().unwrap_or(0);
        assert!(diff <= 1, "incremental and whole differ by {diff}");
        // A new, shorter stroke starts again.
        let again = live.render(&pts[..2]).expect("a dab shows");
        assert!(again.rect.width() < whole.rect.width());
    }

    #[test]
    fn projected_stroke_across_the_seam_paints_both_edges() {
        let mut s = crate::session();
        s.execute("file.new", json!({"width": 720, "height": 360, "background": "transparent"})).unwrap();
        let p = json!({
            "points": [[200, 150]], "size": 40, "hardness": 1.0, "color": "#0000ff",
            "projection": {"yaw": 180.0, "pitch": 0.0, "fov": 90.0, "width": 400, "height": 300}
        });
        s.execute("paint.projectedStroke", p).unwrap();
        assert!(rgba(&s, 1, 180)[3] > 0.9, "left edge painted: {:?}", rgba(&s, 1, 180));
        assert!(rgba(&s, 718, 180)[3] > 0.9, "right edge painted: {:?}", rgba(&s, 718, 180));
    }
}

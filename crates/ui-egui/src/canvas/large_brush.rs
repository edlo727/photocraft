//! Brush › Large Brush Mode (PhotoCraft VFX 0.7, ported onto 0.24's tool host): while the pen
//! is down the Brush's dabs are drawn on the GPU (`gpu_canvas::stroke_overlay`, laid over the
//! canvas or painted into the layer in its place in the stack by the compositor), and the
//! document is untouched until release, when `paint.stroke` renders the stroke once at full
//! precision with the same points and seed, off the UI thread ([`QueuedCommit`]). The next
//! stroke can start at once; released strokes land in order as their writes finish, and every
//! command (except the brush/colour/layer-selection ones, [`tool_state_only`]) lands them first.
//!
//! Differences from VFX 0.7: landing refreshes the stroke's damage in one go (VFX's banded
//! landing needed its own GPU canvas band refresh, not in 0.24's canvas), and the stroke-trace
//! timing lines and the ⌥-click pick of strokes still writing are left out (a pick lands them
//! first, as any command does).

use photocraft_engine::brush_cmds::LiveStrokeExt;
use photocraft_engine::brush_cmds::gpu_preview::{DabPreview, GpuDab};
use photocraft_geom::Rect as DRect;
use serde_json::json;

use super::PhotocraftApp;
use super::paint_tool::PaintStroke;
use super::strokes::{stroke_command, stroke_params};
use crate::state::Tool;

/// A Large Brush Mode stroke being drawn.
pub(crate) struct GpuStroke {
    preview: DabPreview,
    pub(super) doc: photocraft_doc::DocId,
    /// The overlay slot showing it.
    slot: usize,
    /// Stroke points drawn so far.
    fed: usize,
    /// Every dab drawn so far.
    dabs: Vec<GpuDab>,
    /// Painted into its layer by the compositor (each frame recomposites where new dabs land,
    /// `live_damage`), not laid over the canvas.
    in_layer: bool,
}

/// A released Large Brush Mode stroke waiting to land in the document: its overlay slot keeps
/// showing it meanwhile. Strokes land in release order; each is set up on the session (and its
/// full-precision render started on a worker thread) once the one before it has landed.
pub(crate) struct QueuedCommit {
    slot: usize,
    cmd: &'static str,
    p: serde_json::Value,
    doc: photocraft_doc::DocId,
    /// The worker rendering it, once started.
    rx: Option<std::sync::mpsc::Receiver<Result<photocraft_engine::brush_cmds::LiveStroke, String>>>,
    /// The brush and colours as they were at release: the stroke renders and lands with them.
    tools: photocraft_engine::ToolState,
}

/// The app's Large Brush Mode state.
#[derive(Default)]
pub(crate) struct LargeBrush {
    pub(crate) stroke: Option<GpuStroke>,
    pub(crate) commits: std::collections::VecDeque<QueuedCommit>,
    /// Landed strokes whose overlays wait for the canvas refresh that shows them: slot, document, frames waited.
    pub(crate) landed: Vec<(usize, photocraft_doc::DocId, u32)>,
    /// Where strokes painted into layers drew since the canvas last recomposited.
    pub(crate) live_damage: Option<(photocraft_doc::DocId, DRect)>,
    /// A landing is running (`app.run` inside it must not land again).
    landing: bool,
}

/// Document rect `dabs` reach, with a pixel to spare.
fn dab_rect(dabs: &[GpuDab]) -> DRect {
    dabs.iter().filter(|d| d.reach.is_finite() && d.center.iter().all(|v| v.is_finite())).fold(DRect::EMPTY, |b, d| {
        let r = d.reach + 2.0;
        let x0 = (d.center[0] - r).floor().clamp(-1e9, 1e9) as i32;
        let y0 = (d.center[1] - r).floor().clamp(-1e9, 1e9) as i32;
        let x1 = (d.center[0] + r).ceil().clamp(-1e9, 1e9) as i32;
        let y1 = (d.center[1] + r).ceil().clamp(-1e9, 1e9) as i32;
        b.union(&DRect::new(x0, y0, x1.max(x0 + 1), y1.max(y0 + 1)))
    })
}

/// New dabs of a stroke painted into its layer: the canvas recomposites where they land.
fn live_damage(app: &mut PhotocraftApp, doc: photocraft_doc::DocId, dabs: &[GpuDab]) {
    let r = dab_rect(dabs);
    if r.is_empty() {
        return;
    }
    let lb = &mut app.large_brush;
    lb.live_damage = Some(match lb.live_damage {
        Some((d, old)) if d == doc => (doc, old.union(&r)),
        _ => (doc, r),
    });
}

/// Where `doc`'s canvas must recomposite for strokes painted into layers since it last did.
pub(crate) fn take_live_damage(app: &mut PhotocraftApp, doc: photocraft_doc::DocId) -> Option<DRect> {
    match app.large_brush.live_damage {
        Some((d, r)) if d == doc => {
            app.large_brush.live_damage = None;
            Some(r)
        }
        _ => None,
    }
}

/// Landed strokes of `doc` painted into their layers stop now, before the refresh that draws
/// their written pixels: the compositor would otherwise lay them in once more over those.
pub(crate) fn end_landed_in_layer(app: &mut PhotocraftApp, gpu: &crate::gpu_canvas::GpuCanvas, doc: photocraft_doc::DocId) {
    app.large_brush.landed.retain(|&(slot, d, _)| {
        if d == doc && gpu.stroke_in_layer(slot) {
            gpu.stroke_end(slot);
            return false;
        }
        true
    });
}

/// The pen's points `from..` of `stroke`, with the pressure, tilt, rotation and times the
/// commit's `paint.stroke` gets for them.
fn stroke_points(app: &PhotocraftApp, stroke: &PaintStroke, from: usize) -> Vec<photocraft_paint::StrokePoint> {
    (from..stroke.points.len()).filter_map(|i| Some(app.stylus.stroke_point(i, stroke.points.get(i)?))).collect()
}

/// Start a Large Brush Mode stroke for the press just made, when the option is on and the
/// stroke qualifies (`DabPreview::begin_or_why`). `None` keeps the normal live stroke, and the
/// status bar says why the option didn't apply. Released strokes still writing keep showing in
/// their own slots; only when all are taken does the oldest land first.
pub(super) fn begin(app: &mut PhotocraftApp, stroke: &PaintStroke) -> Option<GpuStroke> {
    if !app.ui.tool_options.large_brush_mode || stroke.tool != Tool::Brush {
        return None;
    }
    if app.gpu.as_ref().is_some_and(|gpu| !gpu.stroke_slot_free()) {
        land_oldest(app);
    }
    match try_begin(app, stroke) {
        Ok(g) => {
            if g.in_layer {
                live_damage(app, g.doc, &g.dabs);
            }
            Some(g)
        }
        Err(why) => {
            app.ui.status = format!("{} {why}", tl!("Large Brush Mode isn't used for this stroke:"));
            app.ui.status_error = false;
            None
        }
    }
}

fn try_begin(app: &PhotocraftApp, d: &PaintStroke) -> Result<GpuStroke, String> {
    static STROKES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    if d.erase || d.clear {
        return Err("erasing".into());
    }
    if stroke_command(app, d.tool) != "paint.stroke" {
        return Err("the brush is in Pencil mode".into());
    }
    let gpu = app.gpu.clone().ok_or("no GPU canvas (CPU rendering)")?;
    if gpu.fault().is_some() {
        return Err("the GPU canvas failed (CPU rendering)".into());
    }
    let st = app.session.active().ok_or("no document")?;
    let (doc, size) = (st.doc.id, [st.doc.size.width, st.doc.size.height]);
    // The overlay draws in the GPU canvas: the document's display textures must exist.
    if !gpu.has(doc.0, size) {
        let why = app.render_path.current(doc.0).map_or("not on the GPU canvas", |r| r.kind());
        return Err(format!("the canvas is drawn on the CPU ({why})"));
    }
    // The commit must reuse the jitter seed: by default it comes from the whole point list.
    let n = STROKES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let seed = (crate::gpu_canvas::now_ms().to_bits()).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ n;
    let mut p = stroke_params(app, d, &app.stylus.stroke_points(&d.points));
    p["seed"] = json!(seed);
    let mut preview = match DabPreview::begin_or_why(&app.session, &p) {
        Ok(Ok(preview)) => preview,
        Ok(Err(why)) => return Err(why.into()),
        Err(e) => return Err(e.to_string()),
    };
    // Painted into its layer by the GPU compositor, in its place in the stack; laid over the
    // canvas where that is exact (a Normal layer with nothing over it and no mask) or where the
    // compositor doesn't draw the document.
    let needs_place = !preview.on_top
        || st.doc.layer(preview.layer).is_some_and(|l| l.mask.as_ref().is_some_and(|m| m.enabled) || l.clipped)
        || covered_above(&st.doc, preview.layer, st.doc.bounds());
    let in_layer = needs_place && preview.in_layer && app.render_path.current(doc.0).is_none();
    if !in_layer && !preview.on_top {
        let what = if preview.mode == photocraft_color::BlendMode::Normal { "the layer's blend mode" } else { "the brush mode" };
        return Err(format!("{what} isn't Normal and the stroke can't be painted into its layer on the GPU"));
    }
    let slot = if in_layer {
        let blend = (preview.mode, preview.float);
        gpu.stroke_begin(doc.0, size, app.current_zoom(), preview.color, preview.brush_opacity, preview.linear, Some((preview.layer, preview.lock)), blend)
    } else {
        gpu.stroke_begin(doc.0, size, app.current_zoom(), preview.color, preview.opacity, preview.linear, None, (photocraft_color::BlendMode::Normal, false))
    }
    .ok_or("the GPU couldn't start the overlay")?;
    let pts = stroke_points(app, d, 0);
    let dabs = preview.push(&pts);
    gpu.stroke_dabs(slot, &dabs);
    Ok(GpuStroke { preview, doc, slot, fed: d.points.len(), dabs, in_layer })
}

/// Whether a visible layer above `layer` in `doc` can show over `region`: pixel layers with
/// content there, and every other kind (adjustments, fills, type, groups' own effects).
fn covered_above(doc: &photocraft_doc::Document, layer: photocraft_doc::LayerId, region: DRect) -> bool {
    let walk = doc.walk();
    let Some(at) = walk.iter().position(|(_, _, l)| l.id == layer) else { return true };
    walk.iter().skip(at + 1).any(|(_, _, l)| {
        l.visible
            && match l.surface() {
                Some(s) if l.children().is_none() => s.default_pixel().iter().any(|v| *v != 0.0) || region.tiles().any(|c| s.tile(c).is_some()),
                _ => l.children().is_none(),
            }
    })
}

/// Draw the stroke points the Large Brush Mode stroke hasn't seen yet. True while there is one.
pub(super) fn feed(app: &mut PhotocraftApp, stroke: &PaintStroke) -> bool {
    if app.large_brush.stroke.is_none() {
        return false;
    }
    let Some(gpu) = app.gpu.clone() else {
        end_stroke(app);
        return true;
    };
    let from = app.large_brush.stroke.as_ref().map_or(0, |g| g.fed);
    let pts = stroke_points(app, stroke, from);
    if pts.is_empty() {
        return true;
    }
    let started = crate::gpu_canvas::now_ms();
    let mut fresh = None;
    if let Some(g) = app.large_brush.stroke.as_mut() {
        g.fed = stroke.points.len();
        let dabs = g.preview.push(&pts);
        gpu.stroke_dabs(g.slot, &dabs);
        if g.in_layer {
            fresh = Some((g.doc, dabs.clone()));
        }
        g.dabs.extend(dabs);
    }
    if let Some((doc, dabs)) = fresh {
        live_damage(app, doc, &dabs);
        super::textures::refresh_live_now(app);
    }
    app.perf.stage.stroke_ms += crate::gpu_canvas::now_ms() - started;
    craft::ui::runtime::frame::request_repaint(app.ctx());
    true
}

/// The release of a Large Brush Mode stroke: it joins the queue of strokes to land, rendered
/// once at full precision with the seed its overlay's dabs used, off the UI thread; its overlay
/// keeps showing it meanwhile. False when the stroke isn't one (the caller commits as usual).
pub(super) fn commit(app: &mut PhotocraftApp, d: &PaintStroke) -> bool {
    let Some(mut g) = app.large_brush.stroke.take() else { return false };
    // The release frame's points and the stroke's finishing dabs (smoothing's catch-up) first,
    // so the overlay shows every dab the commit paints.
    let rest = stroke_points(app, d, g.fed);
    let mut tail = g.preview.push(&rest);
    tail.extend(g.preview.finish());
    if let Some(gpu) = &app.gpu {
        gpu.stroke_dabs(g.slot, &tail);
    }
    if g.in_layer {
        live_damage(app, g.doc, &tail);
    }
    g.dabs.extend(tail);
    let mut p = stroke_params(app, d, &app.stylus.stroke_points(&d.points));
    p["seed"] = json!(g.preview.seed);
    // Its layer too: selecting another before it lands mustn't move it there.
    p["layer"] = json!(g.preview.layer.0);
    let mut c = QueuedCommit { slot: g.slot, cmd: stroke_command(app, d.tool), p, doc: g.doc, rx: None, tools: app.session.tools.clone() };
    // The first in line starts rendering now; later ones when those before them land.
    if app.large_brush.commits.is_empty() {
        start_commit(app, &mut c);
    }
    app.large_brush.commits.push_back(c);
    true
}

/// Run `f` with the session's tool state (brush, colours) set to `tools`, then put the current one back.
fn with_tools<R>(app: &mut PhotocraftApp, tools: &photocraft_engine::ToolState, f: impl FnOnce(&mut PhotocraftApp) -> R) -> R {
    let current = std::mem::replace(&mut app.session.tools, tools.clone());
    let r = f(app);
    app.session.tools = current;
    r
}

/// Commands that change only the brush, the colours, the tool or which layers are selected: they
/// don't read or change the document's pixels, so they run at once, over Large Brush Mode
/// strokes still being written (which keep the brush, colours and layer they were painted with).
pub(crate) fn tool_state_only(id: &str) -> bool {
    matches!(
        id,
        "layer.select"
            | "layer.selectTop"
            | "layer.selectBottom"
            | "layer.selectAbove"
            | "layer.selectBelow"
            | "layer.selectInRect"
            | "layer.selectLinkedLayers"
            | "layer.selectUnderCursor"
            | "tools.setBrush"
            | "tools.setColors"
            | "tools.swapColors"
            | "tools.defaultColors"
            | "tools.increaseBrushSize"
            | "tools.decreaseBrushSize"
            | "tools.increaseBrushHardness"
            | "tools.decreaseBrushHardness"
            | "tools.rotateBrush"
            | "tools.nextBrush"
            | "tools.previousBrush"
            | "tools.firstBrush"
            | "tools.lastBrush"
    )
}

/// The threads Large Brush Mode strokes are written on: every core but two (one at least),
/// apart from the shared pool the UI's parallel work runs on. `None` if it can't be made.
#[cfg(not(target_arch = "wasm32"))]
fn commit_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
        rayon::ThreadPoolBuilder::new().num_threads(cores.saturating_sub(2).max(1)).thread_name(|i| format!("pc-stroke-commit-{i}")).build().ok()
    })
    .as_ref()
}

/// Start rendering `c` on a worker thread (the engine's live stroke over its points and seed).
/// False when it can't start that way (the land renders it then).
fn start_commit(app: &mut PhotocraftApp, c: &mut QueuedCommit) -> bool {
    let prepared = with_tools(app, &c.tools, |app| photocraft_engine::brush_cmds::LiveStroke::prepare_with(&app.session, c.cmd, &c.p));
    let Ok((mut live, pts)) = prepared else { return false };
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("pc-stroke-commit".into())
        .spawn(move || {
            // The changed tiles are converted to the canvas's texels here too, so the frame that
            // lands the stroke only uploads them.
            let write = |live: &mut photocraft_engine::brush_cmds::LiveStroke| {
                let r = live.push(&pts);
                if r.is_ok()
                    && let Some((surf, pre, bounds)) = live.painted()
                {
                    photocraft_gpu::preconvert(surf, bounds, Some(pre));
                }
                r
            };
            #[cfg(not(target_arch = "wasm32"))]
            let r = match commit_pool() {
                Some(pool) => pool.install(|| write(&mut live)),
                None => write(&mut live),
            };
            #[cfg(target_arch = "wasm32")]
            let r = write(&mut live);
            let _ = tx.send(r.map(|_| live).map_err(|e| e.to_string()));
        })
        .is_ok();
    if spawned {
        c.rx = Some(rx);
    }
    spawned
}

/// Land queued Large Brush Mode strokes, oldest first: those whose writes are done, or every
/// one when `wait` (before any command, and before a stroke that isn't Large Brush Mode, so
/// the document they see has them). Each landed stroke's overlay goes with the canvas refresh
/// that shows it (`committed_shown`).
pub(crate) fn finish_commits(app: &mut PhotocraftApp, wait: bool) {
    if app.large_brush.landing || app.large_brush.commits.is_empty() {
        return;
    }
    app.large_brush.landing = true;
    while let Some(mut c) = app.large_brush.commits.pop_front() {
        if c.rx.is_none() && !start_commit(app, &mut c) {
            land(app, c, None);
            continue;
        }
        let got: Option<Option<photocraft_engine::brush_cmds::LiveStroke>> = match c.rx.as_ref() {
            Some(rx) if wait => Some(rx.recv().ok().and_then(Result::ok)),
            Some(rx) => match rx.try_recv() {
                Ok(r) => Some(r.ok()),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(None),
            },
            None => Some(None),
        };
        let Some(live) = got else {
            app.large_brush.commits.push_front(c);
            break;
        };
        land(app, c, live);
    }
    // The next one renders while the user carries on.
    if let Some(mut c) = app.large_brush.commits.pop_front() {
        if c.rx.is_some() || start_commit(app, &mut c) {
            app.large_brush.commits.push_front(c);
        } else {
            land(app, c, None);
        }
    }
    app.large_brush.landing = false;
}

/// Land the oldest queued stroke now (every overlay slot is taken), and stop showing strokes
/// that already landed: a new stroke needs a slot.
fn land_oldest(app: &mut PhotocraftApp) {
    if !app.large_brush.landing {
        app.large_brush.landing = true;
        if let Some(mut c) = app.large_brush.commits.pop_front() {
            let live = if c.rx.is_some() || start_commit(app, &mut c) { c.rx.as_ref().and_then(|rx| rx.recv().ok()).and_then(Result::ok) } else { None };
            land(app, c, live);
        }
        app.large_brush.landing = false;
    }
    let landed: Vec<usize> = app.large_brush.landed.drain(..).map(|(slot, _, _)| slot).collect();
    if let Some(gpu) = &app.gpu {
        for slot in landed {
            gpu.stroke_end(slot);
        }
    }
}

/// Put released stroke `c` into the document: from its finished live stroke when there is one
/// (the commit takes those pixels), rendered here otherwise.
fn land(app: &mut PhotocraftApp, c: QueuedCommit, live: Option<photocraft_engine::brush_cmds::LiveStroke>) {
    let offered = live.is_some_and(|live| app.session.offer_live_stroke(live).is_ok());
    if !offered {
        app.session.clear_live_stroke();
    }
    let started = crate::gpu_canvas::now_ms();
    let tools = c.tools.clone();
    let result = with_tools(app, &tools, |app| app.run(c.cmd, c.p));
    app.perf.stage.stroke_ms += crate::gpu_canvas::now_ms() - started;
    app.session.clear_live_stroke();
    match result {
        // The overlay stays until the canvas refresh shows the stroke (`committed_shown`).
        Ok(_) => app.large_brush.landed.push((c.slot, c.doc, 0)),
        Err(e) => {
            if let Some(gpu) = &app.gpu {
                gpu.stroke_end(c.slot);
            }
            app.ui.status = e;
            app.ui.status_error = true;
        }
    }
}

/// The canvas of `doc` has just drawn the pixels landed Large Brush Mode strokes wrote: their
/// overlays go now, in the same frame, so a stroke neither blinks out nor shows twice.
pub(crate) fn committed_shown(app: &mut PhotocraftApp, doc: photocraft_doc::DocId) {
    if app.large_brush.landed.iter().all(|(_, d, _)| *d != doc) {
        return;
    }
    let (done, keep): (Vec<_>, Vec<_>) = app.large_brush.landed.drain(..).partition(|(_, d, _)| *d == doc);
    app.large_brush.landed = keep;
    if let Some(gpu) = &app.gpu {
        for (slot, _, _) in done {
            gpu.stroke_end(slot);
        }
    }
}

/// Whether landed strokes of `doc` wait for the canvas refresh that shows them.
pub(crate) fn committing(app: &PhotocraftApp, doc: photocraft_doc::DocId) -> bool {
    app.large_brush.landed.iter().any(|(_, d, _)| *d == doc)
}

/// Drop the Large Brush Mode stroke being drawn and its overlay (cancelled or abandoned).
pub(crate) fn end_stroke(app: &mut PhotocraftApp) {
    if let (Some(g), Some(gpu)) = (app.large_brush.stroke.take(), &app.gpu) {
        gpu.stroke_end(g.slot);
    }
}

/// Once a frame: queued strokes land as their writes finish; a stroke's overlay never outlives
/// its document; a landed stroke's overlay waits for the canvas refresh that shows it
/// (`committed_shown`), a few frames at most.
pub(crate) fn sweep(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if !app.large_brush.commits.is_empty() {
        finish_commits(app, false);
        if !app.large_brush.commits.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }
    let active = app.session.active().map(|st| st.doc.id);
    let mut expired = Vec::new();
    for (slot, doc, frames) in app.large_brush.landed.iter_mut() {
        *frames += 1;
        if *frames > 3 || Some(*doc) != active {
            expired.push(*slot);
        }
    }
    if !expired.is_empty() {
        app.large_brush.landed.retain(|(slot, _, _)| !expired.contains(slot));
        if let Some(gpu) = &app.gpu {
            for slot in expired {
                gpu.stroke_end(slot);
            }
        }
    }
    if app.large_brush.stroke.as_ref().is_some_and(|g| active != Some(g.doc) || app.ui.tool != Tool::Brush) {
        end_stroke(app);
    }
    // Nothing drawn, queued or landing, yet something shows (a lost device's leftovers).
    if app.large_brush.stroke.is_none()
        && app.large_brush.commits.is_empty()
        && app.large_brush.landed.is_empty()
        && let Some(gpu) = &app.gpu
        && gpu.stroke_showing()
    {
        gpu.stroke_end_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brush_and_layer_selection_commands_run_over_strokes_still_writing() {
        assert!(tool_state_only("tools.setBrush"));
        assert!(tool_state_only("layer.select"));
        assert!(!tool_state_only("paint.stroke"));
        assert!(!tool_state_only("edit.undo"));
    }

    #[test]
    fn dab_rect_spans_every_dab_with_a_pixel_to_spare() {
        let dab = |x: f32, y: f32| GpuDab { center: [x, y], reach: 10.0, ..Default::default() };
        let r = dab_rect(&[dab(20.0, 20.0), dab(100.0, 50.0)]);
        assert_eq!((r.x0, r.y0, r.x1, r.y1), (8, 8, 112, 62));
        assert!(dab_rect(&[]).is_empty());
    }
}

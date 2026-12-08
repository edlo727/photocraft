//! PhotoCraft VFX: the Nuke ColorLookup Curves editor (VFX 0.7.0's egui Curves editor, ported onto 0.24's adjustment
//! editors). The framework's Curves panel spans 0..255; this editor edits a Curves adjustment's params directly so a
//! curve can use Nuke's lookup settings: a range above 1 (points and graph span 0..range), held ends and the master
//! curve first, with Nuke-style zoom (wheel) and pan (Alt- or middle-drag), typed Input/Output values in linear units,
//! and the pencil (freehand; Shift continues in a straight line from the last stroke). The params keys are the engine's
//! (`points`, `red`, `green`, `blue`, `pencil`, `range`, `holdEnds`, `masterFirst`); the Nuke script export writes them
//! as a ColorLookup node.

use egui::{Color32, Key, Modifiers, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use photocraft_engine::adjust_params;
use serde_json::{Value, json};

use crate::state::{PointCurveDrag, PointCurveState};
use crate::theme::Tokens;

/// The params keys this editor owns; the host writes exactly these over the adjustment's other params.
pub const KEYS: [&str; 8] = ["points", "red", "green", "blue", "pencil", "range", "holdEnds", "masterFirst"];

/// What one pass reports: the params moved (`changed`) and whether the edit ends now (`commit`: a typed value, a
/// button, a released drag), and whether the user asked for the framework (Photoshop) Curves editor back.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edit {
    pub changed: bool,
    pub commit: bool,
    pub to_photoshop: bool,
}

impl Edit {
    fn discrete(changed: bool) -> Self {
        Edit { changed, commit: changed, to_photoshop: false }
    }

    fn add(&mut self, o: Edit) {
        self.changed |= o.changed;
        self.commit |= o.commit;
        self.to_photoshop |= o.to_photoshop;
    }
}

// ---------------------------------------------------------------------------------------------
// Point editing (VFX 0.7.0 widgets/point_curve.rs)

const HIT_RADIUS: f32 = 9.0;
/// Interior points disappear outside this margin and return on re-entry during the same drag.
const DRAG_OFF: f32 = 12.0;
/// Most points a curve can hold (Photoshop's limit).
pub const MAX_POINTS: usize = 16;
/// Points closer than this (graph units) are the same point.
pub const MIN_GAP: f32 = 2.0;

/// Index of the point nearest `pos` (screen) within `radius` pixels.
fn hit(pts: &[[f32; 2]], to_scr: impl Fn([f32; 2]) -> Pos2, pos: Pos2, radius: f32) -> Option<usize> {
    pts.iter().enumerate().map(|(i, q)| (i, to_scr(*q).distance(pos))).filter(|(_, d)| *d <= radius).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
}

/// Adds a point at `v` (kept sorted). A point already at that input is selected instead; a full curve takes no more.
fn insert(pts: &mut Vec<[f32; 2]>, v: [f32; 2]) -> Option<usize> {
    if !v.iter().all(|x| x.is_finite()) {
        return None;
    }
    let v = [v[0].clamp(0.0, 255.0), v[1].clamp(0.0, 255.0)];
    if let Some(i) = pts.iter().position(|q| (q[0] - v[0]).abs() < MIN_GAP) {
        return Some(i);
    }
    if pts.len() >= MAX_POINTS {
        return None;
    }
    let i = pts.iter().position(|q| q[0] > v[0]).unwrap_or(pts.len());
    pts.insert(i, v);
    Some(i)
}

/// Endpoints stay, and a curve keeps at least two points.
fn can_delete(pts: &[[f32; 2]], i: usize) -> bool {
    pts.len() > 2 && i > 0 && i < pts.len().saturating_sub(1)
}

fn delete(pts: &mut Vec<[f32; 2]>, i: usize) -> bool {
    if !can_delete(pts, i) {
        return false;
    }
    pts.remove(i);
    true
}

/// Moves point `i` to `v` (graph units), kept between its neighbours' inputs. Unrounded: a zoomed lookup graph needs
/// fractions of a graph unit.
fn move_to(pts: &mut [[f32; 2]], i: usize, v: [f32; 2]) -> bool {
    let Some(old) = pts.get(i).copied() else { return false };
    if !v.iter().chain(old.iter()).all(|x| x.is_finite()) {
        return false;
    }
    let gap = 0.01;
    let lo = i.checked_sub(1).and_then(|j| pts.get(j)).map_or(f32::MIN, |p| p[0] + gap);
    let hi = i.checked_add(1).and_then(|j| pts.get(j)).map_or(f32::MAX, |p| p[0] - gap);
    let new = [v[0].clamp(lo, hi.max(lo)), v[1]];
    let changed = new != old;
    if let Some(point) = pts.get_mut(i) {
        *point = new;
    }
    changed
}

/// Point gestures on the graph: press captures a point (or adds one), drag moves it, off the graph removes it (back
/// on, it returns), right-click or ⌘/Ctrl-click deletes, Delete/Backspace and the arrows act on the selected point.
fn interact(ui: &mut Ui, resp: &Response, graph: Rect, pts: &mut Vec<[f32; 2]>, state: &mut PointCurveState) -> Edit {
    let mut e = Edit::default();
    if !graph.is_finite() || graph.width() <= 0.0 || graph.height() <= 0.0 {
        *state = PointCurveState::default();
        return e;
    }
    state.selected = state.selected.filter(|i| *i < pts.len());
    if state.drag.is_some_and(|drag| drag.index.is_some_and(|i| i >= pts.len())) {
        state.drag = None;
    }
    let to_scr = |q: [f32; 2]| pos2(graph.left() + q[0] / 255.0 * graph.width(), graph.bottom() - q[1] / 255.0 * graph.height());
    let to_val = |s: Pos2| [(s.x - graph.left()) / graph.width() * 255.0, (graph.bottom() - s.y) / graph.height() * 255.0];
    if resp.secondary_clicked()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        if let Some(i) = hit(pts, to_scr, pos, HIT_RADIUS)
            && delete(pts, i)
        {
            e.changed = true;
            e.commit = true;
        }
        state.selected = None;
        state.drag = None;
    }
    let press = (resp.is_pointer_button_down_on() || resp.clicked_by(egui::PointerButton::Primary)) && ui.input(|i| i.pointer.primary_pressed());
    let press_pos =
        ui.input(|i| i.pointer.press_origin()).or_else(|| if resp.clicked_by(egui::PointerButton::Primary) { resp.interact_pointer_pos() } else { None });
    if press && let Some(pos) = press_pos {
        resp.request_focus();
        let delete_pressed = ui.input(|i| i.modifiers.command);
        match hit(pts, to_scr, pos, HIT_RADIUS) {
            Some(i) if delete_pressed => {
                if delete(pts, i) {
                    e.changed = true;
                    e.commit = true;
                }
                state.selected = None;
                state.drag = None;
            }
            Some(i) => {
                state.selected = Some(i);
                let g = to_val(pos);
                state.drag = pts.get(i).map(|point| PointCurveDrag { index: Some(i), offset: [point[0] - g[0], point[1] - g[1]], removed: false });
            }
            None if graph.contains(pos) && !delete_pressed => {
                let before = pts.len();
                state.selected = insert(pts, to_val(pos));
                e.changed = pts.len() != before;
                state.drag = state.selected.map(|i| PointCurveDrag { index: Some(i), offset: [0.0, 0.0], removed: false });
            }
            None => state.drag = None,
        }
    }
    if (resp.is_pointer_button_down_on() || ui.input(|i| i.pointer.primary_released()))
        && !press
        && let (Some(PointCurveDrag { index, offset: off, removed }), Some(pos)) = (state.drag, ui.input(|i| i.pointer.interact_pos()))
    {
        let outside = !graph.expand(DRAG_OFF).contains(pos);
        let g = to_val(pos);
        let target = [g[0] + off[0], (g[1] + off[1]).clamp(0.0, 255.0)];
        match index {
            Some(i) if outside && can_delete(pts, i) => {
                delete(pts, i);
                state.drag = Some(PointCurveDrag { index: None, offset: off, removed: true });
                state.selected = None;
                e.changed = true;
            }
            Some(i) => e.changed |= move_to(pts, i, [target[0].clamp(0.0, 255.0), target[1]]),
            None if removed && !outside => {
                state.selected = insert(pts, target);
                state.drag = Some(PointCurveDrag { index: state.selected, offset: off, removed: true });
                e.changed |= state.selected.is_some();
            }
            None => {}
        }
    }
    if state.drag.is_some() && !resp.is_pointer_button_down_on() {
        state.drag = None;
        e.commit = true;
    }
    ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() }));
    if resp.has_focus()
        && let Some(i) = state.selected.filter(|i| *i < pts.len())
    {
        let del = ui.input_mut(|inp| inp.consume_key(Modifiers::NONE, Key::Delete) || inp.consume_key(Modifiers::NONE, Key::Backspace));
        if del && delete(pts, i) {
            state.selected = None;
            e.changed = true;
            e.commit = true;
        } else {
            let step = if ui.input(|inp| inp.modifiers.shift) { 10.0 } else { 1.0 };
            let mut d = [0.0f32; 2];
            for (k, dx, dy) in [(Key::ArrowLeft, -1.0, 0.0), (Key::ArrowRight, 1.0, 0.0), (Key::ArrowUp, 0.0, 1.0), (Key::ArrowDown, 0.0, -1.0)] {
                if ui.input_mut(|inp| inp.consume_key(Modifiers::NONE, k) || inp.consume_key(Modifiers::SHIFT, k)) {
                    d = [d[0] + dx * step, d[1] + dy * step];
                }
            }
            if let Some(point) = pts.get(i).copied()
                && d != [0.0, 0.0]
                && move_to(pts, i, [point[0] + d[0], point[1] + d[1]])
            {
                e.changed = true;
                e.commit = true;
            }
        }
    }
    e
}

/// Curves' pencil: draws a straight stroke from `from` to `to` ([input, output] levels, 0..255) into a drawn map (one
/// output level per input level), so a fast drag leaves no gaps.
pub fn pencil_line(map: &mut [f32], from: [f32; 2], to: [f32; 2]) -> bool {
    if !from.iter().chain(to.iter()).all(|x| x.is_finite()) || map.is_empty() {
        return false;
    }
    let last = (map.len() - 1) as f32;
    let level = |x: f32| x.clamp(0.0, 255.0) / 255.0 * last;
    let (a, b) = if from[0] <= to[0] { (from, to) } else { (to, from) };
    let (i0, i1) = (level(a[0]).round() as usize, level(b[0]).round() as usize);
    let mut changed = false;
    for i in i0..=i1 {
        let t = if i1 > i0 { (i - i0) as f32 / (i1 - i0) as f32 } else { 1.0 };
        let o = (a[1] + (b[1] - a[1]) * t).clamp(0.0, 255.0);
        if let Some(slot) = map.get_mut(i)
            && *slot != o
        {
            *slot = o;
            changed = true;
        }
    }
    changed
}

// ---------------------------------------------------------------------------------------------
// Params

/// A channel's curve as levels (255 = 1.0); the identity of `range` when absent or not points.
pub fn read_curve(v: &Value, key: &str, range: f32) -> Vec<[f32; 2]> {
    let pts: Vec<[f32; 2]> = v
        .get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|q| {
                    let q = q.as_array()?;
                    Some([q.first()?.as_f64()? as f32, q.get(1)?.as_f64()? as f32])
                })
                .collect()
        })
        .unwrap_or_default();
    if pts.len() < 2 { vec![[0.0, 0.0], [255.0 * range, 255.0 * range]] } else { pts }
}

/// A pencil-drawn channel: its 256 output levels (identity when absent or not a map).
fn read_map(v: &Value, key: &str) -> Vec<f32> {
    let map: Option<Vec<f32>> = v
        .get(key)
        .and_then(Value::as_array)
        .filter(|a| a.len() == photocraft_doc::adjust::CURVE_MAP_LEN)
        .and_then(|a| a.iter().map(|o| o.as_f64().map(|o| o as f32)).collect());
    map.unwrap_or_else(|| (0..photocraft_doc::adjust::CURVE_MAP_LEN).map(|k| k as f32).collect())
}

fn write_map(v: &mut Value, key: &str, map: &[f32]) {
    v[key] = json!(map.iter().map(|o| (o * 100.0).round() / 100.0).collect::<Vec<_>>());
}

/// Switches between point editing and the pencil: the engine draws the point curves into maps, or fits points to the
/// drawn maps (Photoshop's two curve buttons).
fn set_pencil(v: &mut Value, pencil: bool) -> bool {
    let mut p = v.clone();
    p["pencil"] = json!(pencil);
    let Ok(a) = adjust_params::from_params("curves", &p, None, photocraft_doc::ColorMode::Rgb) else { return false };
    let mut next = adjust_params::to_dialog_params(&a);
    next["pencil"] = json!(pencil);
    *v = only_keys(&next);
    true
}

/// `v` reduced to [`KEYS`].
pub fn only_keys(v: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in KEYS {
        if let Some(x) = v.get(key) {
            out.insert(key.into(), x.clone());
        }
    }
    Value::Object(out)
}

/// The Nuke ColorLookup settings as the params hold them: (range, hold ends, master first), Photoshop's
/// (1, false, false) when absent.
pub fn lookup_of(v: &Value) -> (f32, bool, bool) {
    let range = v.get("range").and_then(Value::as_f64).map_or(1.0, |r| r as f32);
    let range = if range.is_finite() { range.clamp(1.0, photocraft_doc::adjust::CurveLookup::MAX_RANGE) } else { 1.0 };
    let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    (range, flag("holdEnds"), flag("masterFirst"))
}

/// Whether the params use any Nuke lookup setting (which the framework Curves panel can't show).
pub fn uses_lookup(v: &Value) -> bool {
    lookup_of(v) != (1.0, false, false)
}

/// The edited points back into the params as levels: hundredths of a level for a lookup curve (the params'
/// precision), whole levels for Photoshop's.
fn write_points(v: &mut Value, key: &str, pts: &[[f32; 2]], view: CurveView, lookup: bool, range: f32) {
    let out: Vec<[f32; 2]> = if lookup {
        pts.iter().map(|q| view.levels_from_g(*q).map(|l| (l.clamp(0.0, 255.0 * range) * 100.0).round() / 100.0)).collect()
    } else {
        pts.iter().map(|q| [q[0].round().clamp(0.0, 255.0), q[1].round().clamp(0.0, 255.0)]).collect()
    };
    v[key] = json!(out);
}

// ---------------------------------------------------------------------------------------------
// View

/// The part of a lookup range the graph shows, in linear values (Nuke's curve editor zoom): input `x0..x0 + sx`,
/// output `y0..y0 + sy`. Display only; the curve is unchanged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CurveView {
    range: f32,
    x0: f32,
    y0: f32,
    sx: f32,
    sy: f32,
}

impl CurveView {
    fn full(range: f32) -> Self {
        CurveView { range, x0: 0.0, y0: 0.0, sx: range, sy: range }
    }

    /// Frames the points (levels: 255 = 1.0) and the origin, with a margin.
    fn fit(range: f32, pts: &[[f32; 2]]) -> Self {
        let mut lo = [0.0f32; 2];
        let mut hi = [f32::MIN; 2];
        for q in pts.iter().filter(|q| q.iter().all(|x| x.is_finite())) {
            for a in 0..2 {
                lo[a] = lo[a].min(q[a] / 255.0);
                hi[a] = hi[a].max(q[a] / 255.0);
            }
        }
        if hi[0] <= lo[0] || hi[1] <= lo[1] {
            return Self::full(range);
        }
        let frame = |a: usize| {
            let span = (hi[a] - lo[a]).max(0.05);
            let m = span * 0.05;
            (lo[a] - m, span + 2.0 * m)
        };
        let ((x0, sx), (y0, sy)) = (frame(0), frame(1));
        CurveView { range, x0, y0, sx, sy }
    }

    fn load(a: [f32; 5]) -> Self {
        CurveView { range: a[0], x0: a[1], y0: a[2], sx: a[3], sy: a[4] }
    }

    fn store(&self) -> [f32; 5] {
        [self.range, self.x0, self.y0, self.sx, self.sy]
    }

    /// Levels (255 = 1.0) → graph units (0..255 across the shown window).
    fn to_g(self, q: [f32; 2]) -> [f32; 2] {
        [(q[0] / 255.0 - self.x0) / self.sx * 255.0, (q[1] / 255.0 - self.y0) / self.sy * 255.0]
    }

    /// Graph units → levels.
    fn levels_from_g(self, g: [f32; 2]) -> [f32; 2] {
        [(self.x0 + g[0] / 255.0 * self.sx) * 255.0, (self.y0 + g[1] / 255.0 * self.sy) * 255.0]
    }

    /// Zooms by `factor` (< 1: in) about `at`, a point of the graph as fractions (0..1, y up).
    fn zoom(&mut self, factor: f32, at: [f32; 2]) {
        let (min, max) = ((self.range / 4000.0).max(0.001), self.range * 4.0);
        let (ax, ay) = (self.x0 + at[0] * self.sx, self.y0 + at[1] * self.sy);
        self.sx = (self.sx * factor).clamp(min, max);
        self.sy = (self.sy * factor).clamp(min, max);
        self.x0 = ax - at[0] * self.sx;
        self.y0 = ay - at[1] * self.sy;
    }

    /// Pans by a screen drag of `d` graph fractions (y down).
    fn pan(&mut self, d: [f32; 2]) {
        self.x0 -= d[0] * self.sx;
        self.y0 += d[1] * self.sy;
    }
}

/// A round grid step showing about four lines over `span` (1, 2 or 5 × a power of ten).
fn grid_step(span: f32) -> f32 {
    let raw = (span / 4.0).max(1e-6);
    let p = 10f32.powf(raw.log10().floor());
    [1.0, 2.0, 5.0, 10.0].into_iter().map(|m| m * p).find(|s| *s >= raw).unwrap_or(10.0 * p)
}

/// Nuke-style navigation: the wheel zooms about the pointer and Alt- or middle-drag pans. Returns whether this drag
/// is a pan, which must not move any point.
fn zoom_and_pan(ui: &mut Ui, resp: &Response, graph: Rect, view: &mut CurveView, view_id: egui::Id) -> bool {
    if resp.hovered()
        && let Some(pos) = resp.hover_pos()
    {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            let at = [(pos.x - graph.left()) / graph.width().max(1.0), (graph.bottom() - pos.y) / graph.height().max(1.0)];
            view.zoom((-scroll / 300.0).exp(), at);
            ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
        }
    }
    let alt = ui.input(|i| i.modifiers.alt);
    if resp.dragged_by(egui::PointerButton::Middle) || (alt && resp.dragged_by(egui::PointerButton::Primary)) {
        let d = resp.drag_delta();
        view.pan([d.x / graph.width().max(1.0), d.y / graph.height().max(1.0)]);
    }
    ui.data_mut(|d| d.insert_temp(view_id, view.store()));
    alt || resp.dragged_by(egui::PointerButton::Middle)
}

/// The pencil's freehand stroke: draws while the button is down and commits on release; Shift carries on from the
/// last stroke's end in a straight line. Returns (map changed, stroke ended).
fn pencil_stroke(ui: &mut Ui, resp: &Response, graph: Rect, mem: egui::Id, map: &mut [f32]) -> (bool, bool) {
    let stroke_id = mem.with("curves-pencil");
    let (mut active, mut last): (bool, Option<[f32; 2]>) = ui.data(|d| d.get_temp(stroke_id)).unwrap_or_default();
    let (mut drawn, mut commit) = (false, false);
    if resp.is_pointer_button_down_on()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let q = [
            ((pos.x - graph.left()) / graph.width().max(1.0) * 255.0).clamp(0.0, 255.0),
            ((graph.bottom() - pos.y) / graph.height().max(1.0) * 255.0).clamp(0.0, 255.0),
        ];
        let from = if active || ui.input(|i| i.modifiers.shift) { last.unwrap_or(q) } else { q };
        drawn = pencil_line(map, from, q);
        active = true;
        last = Some(q);
    } else if active {
        active = false;
        commit = true;
    }
    ui.data_mut(|d| d.insert_temp(stroke_id, (active, last)));
    (drawn, commit)
}

// ---------------------------------------------------------------------------------------------
// Drawing

const CURVE_HANDLE_SIZE: f32 = 7.0;
const CURVE_GRAPH_PADDING: f32 = 5.0;
const CURVE_SAMPLES: usize = 256;

fn channel_color(key: &str, t: &Tokens) -> Color32 {
    match key {
        "red" => Color32::from_rgb(230, 70, 70),
        "green" => Color32::from_rgb(70, 200, 90),
        "blue" => Color32::from_rgb(80, 130, 240),
        _ => t.text,
    }
}

/// The curve through `pts` (graph units) as screen points, sampled as the engine evaluates it.
fn curve_line(pts: &[[f32; 2]], graph: Rect, lookup: Option<bool>) -> Vec<Pos2> {
    let cp: Vec<photocraft_doc::adjust::CurvePoint> =
        pts.iter().map(|q| photocraft_doc::adjust::CurvePoint { input: q[0] / 255.0, output: q[1] / 255.0 }).collect();
    photocraft_compose::adjust::spline_samples(&cp, CURVE_SAMPLES, 1.0, lookup.is_none(), lookup == Some(false))
        .into_iter()
        .enumerate()
        .map(|(i, y)| pos2(graph.left() + i as f32 / (CURVE_SAMPLES - 1) as f32 * graph.width(), graph.bottom() - y * graph.height()))
        .collect()
}

/// The graph's grid. A lookup curve gets lines at round values for its zoom, labelled along the bottom and left,
/// marks at display white, and the unchanged line y = x; a Photoshop curve gets quarters and the diagonal.
fn draw_grid(p: &egui::Painter, graph: Rect, view: &CurveView, lookup: bool, t: &Tokens) {
    let sx = |x: f32| graph.left() + (x - view.x0) / view.sx * graph.width();
    let sy = |y: f32| graph.bottom() - (y - view.y0) / view.sy * graph.height();
    let g = Stroke::new(1.0, t.separator);
    if !lookup {
        for i in 1..4 {
            let f = i as f32 / 4.0;
            p.line_segment([pos2(graph.left() + f * graph.width(), graph.top()), pos2(graph.left() + f * graph.width(), graph.bottom())], g);
            p.line_segment([pos2(graph.left(), graph.top() + f * graph.height()), pos2(graph.right(), graph.top() + f * graph.height())], g);
        }
        p.line_segment([graph.left_bottom(), graph.right_top()], Stroke::new(1.0, t.separator.gamma_multiply(1.6)));
        return;
    }
    let label = |v: f32, step: f32| if step >= 1.0 { format!("{v:.0}") } else { format!("{:.*}", (-step.log10()).ceil() as usize, v) };
    let font = egui::FontId::proportional(9.0);
    let step = grid_step(view.sx);
    let mut k = (view.x0 / step).ceil();
    while k * step <= view.x0 + view.sx && k.is_finite() {
        let x = sx(k * step);
        p.line_segment([pos2(x, graph.top()), pos2(x, graph.bottom())], g);
        p.text(pos2(x + 2.0, graph.bottom() - 1.0), egui::Align2::LEFT_BOTTOM, label(k * step, step), font.clone(), t.text_faint);
        k += 1.0;
    }
    let step = grid_step(view.sy);
    let mut k = (view.y0 / step).ceil();
    while k * step <= view.y0 + view.sy && k.is_finite() {
        let y = sy(k * step);
        p.line_segment([pos2(graph.left(), y), pos2(graph.right(), y)], g);
        p.text(pos2(graph.left() + 2.0, y - 1.0), egui::Align2::LEFT_BOTTOM, label(k * step, step), font.clone(), t.text_faint);
        k += 1.0;
    }
    let w = Stroke::new(1.0, t.accent.gamma_multiply(0.6));
    p.line_segment([pos2(sx(1.0), graph.top()), pos2(sx(1.0), graph.bottom())], w);
    p.line_segment([pos2(graph.left(), sy(1.0)), pos2(graph.right(), sy(1.0))], w);
    let (a, b) = (view.x0.max(view.y0), (view.x0 + view.sx).min(view.y0 + view.sy));
    if b > a {
        p.line_segment([pos2(sx(a), sy(a)), pos2(sx(b), sy(b))], Stroke::new(1.0, t.separator.gamma_multiply(1.6)));
    }
}

fn draw_handles(p: &egui::Painter, pts: &[[f32; 2]], selected: Option<usize>, graph: Rect, t: &Tokens) {
    for (i, q) in pts.iter().enumerate() {
        let at = pos2(graph.left() + q[0] / 255.0 * graph.width(), graph.bottom() - q[1] / 255.0 * graph.height());
        let r = Rect::from_center_size(at, vec2(CURVE_HANDLE_SIZE, CURVE_HANDLE_SIZE));
        if Some(i) == selected {
            p.rect_filled(r, 0.0, t.text);
            p.rect_stroke(r, 0.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
        } else {
            p.rect_filled(r, 0.0, t.field);
            p.rect_stroke(r, 0.0, Stroke::new(1.0, t.text), StrokeKind::Inside);
        }
    }
}

fn draw_histogram(p: &egui::Painter, r: Rect, counts: &[u32; 256], color: Color32) {
    let top = counts.iter().copied().max().unwrap_or(0).max(1) as f32;
    let w = r.width() / 256.0;
    for (i, c) in counts.iter().enumerate() {
        if *c == 0 {
            continue;
        }
        let h = (*c as f32 / top).sqrt() * r.height();
        let x = r.left() + i as f32 * w;
        p.rect_filled(Rect::from_min_max(pos2(x, r.bottom() - h), pos2(x + w.max(1.0), r.bottom())), 0.0, color);
    }
}

// ---------------------------------------------------------------------------------------------
// Rows

/// Moves point `i` of a lookup curve to the typed linear `[input, output]`, exact whether inside the view or not.
fn move_typed(view: CurveView, pts: &mut [[f32; 2]], i: usize, typed: [f32; 2]) -> bool {
    let g = view.to_g([typed[0] * 255.0, typed[1] * 255.0]);
    let gap = 0.01;
    let lo = i.checked_sub(1).and_then(|j| pts.get(j)).map_or(f32::MIN, |q| q[0] + gap);
    let hi = i.checked_add(1).and_then(|j| pts.get(j)).map_or(f32::MAX, |q| q[0] - gap);
    let new = [g[0].clamp(lo, hi.max(lo)), g[1]];
    let moved = pts[i] != new;
    pts[i] = new;
    moved
}

/// The Input / Output fields of the selected point: linear values (0..range) for a lookup curve, levels for
/// Photoshop's. A typed value commits at once, a drag on release.
fn point_fields(ui: &mut Ui, pts: &mut [[f32; 2]], selected: Option<usize>, view: CurveView, lookup: bool, range: f32) -> Edit {
    let mut e = Edit::default();
    ui.horizontal(|ui| {
        let shown = |g: [f32; 2]| if lookup { view.levels_from_g(g).map(|l| l / 255.0) } else { g };
        let (mut vi, mut vo) = selected.map_or((0.0, 0.0), |i| {
            let s = shown(pts[i]);
            (s[0], s[1])
        });
        let field = |ui: &mut Ui, x: &mut f32, name: &str| {
            ui.add_enabled_ui(selected.is_some(), |ui| {
                let r = if lookup {
                    ui.add(egui::DragValue::new(x).range(0.0..=range).speed(0.001 * range).fixed_decimals(3))
                } else {
                    ui.add(egui::DragValue::new(x).range(0.0..=255.0).speed(1.0).fixed_decimals(0))
                };
                r.on_hover_text(name.to_string())
            })
            .inner
        };
        ui.label(tl!("Input:"));
        let ri = field(ui, &mut vi, tl!("Input:"));
        ui.label(tl!("Output:"));
        let ro = field(ui, &mut vo, tl!("Output:"));
        if let Some(i) = selected
            && (ri.changed() || ro.changed())
        {
            let moved = if lookup { move_typed(view, pts, i, [vi, vo]) } else { move_to(pts, i, [vi.round(), vo.round()]) };
            if moved {
                e.changed = true;
                e.commit |= !(ri.dragged() || ro.dragged());
            }
        }
        e.commit |= ri.drag_stopped() || ro.drag_stopped();
    });
    e
}

/// Range, ends and channel order (Nuke's ColorLookup) for point curves.
fn lookup_row(ui: &mut Ui, v: &mut Value) -> Edit {
    let (mut range, mut hold, mut master_first) = lookup_of(v);
    let mut e = Edit::default();
    ui.horizontal(|ui| {
        ui.label("Range:");
        let old = range;
        let opts: [(f32, &str); 7] = [(1.0, "0–1"), (2.0, "0–2"), (4.0, "0–4"), (8.0, "0–8"), (16.0, "0–16"), (32.0, "0–32"), (64.0, "0–64")];
        let shown = opts.iter().find(|(r, _)| *r == range).map_or_else(|| format!("0–{range}"), |(_, s)| s.to_string());
        egui::ComboBox::from_id_salt("pc-nuke-curves-range").selected_text(shown).width(70.0).show_ui(ui, |ui| {
            for (r, s) in opts {
                ui.selectable_value(&mut range, r, s);
            }
        });
        if range != old {
            // Straight curves follow the range (the engine does the same); edited curves keep their values, and the
            // graph frames them.
            for key in ["points", "red", "green", "blue"] {
                let pts = read_curve(v, key, old);
                let top = 255.0 * old;
                if pts.len() == 2 && pts[0] == [0.0, 0.0] && (pts[1][0] - top).abs() < 0.01 && (pts[1][1] - top).abs() < 0.01 {
                    v[key] = json!([[0.0, 0.0], [255.0 * range, 255.0 * range]]);
                }
            }
            v["range"] = json!(range);
            e.add(Edit::discrete(true));
        }
        if ui.checkbox(&mut hold, "Hold ends").on_hover_text("Past the first and last points, hold their values (off: continue along the end slopes)").changed() {
            v["holdEnds"] = json!(hold);
            e.add(Edit::discrete(true));
        }
        if ui
            .checkbox(&mut master_first, "Master first")
            .on_hover_text("Apply the RGB curve before the channel curves, as Nuke's ColorLookup (off: after, as Photoshop)")
            .changed()
        {
            v["masterFirst"] = json!(master_first);
            e.add(Edit::discrete(true));
        }
    });
    e
}

/// The channels: the params key and label.
const CHANNELS: [(&str, &str); 4] = [("points", "RGB"), ("red", "Red"), ("green", "Green"), ("blue", "Blue")];

/// Mode buttons above the graph: points, pencil, Smooth for the shown channel's drawing, and the way back to the
/// framework Curves editor while no Nuke setting is used.
fn mode_row(ui: &mut Ui, v: &mut Value, key: &str) -> Edit {
    let pencil = v.get("pencil").and_then(Value::as_bool).unwrap_or(false);
    let mut e = Edit::default();
    ui.horizontal(|ui| {
        if ui.selectable_label(!pencil, "Points").on_hover_text(tl!("Edit points to modify the curve")).clicked() && pencil {
            e.add(Edit::discrete(set_pencil(v, false)));
        }
        let can_draw = !uses_lookup(v);
        if ui
            .add_enabled(can_draw, egui::Button::selectable(pencil, "Pencil"))
            .on_hover_text(tl!("Draw to modify the curve"))
            .on_disabled_hover_text("Drawn curves span 0–1: set Range to 0–1 and turn off Hold ends and Master first first")
            .clicked()
            && !pencil
        {
            e.add(Edit::discrete(set_pencil(v, true)));
        }
        if ui.add_enabled(pencil, egui::Button::new("Smooth")).on_hover_text(tl!("Smooth the curve values")).clicked() {
            let mut map = read_map(v, key);
            adjust_params::smooth_curve_map(&mut map);
            write_map(v, key, &map);
            e.add(Edit::discrete(true));
        }
        ui.separator();
        if ui
            .add_enabled(!uses_lookup(v) && !pencil, egui::Button::new("Standard editor"))
            .on_hover_text("Back to the standard Curves editor (only while Range is 0–1 and Hold ends and Master first are off)")
            .clicked()
        {
            e.to_photoshop = true;
        }
    });
    e
}

/// Shows the editor over the Curves params `v` (only [`KEYS`]) for one pass. `histograms` are the framework setup's,
/// in RGB, Red, Green, Blue order.
pub fn show(ui: &mut Ui, v: &mut Value, histograms: &[[u32; 256]]) -> Edit {
    let t = Tokens::get(ui.ctx());
    let mem = ui.scope_id().with("pc-nuke-curves");
    let ch_id = mem.with("channel");
    let mut ch: usize = ui.data(|d| d.get_temp(ch_id)).unwrap_or(0).min(CHANNELS.len() - 1);
    ui.horizontal(|ui| {
        ui.label(tl!("Channel:"));
        egui::ComboBox::from_id_salt(ch_id).selected_text(CHANNELS[ch].1).width(110.0).show_ui(ui, |ui| {
            for (i, (_, label)) in CHANNELS.iter().enumerate() {
                ui.selectable_value(&mut ch, i, *label);
            }
        });
    });
    let state_id = mem.with("gesture");
    let mut st: (usize, PointCurveState) = ui.data(|d| d.get_temp(state_id)).unwrap_or_default();
    if st.0 != ch {
        st = (ch, PointCurveState::default());
    }
    ui.data_mut(|d| d.insert_temp(ch_id, ch));
    let key = CHANNELS[ch].0;
    let mut e = mode_row(ui, v, key);
    let pencil = v.get("pencil").and_then(Value::as_bool).unwrap_or(false);
    if !pencil {
        e.add(lookup_row(ui, v));
    }
    let settings = if pencil { (1.0, false, false) } else { lookup_of(v) };
    let (range, lookup) = (settings.0, settings != (1.0, false, false));
    let levels = read_curve(v, key, range);
    let view_id = mem.with("view");
    let mut view = if lookup {
        match ui.data(|d| d.get_temp::<[f32; 5]>(view_id)).map(CurveView::load) {
            Some(view) if view.range == range => view,
            _ => CurveView::fit(range, &levels),
        }
    } else {
        CurveView::full(1.0)
    };
    if lookup {
        ui.horizontal(|ui| {
            ui.label("View:");
            if ui.small_button("Fit").on_hover_text("Frame the curve's points").clicked() {
                view = CurveView::fit(range, &levels);
            }
            if ui.small_button("Full").on_hover_text("Show the whole range").clicked() {
                view = CurveView::full(range);
            }
            ui.label(RichText::new("wheel: zoom · Alt- or middle-drag: pan").color(t.text_faint).size(11.0));
        });
    }
    let mut map = read_map(v, key);
    let width = ui.available_width();
    let side = if width.is_finite() { width.clamp(160.0, 420.0) } else { 300.0 };
    ui.add_space(4.0);
    let (full, resp) = ui.allocate_exact_size(vec2(side, side + 14.0), Sense::click_and_drag());
    let base = Rect::from_min_size(full.min + vec2(14.0, 0.0), vec2(side - 14.0, side - 14.0));
    let graph = Rect::from_min_max(base.min + vec2(CURVE_GRAPH_PADDING, CURVE_GRAPH_PADDING), base.max - vec2(CURVE_GRAPH_PADDING, CURVE_GRAPH_PADDING));
    let panning = lookup && zoom_and_pan(ui, &resp, graph, &mut view, view_id);
    let mut pts: Vec<[f32; 2]> = levels.iter().map(|q| view.to_g(*q)).collect();
    let mut changed = false;
    let mut drawn = false;
    if pencil {
        let (stroked, commit) = pencil_stroke(ui, &resp, graph, mem, &mut map);
        drawn = stroked;
        e.commit |= commit;
    } else if !panning {
        let i = interact(ui, &resp, graph, &mut pts, &mut st.1);
        changed = i.changed;
        e.commit |= i.commit;
    }

    let p = ui.painter_at(full.expand(2.0));
    p.rect_filled(graph, 0.0, t.field);
    let sx = |x: f32| graph.left() + (x - view.x0) / view.sx * graph.width();
    let pg = if lookup { ui.painter_at(graph.expand(CURVE_HANDLE_SIZE)) } else { p.clone() };
    if let Some(h) = histograms.get(ch) {
        // The histogram covers 0..1.
        let r = Rect::from_min_max(pos2(sx(0.0), graph.top()), pos2(sx(1.0), graph.bottom())).intersect(graph);
        if r.width() > 0.0 {
            draw_histogram(&p, r, h, Color32::from_gray(if t.pro { 88 } else { 190 }).gamma_multiply(0.75));
        }
    }
    draw_grid(&pg, graph, &view, lookup, &t);
    let focus = resp.has_focus();
    p.rect_stroke(graph, 0.0, Stroke::new(if focus { 1.5 } else { 1.0 }, if focus { t.accent } else { t.field_border }), StrokeKind::Outside);
    let to_scr = |q: [f32; 2]| pos2(graph.left() + q[0] / 255.0 * graph.width(), graph.bottom() - q[1] / 255.0 * graph.height());
    let curve_mode = lookup.then_some(settings.1);
    let draw_map = |pg: &egui::Painter, map: &[f32], color: Color32, width: f32| {
        let last = map.len().saturating_sub(1).max(1) as f32;
        let line: Vec<Pos2> = map.iter().enumerate().map(|(k, o)| to_scr([k as f32 / last * 255.0, *o])).collect();
        pg.add(egui::Shape::line(line, Stroke::new(width, color)));
    };
    if ch == 0 {
        // Photoshop overlays the edited channel curves on the composite.
        for (k, _) in CHANNELS.iter().skip(1) {
            if pencil {
                let m = read_map(v, k);
                if m.iter().enumerate().any(|(i, o)| (o - i as f32).abs() > 0.5) {
                    draw_map(&pg, &m, channel_color(k, &t).gamma_multiply(0.8), 1.0);
                }
                continue;
            }
            let lv = read_curve(v, k, range);
            if lv.len() > 2 || lv.first().is_some_and(|q| q[1] != 0.0) || lv.last().is_some_and(|q| q[1] != 255.0 * range) {
                let cp: Vec<[f32; 2]> = lv.iter().map(|q| view.to_g(*q)).collect();
                pg.add(egui::Shape::line(curve_line(&cp, graph, curve_mode), Stroke::new(1.0, channel_color(k, &t).gamma_multiply(0.8))));
            }
        }
    }
    let color = channel_color(key, &t);
    if pencil {
        draw_map(&pg, &map, color, 1.5);
    } else {
        pg.add(egui::Shape::line(curve_line(&pts, graph, curve_mode), Stroke::new(1.5, color)));
        draw_handles(&pg, &pts, st.1.selected, graph, &t);
    }
    ui.add_space(6.0);
    let selected = st.1.selected.filter(|i| *i < pts.len() && !pencil);
    let moved = point_fields(ui, &mut pts, selected, view, lookup, range);
    changed |= moved.changed;
    e.commit |= moved.commit;
    let hint = if pencil {
        "Drag to draw the curve · Shift-click draws a straight line"
    } else {
        "Click to add a point · drag off, right-click, Ctrl/⌘-click or Delete to remove"
    };
    ui.label(RichText::new(hint).color(t.text_faint).size(11.0));
    ui.data_mut(|d| d.insert_temp(state_id, st));
    if drawn {
        write_map(v, key, &map);
        e.changed = true;
    }
    if changed && !pencil {
        write_points(v, key, &pts, view, lookup, range);
        e.changed = true;
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_insert_delete_and_move_between_neighbours() {
        let mut p = vec![[0.0, 0.0], [255.0, 255.0]];
        assert_eq!(insert(&mut p, [128.0, 150.0]), Some(1));
        assert_eq!(insert(&mut p, [129.0, 10.0]), Some(1), "an input already taken selects that point");
        assert!(!delete(&mut p, 0) && !delete(&mut p, 2));
        assert!(move_to(&mut p, 1, [300.0, 40.0]));
        assert!(p[1][0] < 255.0, "kept left of the white point: {:?}", p[1]);
        assert!(delete(&mut p, 1));
        assert_eq!(p.len(), 2);
        assert_eq!(insert(&mut p, [f32::NAN, 1.0]), None);
    }

    #[test]
    fn pencil_strokes_fill_every_level_they_cross() {
        let mut map: Vec<f32> = (0..256).map(|k| k as f32).collect();
        assert!(pencil_line(&mut map, [200.0, 10.0], [100.0, 210.0]));
        assert_eq!((map[100], map[150], map[200]), (210.0, 110.0, 10.0));
        assert_eq!((map[99], map[201]), (99.0, 201.0));
    }

    #[test]
    fn a_lookup_view_maps_levels_both_ways_and_zooms_about_a_point() {
        let mut view = CurveView::full(4.0);
        let q = [510.0, 765.0];
        let g = view.to_g(q);
        let back = view.levels_from_g(g);
        assert!((back[0] - q[0]).abs() < 1e-3 && (back[1] - q[1]).abs() < 1e-3);
        let before = view.levels_from_g([127.5, 127.5]);
        view.zoom(0.5, [0.5, 0.5]);
        let after = view.levels_from_g([127.5, 127.5]);
        assert!((before[0] - after[0]).abs() < 1e-2, "the zoom keeps the point under the pointer");
        let fit = CurveView::fit(4.0, &[[0.0, 0.0], [1020.0, 510.0]]);
        assert!(fit.sx > 4.0 && fit.sy > 2.0 && fit.sy < 4.0);
        assert_eq!(grid_step(4.0), 1.0);
        assert!((grid_step(0.3) - 0.1).abs() < 1e-6);
    }

    #[test]
    fn range_and_lookup_settings_read_and_write_the_engines_keys() {
        let mut v = json!({"points": [[0, 0], [255, 255]]});
        assert!(!uses_lookup(&v));
        v["range"] = json!(4.0);
        v["holdEnds"] = json!(true);
        assert_eq!(lookup_of(&v), (4.0, true, false));
        assert!(uses_lookup(&v));
        let typed = [[0.0, 0.0], [127.5, 255.0], [255.0, 255.0]];
        write_points(&mut v, "red", &typed, CurveView::full(4.0), true, 4.0);
        assert_eq!(read_curve(&v, "red", 4.0), vec![[0.0, 0.0], [510.0, 1020.0], [1020.0, 1020.0]]);
        assert_eq!(read_curve(&v, "green", 4.0), vec![[0.0, 0.0], [1020.0, 1020.0]], "an absent curve is the identity of the range");
        let only = only_keys(&json!({"points": [], "smooth": 3, "range": 2}));
        assert!(only.get("smooth").is_none() && only.get("range").is_some());
    }

    #[test]
    fn the_engine_reads_a_lookup_curve_the_editor_writes() {
        let v = json!({"points": [[0, 0], [510, 510]], "range": 2.0, "holdEnds": true, "masterFirst": true});
        let a = adjust_params::from_params("curves", &v, None, photocraft_doc::ColorMode::Rgb).unwrap();
        let back = adjust_params::to_dialog_params(&a);
        assert_eq!(lookup_of(&back), (2.0, true, true));
        assert_eq!(read_curve(&back, "points", 2.0).len(), 2, "the lookup curve's points survive the engine");
    }
}

//! The remaining tools in View › Equirectangular Live Projection.
//!
//! - Point tools (Eyedropper, Color Sampler, Count, Note, Magic Eraser): a click in the view is
//!   the flat tool's click at the equirect pixel under it. The Magic Eraser floods the whole
//!   latlong, so the fill isn't cut off at the view's edge.
//! - Zoom: a click narrows the field of view about the click; Alt-click widens it.
//! - Ruler: a drag measures the great-circle angle between its ends.
//! - Crop, Perspective Crop, Slice, Artboard and Frame have no meaning in a spherical view.
//!   They show a clear message instead.

use egui::{Color32, Pos2, Rect, Stroke, vec2};
use serde_json::json;
use photocraft_engine::equirect::ViewProjection;

use crate::live_projection::ProjectionView;
use crate::{PhotocraftApp, Tool};

pub fn supported(t: Tool) -> bool {
    matches!(t, Tool::Eyedropper | Tool::ColorSampler | Tool::Count | Tool::Note | Tool::MagicEraser | Tool::Zoom | Tool::Ruler)
}

/// What the status bar says when a tool can't work in the projection.
pub fn unavailable_message(tool: Tool) -> String {
    let name = crate::live_projection::tool_name(tool);
    match tool {
        Tool::Crop | Tool::PerspectiveCrop => {
            format!("{name}: cropping a latlong breaks the 360° panorama. Turn off Equirectangular Live Projection (View menu) to crop the flat image.")
        }
        Tool::Slice | Tool::SliceSelect => {
            format!("{name}: slices are web-export rectangles on the flat image. Turn off Equirectangular Live Projection (View menu) to use them.")
        }
        Tool::Artboard | Tool::Frame => format!("{name}: artboards and frames are flat layout tools and aren't available in Equirectangular Live Projection."),
        _ => format!("{name} is not available in Equirectangular Live Projection: turn it off in the View menu to use it."),
    }
}

fn doc_size(app: &PhotocraftApp, idx: usize) -> (f64, f64) {
    let d = &app.session.documents()[idx].doc;
    (f64::from(d.size.width), f64::from(d.size.height))
}

/// The equirect pixel under screen point `p`.
pub(crate) fn equirect_at(app: &PhotocraftApp, rect: Rect, ppp: f32, vp: &ViewProjection, idx: usize, p: Pos2) -> [f64; 2] {
    let (w, h) = doc_size(app, idx);
    vp.view_to_equirect(f64::from((p.x - rect.min.x) * ppp), f64::from((p.y - rect.min.y) * ppp), w, h)
}

/// Great-circle angle in degrees between two view points.
pub(crate) fn angle_deg(vp: &ViewProjection, a: [f64; 2], b: [f64; 2]) -> f64 {
    let (u, v) = (vp.view_to_dir(a[0], a[1]), vp.view_to_dir(b[0], b[1]));
    let d = (u[0] * v[0] + u[1] * v[1] + u[2] * v[2]).clamp(-1.0, 1.0);
    d.acos().to_degrees()
}

#[allow(clippy::too_many_arguments)]
pub fn tool(
    app: &mut PhotocraftApp,
    ctx: &egui::Context,
    response: &egui::Response,
    painter: &egui::Painter,
    rect: Rect,
    ppp: f32,
    cam: &mut ProjectionView,
    vp: &ViewProjection,
    idx: usize,
    tool: Tool,
) {
    let mods = ctx.input(|i| i.modifiers);
    if response.hovered() {
        ctx.set_cursor_icon(match tool {
            Tool::Zoom if mods.alt => egui::CursorIcon::ZoomOut,
            Tool::Zoom => egui::CursorIcon::ZoomIn,
            _ => egui::CursorIcon::Crosshair,
        });
    }
    match tool {
        Tool::Zoom => {
            if response.clicked()
                && let Some(p) = response.interact_pointer_pos()
            {
                // Turn the clicked point to the centre, then narrow (or widen) the field of view.
                let d = vp.view_to_dir(f64::from((p.x - rect.min.x) * ppp), f64::from((p.y - rect.min.y) * ppp));
                let yaw = d[0].atan2(-d[2]).to_degrees();
                let pitch = d[1].clamp(-1.0, 1.0).asin().to_degrees();
                if yaw.is_finite() && pitch.is_finite() {
                    let c = vp.view_to_dir(vp.w / 2.0, vp.h / 2.0);
                    let (cy, cp) = (c[0].atan2(-c[2]).to_degrees(), c[1].clamp(-1.0, 1.0).asin().to_degrees());
                    cam.yaw += (yaw - cy) as f32;
                    cam.pitch += (pitch - cp) as f32;
                }
                cam.scale_fov(if mods.alt { 1.25 } else { 0.8 });
                cam.clamp();
                app.ui.status = format!("Field of view {:.0}°", cam.fov);
                app.ui.status_error = false;
            }
        }
        Tool::Ruler => {
            let id = egui::Id::unique(("pc-live-projection-ruler", idx));
            if response.drag_started()
                && let Some(p) = ctx.input(|i| i.pointer.press_origin())
            {
                ctx.data_mut(|d| d.insert_temp(id, p));
            }
            let Some(a) = ctx.data(|d| d.get_temp::<Pos2>(id)) else { return };
            let Some(b) = response.interact_pointer_pos().or(response.hover_pos()) else { return };
            let to_view = |p: Pos2| [f64::from((p.x - rect.min.x) * ppp), f64::from((p.y - rect.min.y) * ppp)];
            let ang = angle_deg(vp, to_view(a), to_view(b));
            let (w, _) = doc_size(app, idx);
            app.ui.status = format!("Ruler: {ang:.2}° on the sphere ≈ {:.0} equirect px at the equator", ang / 360.0 * w);
            app.ui.status_error = false;
            painter.line_segment([a, b], Stroke::new(1.0, Color32::from_rgb(60, 160, 255)));
            if response.drag_stopped() {
                ctx.data_mut(|d| d.remove::<Pos2>(id));
            }
        }
        _ => {
            // Point tools: the flat tool's click at the equirect pixel.
            if response.clicked()
                && let Some(p) = response.interact_pointer_pos()
            {
                let [x, y] = equirect_at(app, rect, ppp, vp, idx, p);
                point_click(app, tool, x, y, mods);
            }
            if let Some(h) = response.hover_pos().filter(|_| response.hovered() && matches!(tool, Tool::Eyedropper | Tool::ColorSampler)) {
                painter.circle_stroke(h, 4.0, Stroke::new(1.0, Color32::WHITE));
                painter.circle_stroke(h + vec2(0.0, 0.0), 5.0, Stroke::new(1.0, Color32::BLACK));
            }
        }
    }
}

/// The view's outline (its four edges through the projection) on the Navigator's latlong
/// `rect`, as polylines split where they cross the seam.
#[cfg(test)]
pub(crate) fn frustum(app: &PhotocraftApp, idx: usize, rect: Rect) -> Vec<Vec<Pos2>> {
    let Some(cam) = app.ui.views.get(idx).and_then(|v| v.projection) else { return Vec::new() };
    frustum_of(app, idx, rect, &cam)
}

/// `frustum` for camera `cam` (a change not yet applied to the view) instead of the view's own.
pub(crate) fn frustum_of(app: &PhotocraftApp, idx: usize, rect: Rect, cam: &ProjectionView) -> Vec<Vec<Pos2>> {
    let c = app.last_canvas_rect;
    let ppp = app.canvas_ppp();
    let (w, h) = doc_size(app, idx);
    let vp = cam.projection(f64::from(c.width() * ppp), f64::from(c.height() * ppp), [w, h]);
    let n = 64;
    let mut border = Vec::with_capacity(4 * n + 1);
    for i in 0..n {
        let t = i as f64 / n as f64;
        border.push([vp.w * t, 0.0]);
    }
    for i in 0..n {
        let t = i as f64 / n as f64;
        border.push([vp.w, vp.h * t]);
    }
    for i in 0..n {
        let t = i as f64 / n as f64;
        border.push([vp.w * (1.0 - t), vp.h]);
    }
    for i in 0..=n {
        let t = i as f64 / n as f64;
        border.push([0.0, vp.h * (1.0 - t)]);
    }
    let (sx, sy) = (rect.width() / w as f32, rect.height() / h as f32);
    let mut lines: Vec<Vec<Pos2>> = vec![Vec::new()];
    let mut last: Option<f64> = None;
    for [x, y] in border {
        let [u, v] = vp.view_to_equirect(x, y, w, h);
        if last.is_some_and(|l| (u - l).abs() > w / 2.0) {
            lines.push(Vec::new());
        }
        last = Some(u);
        if let Some(l) = lines.last_mut() {
            l.push(rect.min + vec2(u as f32 * sx, v as f32 * sy));
        }
    }
    lines.retain(|l| l.len() > 1);
    lines
}

/// The Spherical panel's latlong map of the document in live projection: a click or drag turns
/// `cam` to look at the point (the rotated latlong: that longitude, and that row at the middle),
/// the wheel changes its zoom or field of view, and `cam`'s frustum is drawn. The panel applies
/// `cam` to the view, live or on release. Returns false when the view is flat.
pub(crate) fn navigator(
    app: &PhotocraftApp,
    ui: &egui::Ui,
    ctx: &egui::Context,
    resp: &egui::Response,
    idx: usize,
    rect: Rect,
    cam: &mut ProjectionView,
) -> bool {
    if !crate::live_projection::active(app, idx) {
        return false;
    }
    let (w, h) = doc_size(app, idx);
    if (resp.clicked() || resp.dragged())
        && let Some(pp) = resp.interact_pointer_pos()
    {
        let (fx, fy) = ((pp.x - rect.min.x) / rect.width().max(1.0), (pp.y - rect.min.y) / rect.height().max(1.0));
        cam.yaw = (fx.clamp(0.0, 1.0) - 0.5) * 360.0;
        if cam.latlong {
            cam.center_v = fy.clamp(0.0, 1.0) * h as f32;
        } else {
            cam.pitch = (0.5 - fy.clamp(0.0, 1.0)) * 180.0;
        }
        cam.clamp();
    }
    if resp.hovered() {
        let dy = ctx.input(|i| i.smooth_scroll_delta.y);
        if dy != 0.0 {
            let c = app.last_canvas_rect;
            let ppp = app.canvas_ppp();
            let fit = (f64::from(c.width() * ppp) / w).min(f64::from(c.height() * ppp) / h);
            if cam.latlong {
                cam.zoom_latlong(f64::from((dy * 0.002).exp()), fit);
            } else {
                cam.scale_fov((-dy * 0.002).exp());
            }
        }
    }
    let lines = frustum_of(app, idx, rect, cam);
    let red = Stroke::new(1.5, Color32::from_rgb(255, 84, 84));
    for l in lines {
        ui.painter().add(egui::Shape::line(l, red));
    }
    true
}

/// Count, Note and Color Sampler markers of the active document, drawn where `to` maps document points (`None`:
/// hidden, behind the camera). The flat canvas draws them as framework overlays of its own view; the projection
/// view draws them here (ported from the 0.23 `analysis_ui::draw_markers`).
pub(crate) fn draw_markers(app: &PhotocraftApp, painter: &egui::Painter, to: &dyn Fn(f64, f64) -> Option<Pos2>) {
    use egui::{Align2, CornerRadius, FontId, pos2, vec2};
    let Some(doc) = app.session.active().map(|d| d.doc.clone()) else { return };
    let color32 = |c: [f32; 3]| Color32::from_rgb((c[0].clamp(0.0, 1.0) * 255.0) as u8, (c[1].clamp(0.0, 1.0) * 255.0) as u8, (c[2].clamp(0.0, 1.0) * 255.0) as u8);
    let v = &app.ui.view;
    if v.shows(v.show.count) {
        for g in doc.measurement.count_groups.iter().filter(|g| g.visible) {
            let c = color32(g.color.to_rgb());
            for (i, p) in g.points.iter().enumerate() {
                let Some(at) = to(p[0] as f64, p[1] as f64) else { continue };
                painter.circle_filled(at, 1.0 + g.marker_size as f32, c);
                let font = FontId::proportional(g.label_size as f32);
                painter.text(at + vec2(2.0 + g.marker_size as f32, -1.0), Align2::LEFT_BOTTOM, format!("{}", i + 1), font, c);
            }
        }
    }
    if v.shows(v.show.notes) {
        for (i, n) in doc.notes.iter().enumerate() {
            let Some(p) = to(n.position[0] as f64, n.position[1] as f64) else { continue };
            let r = egui::Rect::from_min_size(p, vec2(16.0, 20.0));
            painter.rect_filled(r, CornerRadius::same(2), color32(n.color.to_rgb()));
            let sel = app.ui.analysis.note_selected == Some(i);
            painter.rect_stroke(
                r,
                CornerRadius::same(2),
                Stroke::new(if sel { 2.0 } else { 1.0 }, if sel { Color32::WHITE } else { Color32::from_black_alpha(200) }),
                egui::StrokeKind::Outside,
            );
            let ink = Color32::from_black_alpha(140);
            painter.line_segment([r.right_top() + vec2(-5.0, 0.0), r.right_top() + vec2(0.0, 5.0)], Stroke::new(1.0, ink));
            for k in 0..3 {
                let y = r.top() + 7.0 + 4.0 * k as f32;
                painter.line_segment([pos2(r.left() + 3.0, y), pos2(r.right() - 3.0, y)], Stroke::new(1.0, ink));
            }
        }
    }
    // Color Sampler points: View › Extras off hides the markers.
    if !v.extras {
        return;
    }
    let samplers = app.session.active().map(|d| d.color_samplers.clone()).unwrap_or_default();
    for (i, p) in samplers.iter().enumerate() {
        let Some(at) = to(p[0] as f64, p[1] as f64) else { continue };
        for (w, c) in [(3.0, Color32::from_black_alpha(170)), (1.0, Color32::WHITE)] {
            painter.circle_stroke(at, 5.0, Stroke::new(w, c));
            painter.line_segment([at - vec2(8.0, 0.0), at - vec2(6.0, 0.0)], Stroke::new(w, c));
            painter.line_segment([at + vec2(6.0, 0.0), at + vec2(8.0, 0.0)], Stroke::new(w, c));
            painter.line_segment([at - vec2(0.0, 8.0), at - vec2(0.0, 6.0)], Stroke::new(w, c));
            painter.line_segment([at + vec2(0.0, 6.0), at + vec2(0.0, 8.0)], Stroke::new(w, c));
        }
        let font = FontId::proportional(11.0);
        let anchor = at + vec2(7.0, -7.0);
        painter.text(anchor + vec2(1.0, 1.0), Align2::LEFT_BOTTOM, format!("{}", i + 1), font.clone(), Color32::from_black_alpha(180));
        painter.text(anchor, Align2::LEFT_BOTTOM, format!("{}", i + 1), font, Color32::WHITE);
    }
}

/// The document guides drawn through the sphere: a vertical guide is a meridian, a horizontal one a circle of
/// latitude; `to` maps document px to the screen (`None` behind the camera). View › Show › Guides and each guide's
/// colour apply as on the flat canvas (ported from the 0.23 `rulers::draw_guides_projected`).
pub(crate) fn draw_guides(app: &PhotocraftApp, painter: &egui::Painter, doc: &photocraft_doc::Document, to: &dyn Fn(f64, f64) -> Option<Pos2>) {
    if !app.ui.extras.guides || !app.ui.view.shows(app.ui.view.show.canvas_guides) {
        return;
    }
    let g = &app.session.prefs().guides_grid_and_slices;
    let guide = photocraft_engine::prefs::parse_hex(&g.guide_color).map_or(Color32::from_rgb(74, 255, 255), |c| Color32::from_rgb(c[0], c[1], c[2]));
    let (w, h) = (f64::from(doc.size.width), f64::from(doc.size.height));
    let jump = painter.clip_rect().size().length().max(1.0) * 0.5;
    for (vertical, list) in [(true, &doc.guides.vertical), (false, &doc.guides.horizontal)] {
        for &p in list {
            let color = doc.guides.color(vertical, p).map_or(guide, |[r, g, b]| Color32::from_rgb(r, g, b));
            let n = if vertical { 256 } else { 512 };
            let mut runs: Vec<Vec<Pos2>> = vec![Vec::new()];
            for i in 0..=n {
                let s = f64::from(i) / f64::from(n);
                match if vertical { to(p, s * h) } else { to(s * w, p) } {
                    Some(q) => {
                        let jumped = runs.last().and_then(|r| r.last()).is_some_and(|l| (*l - q).length() > jump);
                        if jumped {
                            runs.push(vec![q]);
                        } else if let Some(cur) = runs.last_mut() {
                            cur.push(q);
                        }
                    }
                    None => {
                        if runs.last().is_some_and(|r| !r.is_empty()) {
                            runs.push(Vec::new());
                        }
                    }
                }
            }
            for r in runs.into_iter().filter(|r| r.len() > 1) {
                painter.add(egui::Shape::line(r, Stroke::new(1.0, color)));
            }
        }
    }
}

/// The engine's selection mode word ("replace", "add", "subtract", "intersect") for a `tool` gesture in the
/// projection view with modifiers `m`: the options bar's mode and the held keys, as on the flat canvas
/// (`tool_feedback::selection_op`).
pub(crate) fn selection_mode(app: &PhotocraftApp, tool: Tool, m: egui::Modifiers) -> &'static str {
    let mods = craft::keymap::Mods { cmd: m.mac_cmd, ctrl: m.ctrl, alt: m.alt, shift: m.shift };
    let op = crate::tool_feedback::selection_op(tool, app.ui.selection_mode, mods, crate::tool_feedback::has_selection(app));
    crate::tool_feedback::mode_name(op)
}

/// A click of a point tool at equirect pixel `(x, y)`: what the flat tool's click does there. The flat tools run
/// on the canvas tool host, which this view has none of, so each click is the tool's own command.
fn point_click(app: &mut PhotocraftApp, tool: Tool, x: f64, y: f64, mods: egui::Modifiers) {
    let result = match tool {
        Tool::Eyedropper => {
            let o = app.ui.tool_options.eyedropper;
            let picked = crate::sampling::native_pick(app, [x, y], o.size, o.source);
            let Some(rgb) = picked.map(|(rgb, _)| rgb).or_else(|| crate::sampling::pick(app, [x, y], o.size, o.source)) else { return };
            // ⌥-click picks the background colour, as on the flat canvas.
            let key = if mods.alt { "background" } else { "foreground" };
            let mut params = json!({ key: [rgb[0], rgb[1], rgb[2], 1.0] });
            if let Some((_, inks)) = picked {
                params[format!("{key}Cmyk")] = json!(inks);
            }
            app.run("tools.setColors", params)
        }
        Tool::ColorSampler => {
            if app.session.active().is_some_and(|st| st.color_samplers.len() >= photocraft_engine::sampler_cmds::MAX_SAMPLERS) {
                Err(photocraft_engine::sampler_cmds::limit_message())
            } else {
                let r = app.run("view.colorSamplers.add", json!({"x": x, "y": y}));
                if r.is_ok() {
                    crate::analysis::canvas::reveal_info_panel(app);
                }
                r
            }
        }
        Tool::Count => {
            let r = app.run("count.add", json!({"x": x, "y": y}));
            app.ui.view.show.count |= r.is_ok();
            r
        }
        Tool::Note => crate::analysis::create_note(app, x, y),
        Tool::MagicEraser => {
            crate::eraser_ui::click(app, tool, x, y);
            return;
        }
        _ => return,
    };
    if let Err(e) = result {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}

/// Key presses of this pass as typed, with their modifiers: the craft framework routes an unfocused plain Enter to the
/// window as a submit and the arrows / Home to the canvas tool host, taking them out of egui's input before the
/// projection view (which runs no tool host) can read them. Read from the pass's raw input instead; nothing while a
/// text field has the keyboard. Auto-repeats count when `repeats`.
pub(crate) fn presses(ctx: &egui::Context, repeats: bool) -> Vec<(egui::Key, egui::Modifiers)> {
    if ctx.text_edit_focused() {
        return Vec::new();
    }
    ctx.input(|i| {
        i.raw
            .events
            .iter()
            .filter_map(|e| match e {
                egui::Event::Key { key, pressed: true, repeat, modifiers, .. } if repeats || !repeat => Some((*key, *modifiers)),
                _ => None,
            })
            .collect()
    })
}

/// A plain (or ⌥ / ⇧) Enter pressed this pass in the projection view: see [`presses`].
pub(crate) fn enter_pressed(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_pressed(egui::Key::Enter)) || presses(ctx, false).iter().any(|(k, m)| *k == egui::Key::Enter && !m.command && !m.ctrl)
}

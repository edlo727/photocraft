//! View › Export Projection View… and View › Level Panorama… for Equirectangular Live Projection.
//!
//! - Export saves what the projection view shows (`file.exportProjectionView`), by default at the
//!   view's size in pixels, as PNG, TIFF or EXR (EXR keeps 32-bit float).
//! - Level Panorama straightens a tilted latlong: sliders (and/or horizon points picked in the
//!   view) preview the rotation live on the GPU; Apply turns every layer at full resolution
//!   (`image.levelPanorama`, one History step).

use egui::{Color32, Pos2, Stroke};
use photocraft_engine::equirect::{IDENTITY, Rot, ViewProjection, rot};
use photocraft_engine::projected_level::{level_from_points, mul, rot_x, rot_y, rot_z};
use photocraft_engine::projected_transform::transpose_rot;
use serde_json::json;

use crate::PhotocraftApp;

pub const EXPORT_COMMAND: &str = "view.exportProjectionView";
pub const LEVEL_COMMAND: &str = "view.levelPanorama";

#[derive(Clone, Default)]
struct LevelState {
    open: bool,
    doc: usize,
    /// Camera yaw (degrees) when the panel opened: Tilt and Roll turn about that heading.
    heading: f64,
    yaw: f32,
    tilt: f32,
    roll: f32,
    /// Horizon points picked in the view, as directions in the original (unlevelled) latlong.
    points: Vec<[f64; 3]>,
    picking: bool,
}

#[derive(Clone, Default)]
struct ExportState {
    open: bool,
    doc: usize,
    width: u32,
    height: u32,
}

fn level_id() -> egui::Id {
    egui::Id::unique("pc-level-panorama")
}
fn export_id() -> egui::Id {
    egui::Id::unique("pc-export-projection-view")
}
fn view_px_id(idx: usize) -> egui::Id {
    egui::Id::unique(("pc-projection-view-px", idx))
}

fn level(ctx: &egui::Context) -> LevelState {
    ctx.data(|d| d.get_temp::<LevelState>(level_id())).unwrap_or_default()
}
fn put_level(ctx: &egui::Context, st: LevelState) {
    ctx.data_mut(|d| d.insert_temp(level_id(), st));
}

impl LevelState {
    /// The level rotation: content at direction `a` of the original lands at `R · a`.
    fn rotation(&self) -> Rot {
        let auto = level_from_points(&self.points).unwrap_or(IDENTITY);
        let c = self.heading;
        let manual = mul(&rot_y(c), &mul(&rot_x(f64::from(self.tilt)), &mul(&rot_z(f64::from(self.roll)), &rot_y(-c))));
        mul(&rot_y(f64::from(self.yaw)), &mul(&manual, &auto))
    }
}

fn is_identity(q: &Rot) -> bool {
    (0..3).all(|i| (0..3).all(|j| (q[i][j] - IDENTITY[i][j]).abs() < 1e-12))
}

/// The level rotation previewed in document `idx`'s projection view, if the panel is open on it.
pub fn preview(ctx: &egui::Context, idx: usize) -> Option<Rot> {
    let st = level(ctx);
    (st.open && st.doc == idx).then(|| st.rotation()).filter(|q| !is_identity(q))
}

/// Whether the Level Panorama panel is open on document `idx` (tools are off meanwhile).
pub fn holds(ctx: &egui::Context, idx: usize) -> bool {
    let st = level(ctx);
    st.open && st.doc == idx
}

/// Unit quaternion `[x, y, z, w]` of rotation matrix `m`.
pub fn quaternion(m: &Rot) -> [f64; 4] {
    let t = m[0][0] + m[1][1] + m[2][2];
    let q = if t > 0.0 {
        let s = (t + 1.0).sqrt() * 2.0;
        [(m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s, 0.25 * s]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
        [0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s, (m[2][1] - m[1][2]) / s]
    } else if m[1][1] > m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
        [(m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s, (m[0][2] - m[2][0]) / s]
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
        [(m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s, (m[1][0] - m[0][1]) / s]
    };
    let n = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    q.map(|v| v / n)
}

/// The shader's lookup quaternion for preview `q`: view directions sample the original along `qᵀ`.
pub fn shader_quaternion(q: &Rot) -> [f32; 4] {
    quaternion(&transpose_rot(q)).map(|v| v as f32)
}

/// Called by the projection canvas each frame: remembers the view's pixel size (Export's
/// default), picks horizon points and draws the level guides. Returns true when it took the
/// pointer (the tools then stay off).
pub fn canvas(ctx: &egui::Context, response: &egui::Response, painter: &egui::Painter, rect: egui::Rect, ppp: f32, idx: usize, vp: &ViewProjection) -> bool {
    ctx.data_mut(|d| d.insert_temp(view_px_id(idx), [vp.w.round() as u32, vp.h.round() as u32]));
    let mut st = level(ctx);
    if !(st.open && st.doc == idx) {
        return false;
    }
    let q = st.rotation();
    let to_screen = |v: [f64; 2]| Pos2::new(rect.min.x + v[0] as f32 / ppp, rect.min.y + v[1] as f32 / ppp);
    // The level horizon (the equator after levelling), as a guide.
    let mut line: Vec<Pos2> = Vec::new();
    let flush = |line: &mut Vec<Pos2>| {
        if line.len() > 1 {
            painter.add(egui::Shape::line(std::mem::take(line), Stroke::new(1.5, Color32::from_rgb(255, 200, 40))));
        }
        line.clear();
    };
    for i in 0..=720 {
        let t = f64::from(i).to_radians() / 2.0;
        match vp.dir_to_view([t.sin(), 0.0, t.cos()]) {
            Some(v) if v[0] > -vp.w && v[0] < 2.0 * vp.w && v[1] > -vp.h && v[1] < 2.0 * vp.h => line.push(to_screen(v)),
            _ => flush(&mut line),
        }
    }
    flush(&mut line);
    // Picked points, where they land after levelling.
    for d in &st.points {
        if let Some(v) = vp.dir_to_view(rot(&q, *d)) {
            let p = to_screen(v);
            painter.circle_stroke(p, 5.0, Stroke::new(2.0, Color32::BLACK));
            painter.circle_stroke(p, 4.0, Stroke::new(1.5, Color32::from_rgb(80, 220, 255)));
        }
    }
    if st.picking {
        ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        if response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            let d = vp.view_to_dir(f64::from((p.x - rect.min.x) * ppp), f64::from((p.y - rect.min.y) * ppp));
            // Back to the original latlong: the levelled view shows original direction qᵀ · d.
            st.points.push(rot(&transpose_rot(&q), d));
            if st.points.len() >= 2 {
                // The points now set the level; the sliders start again from it.
                (st.tilt, st.roll) = (0.0, 0.0);
            }
            put_level(ctx, st);
        }
        return true;
    }
    false
}

/// Open the panels from the View menu.
pub fn open_level(app: &mut PhotocraftApp, ctx: &egui::Context) -> Result<serde_json::Value, String> {
    let idx = app.session.active_index().ok_or("no document")?;
    let cam = app.ui.views.get(idx).and_then(|v| v.projection).ok_or("turn on View › Equirectangular Live Projection first")?;
    put_level(ctx, LevelState { open: true, doc: idx, heading: f64::from(cam.yaw), ..LevelState::default() });
    Ok(json!(true))
}

pub fn open_export(app: &mut PhotocraftApp, ctx: &egui::Context) -> Result<serde_json::Value, String> {
    let idx = app.session.active_index().ok_or("no document")?;
    if app.ui.views.get(idx).and_then(|v| v.projection).is_none() {
        return Err("turn on View › Equirectangular Live Projection first".into());
    }
    let [w, h] = ctx.data(|d| d.get_temp::<[u32; 2]>(view_px_id(idx))).unwrap_or([1920, 1080]);
    ctx.data_mut(|d| d.insert_temp(export_id(), ExportState { open: true, doc: idx, width: w.max(1), height: h.max(1) }));
    Ok(json!(true))
}

pub fn enabled(app: &PhotocraftApp) -> bool {
    app.session.active_index().is_some_and(|i| crate::live_projection::active(app, i))
}

/// Draw the two panels (each frame).
pub fn windows(app: &mut PhotocraftApp, ctx: &egui::Context) {
    level_window(app, ctx);
    export_window(app, ctx);
}

fn level_window(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let mut st = level(ctx);
    if !st.open {
        return;
    }
    if !app.ui.views.get(st.doc).is_some_and(|v| v.projection.is_some()) || app.session.active_index() != Some(st.doc) {
        put_level(ctx, LevelState::default());
        return;
    }
    let (mut apply, mut close) = (false, false);
    let mut open = true;
    egui::Window::new("Level Panorama").open(&mut open).resizable(false).collapsible(false).show(ctx, |ui| {
        ui.label("Straighten a tilted horizon. The view previews it live; Apply turns every layer at full resolution.");
        ui.add_space(4.0);
        egui::Grid::new("pc-level-grid").num_columns(2).show(ui, |ui| {
            ui.label("Tilt (forward/back)");
            ui.add(egui::Slider::new(&mut st.tilt, -45.0..=45.0).suffix("°").step_by(0.05));
            ui.end_row();
            ui.label("Roll (left/right)");
            ui.add(egui::Slider::new(&mut st.roll, -45.0..=45.0).suffix("°").step_by(0.05));
            ui.end_row();
            ui.label("Turn (seam position)");
            ui.add(egui::Slider::new(&mut st.yaw, -180.0..=180.0).suffix("°").step_by(0.1));
            ui.end_row();
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.toggle_value(&mut st.picking, "Pick Horizon Points");
            ui.label(match st.points.len() {
                0 => "Click 2 or more points on the real horizon".to_string(),
                1 => "1 point: click at least one more".to_string(),
                n => format!("{n} points: levelled to them"),
            });
        });
        ui.horizontal(|ui| {
            if ui.add_enabled(!st.points.is_empty(), egui::Button::new("Clear Points")).clicked() {
                st.points.clear();
            }
            if ui.button("Reset").clicked() {
                st = LevelState { open: true, doc: st.doc, heading: st.heading, ..LevelState::default() };
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.add_enabled(!is_identity(&st.rotation()), egui::Button::new("Apply")).clicked() {
                apply = true;
            }
            if ui.button("Cancel").clicked() {
                close = true;
            }
        });
    });
    if apply {
        let q = st.rotation();
        match app.run("image.levelPanorama", json!({"rotation": q.concat()})) {
            Ok(v) => {
                let skipped: Vec<String> = v.get("skipped").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                app.ui.status = if skipped.is_empty() { "Panorama levelled".into() } else { format!("Panorama levelled; not turned (rasterize them first): {}", skipped.join(", ")) };
                app.ui.status_error = !skipped.is_empty();
            }
            Err(e) => {
                app.ui.status = format!("Level Panorama: {e}");
                app.ui.status_error = true;
            }
        }
        close = true;
    }
    if close || !open {
        st = LevelState::default();
    }
    put_level(ctx, st);
}

fn export_window(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let Some(mut st) = ctx.data(|d| d.get_temp::<ExportState>(export_id())) else { return };
    if !st.open {
        return;
    }
    let (mut go, mut close, mut open) = (false, false, true);
    let view_px = ctx.data(|d| d.get_temp::<[u32; 2]>(view_px_id(st.doc)));
    egui::Window::new("Export Projection View").open(&mut open).resizable(false).collapsible(false).show(ctx, |ui| {
        ui.label("Saves what the projection view shows. PNG, TIFF or EXR (EXR keeps 32-bit float).");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Size");
            ui.add(egui::DragValue::new(&mut st.width).range(1..=16384).suffix(" px"));
            ui.label("×");
            ui.add(egui::DragValue::new(&mut st.height).range(1..=16384).suffix(" px"));
        });
        if let Some([w, h]) = view_px {
            ui.horizontal(|ui| {
                if ui.button("Use View Size").clicked() {
                    (st.width, st.height) = (w, h);
                }
                ui.label(format!("The view is {w} × {h} px"));
                if ui.button("Double").clicked() {
                    (st.width, st.height) = ((w * 2).min(16384), (h * 2).min(16384));
                }
            });
        }
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Export…").clicked() {
                go = true;
            }
            if ui.button("Cancel").clicked() {
                close = true;
            }
        });
    });
    if go {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let name = app.session.documents().get(st.doc).map_or("view".to_string(), |d| d.doc.name.clone());
            let stem = std::path::Path::new(&name).file_stem().and_then(|s| s.to_str()).unwrap_or("view").to_string();
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("PNG", &["png"])
                .add_filter("TIFF", &["tif", "tiff"])
                .add_filter("OpenEXR", &["exr"])
                .set_file_name(format!("{stem}_view.png"))
                .save_file()
            {
                let mut path = path;
                if path.extension().is_none() {
                    path.set_extension("png");
                }
                export(app, ctx, st.doc, &path.to_string_lossy(), st.width, st.height);
            }
        }
        close = true;
    }
    if close || !open {
        st.open = false;
    }
    ctx.data_mut(|d| d.insert_temp(export_id(), st));
}

/// Run the export for document `idx`'s current projection view at `w × h` pixels (the field of
/// view stays the vertical one the view shows, so a different aspect widens or narrows it).
pub fn export(app: &mut PhotocraftApp, ctx: &egui::Context, idx: usize, path: &str, w: u32, h: u32) {
    let Some(cam) = app.ui.views.get(idx).and_then(|v| v.projection) else { return };
    let mut p = json!({"path": path, "projection": {"yaw": cam.yaw, "pitch": cam.pitch, "fov": cam.fov, "width": w, "height": h}});
    if let Some(q) = preview(ctx, idx) {
        p["rotation"] = json!(q.concat());
    }
    match app.run("file.exportProjectionView", p) {
        Ok(_) => {
            app.ui.status = format!("Exported the projection view ({w} × {h}) to {path}");
            app.ui.status_error = false;
        }
        Err(e) => {
            app.ui.status = format!("Export Projection View: {e}");
            app.ui.status_error = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quaternion_rotates_like_the_matrix() {
        let m = mul(&rot_y(33.0), &mul(&rot_x(-12.0), &rot_z(71.0)));
        let q = quaternion(&m);
        let v = [0.2, -0.5, 0.84];
        // v + 2 q×(q×v + w v), as in fs_proj.
        let c = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let qv = [q[0], q[1], q[2]];
        let t = c(qv, v);
        let t = [t[0] + q[3] * v[0], t[1] + q[3] * v[1], t[2] + q[3] * v[2]];
        let t = c(qv, t);
        let r = [v[0] + 2.0 * t[0], v[1] + 2.0 * t[1], v[2] + 2.0 * t[2]];
        let e = rot(&m, v);
        for i in 0..3 {
            assert!((r[i] - e[i]).abs() < 1e-9, "{r:?} vs {e:?}");
        }
    }

    #[test]
    fn level_state_with_no_change_is_identity_and_picks_level_the_horizon() {
        let st = LevelState { open: true, heading: 40.0, ..LevelState::default() };
        assert!(is_identity(&st.rotation()));
        let tilt = mul(&rot_x(9.0), &rot_z(5.0));
        let pts: Vec<[f64; 3]> = (0..4).map(|i| rot(&tilt, [f64::from(i).sin(), 0.0, f64::from(i).cos()])).collect();
        let st = LevelState { open: true, heading: 40.0, points: pts.clone(), ..LevelState::default() };
        for d in &pts {
            assert!(rot(&st.rotation(), *d)[1].abs() < 1e-9);
        }
    }
}

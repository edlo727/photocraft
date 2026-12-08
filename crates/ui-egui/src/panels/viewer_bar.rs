//! PhotoCraft VFX's viewer bar (Nuke's viewer controls), ported onto 0.24's document area: a row
//! above the status bar for the active document with the OCIO viewer (on/off, Display / View,
//! Look and a viewer LUT from the config), the viewer channel, and for 32-bit documents exposure
//! (stops) and gamma. Every control is display only and kept per document; each one runs the
//! same engine command as its View menu item (`view.ocioViewer`, `view.viewerChannel.*`,
//! `view.thirtyTwoBitPreviewOptions`). Plain egui widgets, as `spherical_widgets`.

use super::PhotocraftApp;
use egui::RichText;
use photocraft_engine::color_cmds::ColorExt;
use photocraft_engine::proof_sim::ViewerChannel;
use serde_json::{Value, json};

/// The LUT menu's "Load LUT…" entry.
const LOAD: &str = "\u{0}load";
/// File types OCIO reads as a viewer LUT.
const LUT_EXTENSIONS: &[&str] =
    &["cube", "3dl", "csp", "spi1d", "spi3d", "spimtx", "clf", "ctf", "cc", "ccc", "cdl", "lut", "mga", "m3d", "itx", "look", "vf", "hdl", "cub", "1dl"];

/// Show the viewer bar as a bottom panel of `ui` (above the status bar when called after it).
pub(crate) fn viewer_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui, height: f32) {
    if app.session.active().is_none() {
        return;
    }
    egui::Panel::bottom(ui.scope_id().with("vfx_viewer_bar"))
        .frame(egui::Frame::NONE.fill(ui.visuals().panel_fill).inner_margin(egui::Margin::symmetric(10, 0)))
        .resizable(false)
        .show_separator_line(false)
        .exact_size(height)
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let run = controls(app, ui);
                let result = match run {
                    Some((id, p)) if id == LOAD => {
                        let _ = p;
                        app.pick_file_bytes_filtered(LUT_EXTENSIONS, |app, name, _bytes| app.run("view.ocioViewer", json!({"lut": name})))
                    }
                    Some((crate::input_space_ui::COMMAND, _)) => crate::input_space_ui::open(app).map(|_| Value::Null),
                    Some((id, p)) => app.run(id, p),
                    None => Ok(Value::Null),
                };
                if let Err(e) = result {
                    app.ui.status = e;
                    app.ui.status_error = true;
                }
            });
        });
}

fn small(text: &str) -> RichText {
    RichText::new(text).size(11.5)
}

/// Draw the controls; the command a change asks for.
fn controls(app: &mut PhotocraftApp, ui: &mut egui::Ui) -> Option<(&'static str, Value)> {
    let mut run: Option<(&'static str, Value)> = None;
    match photocraft_engine::ocio_viewer::menus(&app.session) {
        Ok((v, cfg)) => {
            let mut on = v.enabled;
            if ui.checkbox(&mut on, small(tl!("OCIO"))).on_hover_text(cfg.name().to_string()).changed() {
                run = Some(("view.ocioViewer", json!({"enabled": on})));
            }
            ui.add_enabled_ui(on, |ui| {
                // Display and view as one menu, as Nuke's viewer lists them ("ACES 1.0 - SDR Video (sRGB)").
                const SEP: char = '\u{1}';
                let short = |d: &str| d.trim_end_matches(" - Display").to_string();
                let several = cfg.displays().len() > 1;
                let keys: Vec<(String, String)> = cfg
                    .displays()
                    .iter()
                    .flat_map(|d| {
                        d.views.iter().map(move |view| {
                            let label = if several { format!("{view} ({})", short(&d.name)) } else { view.clone() };
                            (format!("{}{SEP}{view}", d.name), label)
                        })
                    })
                    .collect();
                let current = format!("{}{SEP}{}", v.display, v.view);
                let shown = keys.iter().find(|(k, _)| *k == current).map_or_else(|| v.view.clone(), |(_, l)| l.clone());
                let viewer_label = ui.label(small(tl!("Viewer")));
                egui::ComboBox::from_id_salt("vfx-viewer-view").width(240.0).selected_text(small(&shown)).show_ui(ui, |ui| {
                    for (k, l) in &keys {
                        if ui.selectable_label(*k == current, l.as_str()).clicked()
                            && let Some((display, view)) = k.split_once(SEP)
                        {
                            run = Some(("view.ocioViewer", json!({"display": display, "view": view})));
                        }
                    }
                })
                .response
                .labelled_by(viewer_label.id);
                // The input colour space describes the image, so it is Image › Input Colour Space…;
                // a tag shows it here while it isn't automatic, and opens the dialog.
                let tag = crate::input_space_ui::tag(&v.input);
                if !tag.is_empty()
                    && ui
                        .add(egui::Label::new(small(&tag).color(ui.visuals().hyperlink_color)).sense(egui::Sense::click()))
                        .on_hover_text(tl!("Image › Input Colour Space… (click to change)"))
                        .clicked()
                {
                    run = Some((crate::input_space_ui::COMMAND, Value::Null));
                }
                if !cfg.looks().is_empty() {
                    let look_label = ui.label(small(tl!("Look")));
                    let none = tl!("No Look");
                    let shown = if v.look.is_empty() { none.to_string() } else { v.look.clone() };
                    egui::ComboBox::from_id_salt("vfx-viewer-look").width(130.0).selected_text(small(&shown)).show_ui(ui, |ui| {
                        if ui.selectable_label(v.look.is_empty(), none).clicked() {
                            run = Some(("view.ocioViewer", json!({"look": ""})));
                        }
                        for x in cfg.looks() {
                            if ui.selectable_label(*x == v.look, x.as_str()).clicked() {
                                run = Some(("view.ocioViewer", json!({"look": x})));
                            }
                        }
                    })
                    .response
                    .labelled_by(look_label.id);
                }
                // Viewer LUT: none, a recent file, or Load… (any format OCIO reads).
                let recent = app.session.color().recent_luts.clone();
                let name = |p: &str| std::path::Path::new(p).file_name().map_or_else(|| p.to_string(), |n| n.to_string_lossy().into_owned());
                let lut_label = ui.label(small(tl!("LUT")));
                let none = tl!("No LUT");
                let shown = if v.lut.is_empty() { none.to_string() } else { name(&v.lut) };
                egui::ComboBox::from_id_salt("vfx-viewer-lut").width(140.0).selected_text(small(&shown)).show_ui(ui, |ui| {
                    if ui.selectable_label(v.lut.is_empty(), none).clicked() {
                        run = Some(("view.ocioViewer", json!({"lut": ""})));
                    }
                    let mut all = recent.clone();
                    if !v.lut.is_empty() && !all.contains(&v.lut) {
                        all.push(v.lut.clone());
                    }
                    for p in &all {
                        if ui.selectable_label(*p == v.lut, name(p)).on_hover_text(p.as_str()).clicked() {
                            run = Some(("view.ocioViewer", json!({"lut": p})));
                        }
                    }
                    if ui.selectable_label(false, tl!("Load LUT…")).clicked() {
                        run = Some((LOAD, Value::Null));
                    }
                })
                .response
                .labelled_by(lut_label.id);
                if !v.lut.is_empty() {
                    let lut_in_label = ui.label(small(tl!("LUT input")));
                    let shown = if v.lut_space.is_empty() { tl!("Automatic").to_string() } else { v.lut_space.clone() };
                    egui::ComboBox::from_id_salt("vfx-viewer-lut-space").width(170.0).selected_text(small(&shown)).show_ui(ui, |ui| {
                        for c in cfg.colorspaces() {
                            if ui.selectable_label(c.name == v.lut_space, c.name.as_str()).clicked() {
                                run = Some(("view.ocioViewer", json!({"lutSpace": c.name})));
                            }
                        }
                    })
                    .response
                    .labelled_by(lut_in_label.id);
                }
            });
        }
        Err(e) => {
            ui.label(small(&crate::i18n::fmt(tl!("OCIO: {error}"), &[("error", &e)])).color(ui.visuals().warn_fg_color));
        }
    }
    ui.separator();
    let Some(st) = app.session.active() else { return run };
    let (doc, float) = (st.doc.id, st.doc.depth == photocraft_color::SampleType::F32);
    let channel = app.session.color().viewer_channel(doc);
    let chan_label = ui.label(small(tl!("Channel")));
    egui::ComboBox::from_id_salt("vfx-viewer-channel").width(100.0).selected_text(small(tl!(channel.label()))).show_ui(ui, |ui| {
        for c in ViewerChannel::ALL {
            if ui.selectable_label(c == channel, tl!(c.label())).clicked() {
                run = Some(("view.viewerChannel.rgb", json!({"channel": c.id()})));
            }
        }
    })
    .response
    .labelled_by(chan_label.id);
    if float {
        ui.separator();
        let h = app.session.color().hdr.get(&doc).copied().unwrap_or_default();
        let expo_label = ui.label(small(tl!("Exposure")));
        let mut e = h.exposure;
        if ui.add(egui::DragValue::new(&mut e).range(-20.0..=20.0).speed(0.05).max_decimals(2)).labelled_by(expo_label.id).changed() {
            run = Some(("view.thirtyTwoBitPreviewOptions", json!({"method": "exposureGamma", "exposure": e})));
        }
        let gam_label = ui.label(small(tl!("Gamma")));
        let mut g = h.gamma;
        if ui.add(egui::DragValue::new(&mut g).range(0.1..=9.99).speed(0.01).max_decimals(2)).labelled_by(gam_label.id).changed() {
            run = Some(("view.thirtyTwoBitPreviewOptions", json!({"method": "exposureGamma", "gamma": g})));
        }
        if (h.exposure != 0.0 || h.gamma != 1.0) && ui.small_button(tl!("Reset")).clicked() {
            run = Some(("view.thirtyTwoBitPreviewOptions", json!({"method": "exposureGamma", "exposure": 0.0, "gamma": 1.0})));
        }
    }
    run
}

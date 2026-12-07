//! Image › Input Colour Space…: what colour space the active document's pixels are in, for the
//! OCIO viewer (`photocraft_engine::ocio_viewer::OcioViewer::input`), as the colorspace knob of
//! Nuke's Read. It describes the image, so it lives here rather than on the viewer bar, which
//! shows a short `IN:` tag while it isn't automatic. With explicit params the engine runs directly.
//!
//! PhotoCraft VFX 0.7's dialog, re-expressed on 0.24's hosted parameter dialog: a radio group
//! (Automatic / Display-referred / a colour space of the config, each with VFX's explanation as
//! its detail line) and the config's colour spaces as a menu shown for the third choice.

use craft::ui::contract::Bind;
use craft::ui::dialog::DialogId;
use craft::ui::patterns::form_dialogs::{DialogFields, Param, ParamKind, ParamResult, ParamDialog};
use craft::ui::runtime::env::Label;
use photocraft_engine::ocio_viewer::INPUT_DISPLAY;
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::dialogs::params;

/// The engine command and the dialog's key.
pub const COMMAND: &str = "image.inputColorSpace";

/// Whether the hosted dialog with `key` is Input Colour Space.
pub(crate) fn owns(key: &str) -> bool {
    key == COMMAND
}

/// The short tag the viewer bar shows for a non-automatic `input`.
pub fn tag(input: &str) -> String {
    match input {
        "" => String::new(),
        INPUT_DISPLAY => tl!("IN: Display-referred").to_string(),
        s => crate::i18n::fmt(tl!("IN: {space}"), &[("space", s)]),
    }
}

pub fn open(app: &mut PhotocraftApp) -> Result<DialogId, String> {
    let (v, cfg) = photocraft_engine::ocio_viewer::menus(&app.session)?;
    let spaces: Vec<String> = cfg.colorspaces().iter().map(|c| c.name.clone()).collect();
    let (mode, space) = match v.input.as_str() {
        "" => ("auto", spaces.first().cloned().unwrap_or_default()),
        INPUT_DISPLAY => ("display", spaces.first().cloned().unwrap_or_default()),
        s => ("space", s.to_string()),
    };
    let off = !v.enabled;
    let mut fields = DialogFields::new();
    fields.set("mode", mode.to_string());
    fields.set("space", space.clone());
    let captured = json!({"gen": app.session.active_generation()});
    Ok(params::open_param_unsaved(app, COMMAND, fields, captured, move |fields: &mut DialogFields| {
        let modes = vec![
            (
                "auto".to_string(),
                Label::from(tl!("Automatic (from the document's profile)")),
                Label::from(tl!("sRGB images are decoded to linear light and linear documents are used as they are, then shown through the viewer's view. A graded sRGB image looks darker and more contrasty under an ACES view, as it does in Nuke.")),
            ),
            (
                "display".to_string(),
                Label::from(tl!("Display-referred (graded image)")),
                Label::from(tl!("The image is taken as already graded for the screen: the viewer's view is inverted first, so it looks as it does without OCIO, and a look or LUT applies on top. Use it for sRGB photos, textures and matte paintings.")),
            ),
            (
                "space".to_string(),
                Label::from(tl!("A colour space of the OCIO config")),
                Label::from(tl!("The pixel values are taken as this colour space of the OCIO config (for example a log plate) and converted to the scene-linear space before the view.")),
            ),
        ];
        let title = if off {
            tl!("Colour space (only the OCIO viewer uses this; it is off for this document — display only, the pixels never change)")
        } else {
            tl!("Colour space (display only: the pixels never change)")
        };
        let opts: Vec<(String, Label)> = spaces.iter().map(|s| (s.clone(), Label::from(s.clone()))).collect();
        let rows = vec![
            Param::new("mode", title, ParamKind::radio_with_details(modes, Some("auto".into()))),
            Param::new("space", tl!("Colour space:"), ParamKind::choice(opts, spaces.first().cloned())).visible_when("mode", "space"),
        ];
        ParamDialog::command(COMMAND, tl!("Input Colour Space"), rows).values(Bind::bound(fields))
    }))
}

/// Refuses OK once another document has been activated: the setting is per document.
pub(crate) fn check(app: &mut PhotocraftApp, result: &ParamResult) -> Result<(), Label> {
    let captured = params::captured(app, &result.key);
    if captured.get("gen").and_then(Value::as_u64) != Some(app.session.active_generation()) {
        return Err(Label::from(tl!("The document changed. Open Input Colour Space again.")));
    }
    Ok(())
}

/// The `input` OK sets.
pub(crate) fn input(fields: &DialogFields) -> String {
    match fields.text("mode") {
        Some("display") => INPUT_DISPLAY.to_string(),
        Some("space") => fields.text("space").unwrap_or_default().to_string(),
        _ => String::new(),
    }
}

/// OK: sets the document's input colour space; an engine refusal goes to the status line.
pub(crate) fn run(app: &mut PhotocraftApp, _ctx: &egui::Context, result: ParamResult) {
    let outcome = app.run(COMMAND, json!({"input": input(&result.fields)}));
    crate::dialogs::alerts::report(app, outcome);
}

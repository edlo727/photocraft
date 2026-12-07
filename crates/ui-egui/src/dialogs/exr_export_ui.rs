//! PhotoCraft VFX: File › Export › Export Multi-channel EXR (ACES)… — every layer as its own EXR
//! layer (.R .G .B .A), optionally a flat `rgba` beauty pass, and a matching Nuke script (.nk).
//!
//! VFX 0.7's options window, re-expressed on 0.24's hosted parameter dialog: Compression, Data
//! Type, Groups, Flat beauty and Generate .nk. OK asks where to save (the export picker), then the
//! export runs as a background job with progress and Cancel; the status line reports the result.

use craft::ui::contract::Bind;
use craft::ui::dialog::DialogId;
use craft::ui::patterns::form_dialogs::{DialogFields, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::env::Label;
use photocraft_io::exr_export::{GroupExport, NukeCompression, NukeExportOptions};
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::dialogs::params as dialog_params;

/// The menu command.
pub const COMMAND: &str = "file.export.exrAces";
/// The dialog's key.
pub const KIND: &str = "file.export.exrAces";
/// The background job command of an EXR + Nuke script export.
pub const EXR_EXPORT_JOB: &str = "file.exportNukeExr";

/// Whether the hosted dialog with `key` is this one.
pub(crate) fn owns(key: &str) -> bool {
    key == KIND
}

/// Opens the options dialog for the active document.
pub fn open(app: &mut PhotocraftApp) -> Option<DialogId> {
    let st = app.session.active()?;
    // A document opened from a 16-bit half EXR exports as half again by default.
    let half = st.doc.file_encoding.exr_half == Some(true);
    let captured = json!({"gen": app.session.active_generation()});
    let mut fields = DialogFields::new();
    fields.set("dataType", if half { "half" } else { "float" }.to_string());
    Some(dialog_params::open_param(app, KIND, fields, captured, move |fields: &mut DialogFields| {
        let compression = vec![
            ("zip1".to_string(), Label::from(tl!("ZIP (1 scanline)"))),
            ("zip16".to_string(), Label::from(tl!("ZIP (16 scanlines)"))),
            ("piz".to_string(), Label::from(tl!("PIZ (wavelet lossless)"))),
            ("rle".to_string(), Label::from(tl!("RLE (run length)"))),
            ("none".to_string(), Label::from(tl!("Uncompressed"))),
        ];
        let data_type = vec![("half".to_string(), Label::from(tl!("16-bit half float"))), ("float".to_string(), Label::from(tl!("32-bit float")))];
        let groups = vec![
            (
                "branches".to_string(),
                Label::from(tl!("Keep layers (group branches)")),
                Label::from(tl!("Every layer is its own EXR layer; each group is rebuilt in the .nk as a branch merged with the group's blend mode, opacity and mask.")),
            ),
            (
                "merged".to_string(),
                Label::from(tl!("Merge each group into one layer")),
                Label::from(tl!("Each group is merged into one EXR layer, as Layer \u{203a} Merge Group does, keeping the group's blend mode, opacity and mask. Your document is not changed.")),
            ),
        ];
        let rows = vec![
            Param::new("compression", tl!("Compression:"), ParamKind::choice(compression, Some("zip1".into()))),
            Param::new("dataType", tl!("Data Type:"), ParamKind::radio(data_type, Some("float".into()))),
            Param::new("groups", tl!("Groups:"), ParamKind::radio_with_details(groups, Some("branches".into()))),
            Param::section(tl!("Layers & Channels")),
            Param::new("flatBeauty", tl!("Flat (default 'rgba' beauty pass)"), ParamKind::bool(true))
                .hint(tl!("Includes the current workspace layer stack with individual .R .G .B .A channels")),
            Param::new("nukeScript", tl!("Generate .nk Nuke Script alongside EXR"), ParamKind::bool(true)).tooltip(tl!(
                "Builds a Nuke node graph matching your layers: blend modes, clipping groups (clipped grades stay on their layer), masks on the Merge mask inputs, and groups."
            )),
        ];
        ParamDialog::command(KIND, tl!("EXR Export Options"), rows).values(Bind::bound(fields))
    }))
}

/// The export options for the dialog's values.
pub fn options(f: &DialogFields) -> NukeExportOptions {
    let compression = match f.text("compression").unwrap_or("zip1") {
        "zip16" => NukeCompression::ZipBlock,
        "piz" => NukeCompression::Piz,
        "rle" => NukeCompression::Rle,
        "none" => NukeCompression::None,
        _ => NukeCompression::ZipScanline,
    };
    let groups = if f.text("groups") == Some("merged") { GroupExport::Merged } else { GroupExport::Branches };
    NukeExportOptions {
        compression,
        include_flat_beauty: f.bool("flatBeauty").unwrap_or(true),
        use_32bit: f.text("dataType") != Some("half"),
        write_nuke_script: f.bool("nukeScript").unwrap_or(true),
        groups,
    }
}

/// Refuses OK once another document has been activated: the export is the opener's.
pub(crate) fn check(app: &mut PhotocraftApp, result: &ParamResult) -> Result<(), Label> {
    let captured = dialog_params::captured(app, &result.key);
    if captured.get("gen").and_then(Value::as_u64) != Some(app.session.active_generation()) {
        return Err(Label::from(tl!("The document changed. Choose Export Multi-channel EXR (ACES) again.")));
    }
    Ok(())
}

/// OK: asks where to save, then exports there on a worker.
pub(crate) fn run(app: &mut PhotocraftApp, _ctx: &egui::Context, result: ParamResult) {
    let opts = options(&result.fields);
    let stem = app.session.active().map(|st| st.doc.name.clone()).unwrap_or_default();
    let stem = std::path::Path::new(&stem).file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| "multichannel_export".into());
    let picked = app.pick_export(&format!("{stem}.exr"), move |app, path| start(app, std::path::PathBuf::from(path), opts));
    crate::dialogs::alerts::report(app, picked);
}

/// Exports the active document to `path` on a worker thread: the window keeps drawing, the
/// progress shows (with Cancel) while it runs, and the result is reported when it ends
/// ([`exported`], from `jobs_ui`).
fn start(app: &mut PhotocraftApp, path: std::path::PathBuf, opts: NukeExportOptions) -> Result<Value, String> {
    let Some(active) = app.session.active() else { return Err(tl!("No document is open.").to_string()) };
    let doc = std::sync::Arc::clone(&active.doc);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let label = crate::i18n::fmt(tl!("Exporting {name}"), &[("name", &name)]);
    let result = json!({"path": path.to_string_lossy(), "name": name, "nk": opts.write_nuke_script});
    let started = app.session.start_job(
        EXR_EXPORT_JOB,
        json!({"path": path.to_string_lossy()}),
        &label,
        true,
        move |ctx| {
            let report = |f: f32, m: &str| {
                ctx.progress(f, m);
                !ctx.cancelled()
            };
            photocraft_io::exr_export::export_multichannel_exr_with_options(&doc, &path, opts, &report)
                .map_err(|e| if ctx.cancelled() { photocraft_engine::EngineError::Cancelled } else { photocraft_engine::EngineError::Other(e) })
        },
        move |_, ()| Ok(result),
    );
    match started.map_err(|e| crate::i18n::fmt(tl!("EXR export failed: {error}"), &[("error", &e.to_string())]))? {
        photocraft_engine::jobs::Started::Done(v) => {
            exported(app, &v);
            Ok(v)
        }
        photocraft_engine::jobs::Started::Job(job) => {
            app.jobs.last_started = Some(job);
            app.ui.status.clear();
            app.ui.status_error = false;
            Ok(Value::Null)
        }
    }
}

/// The status line once the export has written its files.
pub fn exported(app: &mut PhotocraftApp, v: &Value) {
    let name = v.get("name").and_then(Value::as_str).unwrap_or_default();
    let nk = v.get("nk").and_then(Value::as_bool).unwrap_or(false);
    app.ui.status = if nk {
        crate::i18n::fmt(tl!("Exported {name} and its Nuke script"), &[("name", name)])
    } else {
        crate::i18n::fmt(tl!("Exported {name}"), &[("name", name)])
    };
    app.ui.status_error = false;
}

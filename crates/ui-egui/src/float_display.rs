//! Projection Edition: View › Float Display for Large Documents. 16- and 32-bit documents over the GPU canvas's
//! 100 MP float cap (`gpu_canvas::F16_BUDGET_PX`) get the `Rgba16Float` canvas too, so large HDR panoramas don't band
//! or clip at 8 bits. Only that cap is lifted: the canvas must still fit the GPU memory budget (Preferences ›
//! Performance), else it stays 8-bit as upstream decides. The option is saved with the tool options; the GPU canvas
//! reads a process-wide flag, synced every frame.

use serde_json::{Value, json};

use crate::PhotocraftApp;

/// The View menu command.
pub const COMMAND: &str = "view.floatDisplayLargeDocuments";

/// Brings the GPU canvas's flag in line with the saved option. When it changes, every document's canvas cache is
/// forgotten, so the next frame refreshes it in full and `GpuCanvas` re-creates the texture in the new format
/// (its upload compares the stored format with `format_for`).
pub(crate) fn sync(app: &mut PhotocraftApp) {
    if crate::gpu_canvas::set_float_large(app.ui.tool_options.float_display_large) {
        app.canvases.clear();
        app.ctx().request_repaint();
    }
}

/// Runs the toggle: `{"on": bool}` sets it, no `on` flips it. Returns the new state.
pub(crate) fn run(app: &mut PhotocraftApp, p: &Value) -> Result<Value, String> {
    let cur = app.ui.tool_options.float_display_large;
    app.ui.tool_options.float_display_large = p.get("on").and_then(Value::as_bool).unwrap_or(!cur);
    sync(app);
    Ok(json!(app.ui.tool_options.float_display_large))
}

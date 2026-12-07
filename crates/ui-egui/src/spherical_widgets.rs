//! The few 0.23 `widgets` helpers the Window › Spherical panel and its Camera Coverage Map (PhotoCraft VFX 0.7) use,
//! on plain egui: 0.24 builds its panels on the craft framework and has no `widgets` module.

use egui::{Color32, Response, Ui};

/// An on/off switch with its label.
pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    ui.checkbox(on, label)
}

/// A small button `height` points tall.
pub fn compact_button(ui: &mut Ui, label: &str, height: f32) -> Response {
    ui.add(egui::Button::new(label).min_size(egui::vec2(0.0, height)))
}

/// A checkbox with its label.
pub fn checkbox(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    ui.checkbox(on, label)
}

/// A labelled slider over `range`, its value shown with `suffix`. (`_gradient`, a track gradient in 0.23, isn't drawn.)
pub fn slider_row(ui: &mut Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str, _gradient: Option<&[Color32]>) -> Response {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(egui::Slider::new(value, range).suffix(suffix))
    })
    .inner
}

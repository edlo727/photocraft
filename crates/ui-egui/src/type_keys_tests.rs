//! Ed's report on trial2: with the Type tool, typed letters switch tools, Space does nothing and a font change
//! isn't applied. Whole app (real key and text events), flat canvas and Equirectangular Live Projection.

use egui::{Event, Key, Modifiers, PointerButton, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

use crate::{PhotocraftApp, Services, Tool};

fn app_harness(projection: bool) -> Harness<'static, Box<PhotocraftApp>> {
    let mut h = Harness::builder().with_size(vec2(1600.0, 1000.0)).with_max_steps(64).with_step_dt(1.0 / 60.0).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, crate::theme::AppTheme::pro());
        let mut app = PhotocraftApp::with_context(cc.egui_ctx.clone(), photocraft_engine::Session::new(), Services::default());
        app.run("file.new", json!({"width": 800, "height": 400})).unwrap();
        app.ui.tool = Tool::Type;
        app
    });
    h.run_steps(5);
    if projection {
        let ctx = h.ctx.clone();
        crate::menus::invoke(h.state_mut(), &ctx, crate::live_projection::COMMAND, json!({})).unwrap();
        h.run_steps(5);
        assert!(crate::live_projection::active(h.state(), 0));
    }
    h
}

fn click(h: &mut Harness<'_, Box<PhotocraftApp>>, at: egui::Pos2) {
    h.event(Event::PointerMoved(at));
    h.run_steps(2);
    h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(1);
    h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(4);
}

/// Types `s` as a keyboard does: each key's press, its text, its release.
fn type_str(h: &mut Harness<'_, Box<PhotocraftApp>>, s: &str) {
    for ch in s.chars() {
        let key = if ch == ' ' { Some(Key::Space) } else { Key::from_name(&ch.to_ascii_uppercase().to_string()) };
        if let Some(key) = key {
            h.event(Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE });
        }
        h.event(Event::Text(ch.to_string()));
        h.run_steps(1);
        if let Some(key) = key {
            h.event(Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers: Modifiers::NONE });
        }
        h.run_steps(1);
    }
    h.run_steps(3);
}

/// The text being typed: the edited layer's on the flat canvas, the projection view's own field there.
fn typed(h: &Harness<'_, Box<PhotocraftApp>>, projection: bool) -> String {
    if projection {
        return h.ctx.data(|d| d.get_temp::<crate::live_projection_text::Typing>(crate::live_projection_text::typing_id(0))).map(|t| t.text).unwrap_or_default();
    }
    let app = h.state();
    let Some(edit) = app.ui.text_edit.as_ref() else { return "<no edit session>".into() };
    let st = app.session.active().unwrap();
    match st.doc.layer(photocraft_doc::LayerId(edit.layer)).map(|l| &l.content) {
        Some(photocraft_doc::LayerContent::Text(t)) => t.text.clone(),
        _ => "<no text layer>".into(),
    }
}

fn types_letters_and_spaces(projection: bool) {
    let mut h = app_harness(projection);
    let c = h.state().last_canvas_rect.center();
    click(&mut h, c);
    if !projection && h.state().ui.text_edit.is_none() {
        // The harness's click may not open a session on the flat canvas: open one on a new empty type layer.
        let ctx = h.ctx.clone();
        let app = h.state_mut();
        app.run("type.create", json!({"text": "q", "font": "Inter", "size": 18})).unwrap();
        crate::type_tool::edit_active(app, &ctx).unwrap();
        h.run_steps(3);
    }
    type_str(&mut h, "q");
    // Letters that are tool keys (B Brush, E Eraser, M Marquee, V Move, H Hand) and spaces.
    type_str(&mut h, "be mvh x");
    assert_eq!(h.state().ui.tool, Tool::Type, "typing must not switch tools");
    let text = typed(&h, projection);
    assert!(text.ends_with(if projection { "qbe mvh x" } else { "be mvh x" }), "typed text: {text:?}");
    if projection {
        // Ctrl/Cmd+Enter places the text on the panorama.
        h.event(Event::Key { key: Key::Enter, physical_key: Some(Key::Enter), pressed: true, repeat: false, modifiers: Modifiers::COMMAND });
        h.run_steps(1);
        h.event(Event::Key { key: Key::Enter, physical_key: Some(Key::Enter), pressed: false, repeat: false, modifiers: Modifiers::COMMAND });
        h.run_steps(3);
        assert!(!h.state().ui.status_error, "{}", h.state().ui.status);
        assert_eq!(h.state().session.journal.last().map(|j| j.0.as_str()), Some("layer.projectedRender"));
    }
}

#[test]
fn type_tool_takes_letters_and_spaces_on_the_flat_canvas() {
    types_letters_and_spaces(false);
}

#[test]
fn type_tool_takes_letters_and_spaces_in_live_projection() {
    types_letters_and_spaces(true);
}

/// Ed: "even the font change is not taking place". A family picked in the options bar while text is typed in the
/// projection view: the field keeps its text, the pick sets the Type defaults and the committed text uses it.
#[test]
fn a_font_picked_while_typing_in_live_projection_reaches_the_placed_text() {
    let mut h = app_harness(true);
    let c = h.state().last_canvas_rect.center();
    click(&mut h, c);
    type_str(&mut h, "hello");
    let field = |h: &Harness<'static, Box<PhotocraftApp>>| h.query_all_by_label("Font family").next().is_some();
    assert!(field(&h), "the options bar shows the family field");
    h.query_all_by_label("Font family").next().unwrap().click();
    h.run();
    h.event(Event::Key { key: Key::J, physical_key: Some(Key::J), pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.event(Event::Text("JetBrains".into()));
    h.run();
    assert_eq!(h.state().ui.tool, Tool::Type, "the search's keys ran no tool shortcut");
    h.key_press(Key::Enter);
    h.run();
    assert_eq!(h.state().ui.tool_options.type_font, "JetBrains Mono", "the pick set the Type defaults");
    assert_eq!(typed(&h, true), "hello", "the projected field kept its text");
    let p = crate::type_tool::projection_text_params(h.state(), 0.0, 0.0, "hello");
    assert_eq!(p["font"], json!("JetBrains Mono"), "the placed text uses the picked family: {p}");
}

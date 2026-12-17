//! The phone's notch and home bar (#974, docs/design/touch-pwa.md §1): with safe-area insets
//! set, every widget is laid out inside them.

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use fn_gui::app::GuiApp;
use fn_gui::frame::SafeArea;
use fn_sim::Nation;
use fn_tui::shell::Shell;

/// An iPhone held sideways with the notch on the left.
const NOTCH: SafeArea = SafeArea { top: 0.0, right: 47.0, bottom: 21.0, left: 47.0 };

#[test]
fn the_rail_action_bar_and_panel_stay_inside_the_insets() {
    let size = egui::vec2(844.0, 390.0);
    let shell = Shell::new_game(fn_tui::new_session(7, Nation::Earth), (120, 40), None);
    let mut app = GuiApp::with_shell(shell);
    app.frame_mut().controls.rail_on = true;
    app.frame_mut().safe = NOTCH;
    let mut h = Harness::builder()
        .with_size(size)
        .with_context_setup(fn_gui::setup)
        .build_ui(move |ui| app.show(ui));
    h.run_steps(3);
    let select = h.get_by_label("Select").rect();
    assert!(select.min.x >= NOTCH.left, "the rail clears the notch: {select:?}");
    let more = h.get_by_label("More").rect();
    assert!(more.max.y <= size.y - NOTCH.bottom, "the bar clears the home bar: {more:?}");
    let pause = h.get_by_label("Pause").rect();
    assert!(pause.max.x <= size.x - NOTCH.right, "the panel clears the right edge: {pause:?}");
}

/// The insets are drawn as the game's background and nothing is laid out in them: the title's
/// rows sit inside, centred on what is left.
#[test]
fn the_title_screen_stays_inside_the_insets() {
    let size = egui::vec2(844.0, 390.0);
    let mut app = GuiApp::with_shell(Shell::new_title((120, 40), None, 42));
    app.frame_mut().safe = SafeArea { left: 120.0, ..NOTCH };
    let mut h = Harness::builder()
        .with_size(size)
        .with_context_setup(fn_gui::setup)
        .build_ui(move |ui| app.show(ui));
    h.run_steps(3);
    let row = h.get_by_label("New game").rect();
    assert!(row.min.x >= 120.0, "{row:?}");
    let middle = (120.0 + size.x - NOTCH.right) / 2.0;
    assert!((row.center().x - middle).abs() < 2.0, "centred inside the insets: {row:?}");
}

/// The iPhone Duo's inner screen, sideways: its status bar is a band across the top and a column
/// down the right.
const DUO: SafeArea = SafeArea { top: 84.0, right: 85.0, bottom: 20.0, left: 0.0 };
const DUO_SIZE: egui::Vec2 = egui::vec2(958.0, 674.0);

/// Where `label` sits in a game on the Duo's screen, with `safe` as its insets.
fn duo_game_rect(safe: SafeArea, label: &str) -> egui::Rect {
    let shell = Shell::new_game(fn_tui::new_session(7, Nation::Earth), (120, 40), None);
    let mut app = GuiApp::with_shell(shell);
    app.frame_mut().controls.rail_on = true;
    app.frame_mut().safe = safe;
    let mut h = Harness::builder()
        .with_size(DUO_SIZE)
        .with_context_setup(fn_gui::setup)
        .build_ui(move |ui| app.show(ui));
    h.run_steps(3);
    h.get_by_label(label).rect()
}

/// On a tall screen the side column only holds the clock beside the top band, so the game keeps
/// clear of the band and runs to the right edge under it: the panel sits where it would with no
/// side inset at all.
#[test]
fn a_duo_screen_uses_the_side_column_under_the_top_band() {
    assert_eq!(DUO.for_screen(DUO_SIZE), SafeArea { right: 0.0, ..DUO });
    let select = duo_game_rect(DUO, "Select");
    assert!(select.min.y >= DUO.top, "the rail starts under the band: {select:?}");
    let pause = duo_game_rect(DUO, "Pause");
    assert!(pause.min.y >= DUO.top, "the panel starts under the band: {pause:?}");
    let unset = duo_game_rect(SafeArea { right: 0.0, ..DUO }, "Pause");
    assert_eq!(pause.max.x, unset.max.x, "the panel uses the side column");
    let more = duo_game_rect(DUO, "More");
    assert!(more.max.y <= DUO_SIZE.y - DUO.bottom, "the bar clears the home bar: {more:?}");
}

/// The title is centred on the whole width, not on what is left of the side column.
#[test]
fn a_duo_title_is_centred_on_the_whole_width() {
    let mut app = GuiApp::with_shell(Shell::new_title((120, 40), None, 42));
    app.frame_mut().safe = DUO;
    let mut h = Harness::builder()
        .with_size(DUO_SIZE)
        .with_context_setup(fn_gui::setup)
        .build_ui(move |ui| app.show(ui));
    h.run_steps(3);
    let row = h.get_by_label("New game").rect();
    assert!((row.center().x - DUO_SIZE.x / 2.0).abs() < 2.0, "{row:?}");
    assert!(row.min.y >= DUO.top, "{row:?}");
}

/// A phone held sideways keeps its side insets: the notch runs the whole height there.
#[test]
fn a_sideways_phone_keeps_its_side_insets() {
    let with_top = SafeArea { top: 20.0, ..NOTCH };
    assert_eq!(with_top.for_screen(egui::vec2(844.0, 390.0)), with_top);
    assert_eq!(NOTCH.for_screen(egui::vec2(1200.0, 800.0)), NOTCH, "no top band: nothing moves");
}

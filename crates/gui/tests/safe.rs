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

/// The iPhone Duo's inner screen, sideways: its status bar is a column down the right, with the
/// clock and signal at its top, and sometimes a band across the top as well.
const DUO: SafeArea = SafeArea { top: 0.0, right: 68.0, bottom: 20.0, left: 0.0 };
const DUO_BAND: SafeArea = SafeArea { top: 84.0, right: 85.0, bottom: 20.0, left: 0.0 };
/// The Duo's screen in points, and a larger window for the side panel's wide layout.
const DUO_SIZE: egui::Vec2 = egui::vec2(765.0, 538.0);
const WIDE_SIZE: egui::Vec2 = egui::vec2(1100.0, 700.0);

/// The game on a `size` screen with `safe` as its insets.
fn duo_game(safe: SafeArea, size: egui::Vec2) -> Harness<'static> {
    let shell = Shell::new_game(fn_tui::new_session(7, Nation::Earth), (120, 40), None);
    let mut app = GuiApp::with_shell(shell);
    app.frame_mut().controls.rail_on = true;
    app.frame_mut().safe = safe;
    let mut h = Harness::builder()
        .with_size(size)
        .with_context_setup(fn_gui::setup)
        .build_ui(move |ui| app.show(ui));
    h.run_steps(3);
    h
}

/// The status column's clock and signal block: the top right corner, as wide as the column.
fn block(safe: SafeArea, size: egui::Vec2) -> egui::Rect {
    let corners = safe.status_corners(egui::Rect::from_min_size(egui::Pos2::ZERO, size));
    assert_eq!(corners.len(), 1, "{corners:?}");
    corners[0]
}

/// On a tall screen the side column only holds the clock at its top, so the game runs to the
/// right edge, and what sits in the top right corner steps below the clock.
#[test]
fn a_duo_screen_uses_the_side_column_below_the_clock() {
    for (safe, size) in [(DUO, DUO_SIZE), (DUO_BAND, DUO_SIZE), (DUO, WIDE_SIZE)] {
        let kept = safe.for_screen(size);
        let corner = fn_gui::frame::CORNER_MARGIN;
        assert_eq!(kept.right, corner, "only the corner margin of the column");
        assert_eq!((kept.left, kept.top), (corner, safe.top.max(corner)));
        assert_eq!(kept.bottom, (safe.bottom / 2.0).max(corner));
        let clock = block(safe, size);
        assert!(clock.bottom() >= safe.top.max(80.0), "{clock:?}");
        let h = duo_game(safe, size);
        let pause = h.get_by_label("Pause").rect();
        assert!(!pause.intersects(clock), "{size:?}: Pause clears the clock: {pause:?}");
        // Across, it sits where it would with no column at all, less the corner margin.
        let open = duo_game(SafeArea { right: 0.0, ..safe }, size).get_by_label("Pause").rect();
        assert_eq!(pause.max.x, open.max.x - corner, "{size:?}: the column is used");
        let select = h.get_by_label("Select").rect();
        assert!(select.min.y >= safe.top, "the rail starts under any band: {select:?}");
        let more = h.get_by_label("More").rect();
        assert!(more.max.y <= size.y - kept.bottom, "the bar clears the home bar: {more:?}");
        assert!(more.max.x <= size.x - corner, "the bar keeps off the corner: {more:?}");
        assert!(select.min.x >= corner && select.min.y >= corner, "the rail too: {select:?}");
    }
}

/// The title is centred on the whole width, not on what is left of the side column.
#[test]
fn a_duo_title_is_centred_on_the_whole_width() {
    for safe in [DUO, DUO_BAND] {
        let mut app = GuiApp::with_shell(Shell::new_title((120, 40), None, 42));
        app.frame_mut().safe = safe;
        let mut h = Harness::builder()
            .with_size(DUO_SIZE)
            .with_context_setup(fn_gui::setup)
            .build_ui(move |ui| app.show(ui));
        h.run_steps(3);
        let row = h.get_by_label("New game").rect();
        assert!((row.center().x - DUO_SIZE.x / 2.0).abs() < 2.0, "{row:?}");
        assert!(row.min.y >= safe.top, "{row:?}");
    }
}

/// A phone held sideways keeps its side insets: the notch runs the whole height there.
#[test]
fn a_sideways_phone_keeps_its_side_insets() {
    let with_top = SafeArea { top: 20.0, ..NOTCH };
    assert_eq!(with_top.for_screen(egui::vec2(844.0, 390.0)), with_top);
    assert!(
        NOTCH
            .status_corners(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(844.0, 390.0)))
            .is_empty()
    );
}

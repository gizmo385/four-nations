//! The window's frame (#876): what is native and what is cells, and the layout of the native
//! part (docs/design/egui-frontend.md, "The window" and "Native and cell-painted surfaces").
//!
//! Each frame [`surface`] asks one question of the shell, with an exhaustive `match` over
//! [`Mode`], [`Screen`], [`Modal`] and [`Prompt`] (a new screen in the TUI fails to compile here
//! until someone says which it is), and [`Frame::show`] lays out the answer:
//!
//! - [`Surface::Native`]: the game as egui panels. A one-row hint bar along the bottom
//!   ([`crate::hints`]), the side panel on the right (300 points, resizable from 260 to 440) and
//!   the map in the middle ([`MapView`]) with the tool banner on its top edge. The side panel
//!   is native ([`crate::side`], inspector included).
//! - [`Surface::Page`]: a full screen as egui widgets in the page frame ([`crate::page`]): the
//!   whole window above the hint bar, the side panel and the map hidden. Build (#881), Research
//!   (#884), Abilities and Traders (#886), Saves (#885), the Nation roster and Endeavor (#887),
//!   the message log and the key help (#888): every full screen.
//! - [`Surface::Title`] and [`Surface::Embark`]: the title's steps and the embark screen, as
//!   egui widgets of their own ([`crate::title`], [`crate::embark`]) with the hint bar below.
//! - [`Surface::CellsFull`]: the whole terminal frame, at the window's size in cells.
//!
//! Over any of them goes at most one box ([`modal`], [`crate::boxes`]): the game menu, a confirm
//! box or embark's exit prompt, as an `egui::Modal` that dims the window and takes its clicks.
//!
//! The shell is always sized to the window in cells ([`Shell::resize`]), so a page's pagination
//! and a box's size match what the cell painter shows. Native surfaces draw no map cells at
//! all: the terminal's own map (10 000 glyphs in a game frame) is only drawn when the whole
//! frame is.

use web_time::Instant;

use eframe::egui::{
    self, Align2, Color32, FontFamily, FontId, Id, LayerId, Order, Rect, RichText, Ui, UiBuilder,
    vec2,
};
use fn_tui::color::Palette;
use fn_tui::layout::{MIN_HEIGHT, MIN_WIDTH};
use fn_tui::shell::{self, Mode, Shell};
use fn_tui::{banner, title};
use fn_ui::app::App;
use fn_ui::keyev::KeyEvent;
use fn_ui::notice::{NoticeAction, Notices};
use fn_ui::state::{BANNER_HEIGHT, Modal, Prompt, Screen, UiState};
use ratatui::buffer::Buffer;

use crate::boxes;
use crate::cells::{self, CellLayout, Metrics};
use crate::color::to_egui;
use crate::embark::{self, EmbarkView};
use crate::hints;
use crate::mapview::MapView;
use crate::notices;
use crate::screens;
use crate::side;

/// The side panel's width on a fresh window, and the range the user can drag it through.
pub const PANEL_DEFAULT: f32 = 300.0;
pub const PANEL_RANGE: (f32, f32) = (260.0, 440.0);

/// Which box [`modal`] puts over the surface, as an [`egui::Modal`] ([`crate::boxes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxKind {
    /// The game menu (`fn_tui::menu`).
    Menu,
    /// A confirm box (`fn_tui::ask`), for any [`Prompt`].
    Ask,
    /// Embark's exit prompt (`Shell::exit_prompt`).
    Exit,
}

/// Which native full screen a [`Surface::Page`] shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageKind {
    /// The Build picker (`fn_gui::screens::build`).
    Build,
    /// The message log (`fn_gui::screens::log`).
    Log,
    /// The key help and its legend (`fn_gui::screens::help`).
    Help,
    /// The tech tree (`fn_gui::screens::research`), and its CHOOSE A SCHOOL box.
    Research,
    /// The abilities list (`fn_gui::screens::abilities`).
    Abilities,
    /// The caravan's camp (`fn_gui::screens::traders`).
    Traders,
    /// The save slots and the name field (`fn_gui::screens::saves`).
    Saves,
    /// The Nation roster (`fn_gui::screens::nation`).
    Nation,
    /// The Endeavor screen (`fn_gui::screens::endeavor`).
    Endeavor,
}

/// What the shell shows now, as far as the window is concerned. A box over it is [`modal`]'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    /// The map, the side panel and the hint bar. The menu is this under its box.
    Native,
    /// The title screen's steps (`fn_gui::title`), natively.
    Title,
    Page(PageKind),
    /// The embark screen (`fn_gui::embark`): the survey and its report, natively.
    Embark,
    CellsFull,
}

/// Whether what `shell` shows is native, a native page, or cells over the whole window, under
/// whatever box [`modal`] puts over it.
pub fn surface(shell: &Shell) -> Surface {
    match &shell.mode {
        Mode::Title(_) => Surface::Title,
        Mode::Embark(_) => Surface::Embark,
        Mode::Game(app) => game_surface(&app.ui),
    }
}

fn game_surface(ui: &UiState) -> Surface {
    // The same order `fn_tui::draw::draw` takes: a screen covers a modal, a modal the map.
    match (ui.screen, ui.modal) {
        (Some(screen), _) => screen_surface(screen),
        (None, Some(modal)) => modal_surface(modal),
        (None, None) => Surface::Native,
    }
}

/// Every screen is cells until its own native painter lands (rows 5 to 13 of the order).
fn screen_surface(screen: Screen) -> Surface {
    match screen {
        Screen::Research => Surface::Page(PageKind::Research),
        Screen::Abilities => Surface::Page(PageKind::Abilities),
        Screen::Traders => Surface::Page(PageKind::Traders),
        Screen::Saves => Surface::Page(PageKind::Saves),
        Screen::Nation => Surface::Page(PageKind::Nation),
        Screen::Endeavor => Surface::Page(PageKind::Endeavor),
        Screen::Log => Surface::Page(PageKind::Log),
        Screen::Help => Surface::Page(PageKind::Help),
        // The Airship screen (#763) is drawn in cells, as the terminal does, until it has a
        // native painter.
        Screen::Airship => Surface::CellsFull,
        // The Split screen is drawn in cells, as the terminal does, until it has a native
        // painter.
        Screen::Split | Screen::Planner | Screen::Good | Screen::Building => Surface::CellsFull,
    }
}

fn modal_surface(modal: Modal) -> Surface {
    match modal {
        // The Build picker is a full screen (`fn_tui::build`, #652), native since #881.
        Modal::Build => Surface::Page(PageKind::Build),
        // The menu is a box over the map, which stays as it is under it.
        Modal::Menu => Surface::Native,
        // The LOST TEACHING box (#743): the terminal's frame until it has a native painter.
        Modal::Teaching => Surface::CellsFull,
    }
}

/// The box (#879) that is open over whatever [`surface`] says, if any: embark's exit prompt, a
/// confirm box for the open [`Prompt`] (over the page or the screen it was asked from, or over
/// the map, the menu behind it hidden as the TUI hides it), or the game menu.
pub fn modal(shell: &Shell) -> Option<BoxKind> {
    if shell.exit_prompt {
        return Some(BoxKind::Exit);
    }
    let Mode::Game(app) = &shell.mode else { return None };
    if let Some(prompt) = &app.ui.prompt {
        return Some(prompt_box(prompt));
    }
    match app.ui.modal {
        // A screen covers the menu, as it does in the TUI.
        Some(Modal::Menu) if app.ui.screen.is_none() => Some(BoxKind::Menu),
        Some(Modal::Menu | Modal::Build | Modal::Teaching) | None => None,
    }
}

fn prompt_box(prompt: &Prompt) -> BoxKind {
    match prompt {
        Prompt::Quit
        | Prompt::NewMap
        | Prompt::Nation(_)
        | Prompt::QuickLoad
        | Prompt::LoadSave(_)
        | Prompt::SaveOver(_) => BoxKind::Ask,
    }
}

/// The last frame's costs, in milliseconds, for the F12 overlay.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timings {
    /// The shell's advance (the sim).
    pub sim: f32,
    /// Building and painting the cells: the whole frame, the panel's slot or the box.
    pub cells: f32,
    /// The map widget's paint.
    pub map: f32,
    /// The whole frame, from the keys to the last widget.
    pub frame: f32,
}

/// The window's own state between frames: the map widget's camera, the dev overlay.
#[derive(Default)]
pub struct Frame {
    map: Option<MapView>,
    /// The embark screen's view of the survey.
    pub embark: EmbarkView,
    /// The shell's size in cells, as last given to [`Shell::resize`].
    size: (u16, u16),
    /// The map widget's first cell height (`FN_GUI_CELL`), for screenshots of a zoom level.
    pub first_cell: Option<f32>,
    /// F12: the dev timing overlay.
    pub overlay: bool,
    pub timings: Timings,
    /// What was shown last frame.
    pub surface: Option<Surface>,
    /// The box over it last frame.
    pub modal: Option<BoxKind>,
    /// The hint bar's text last frame (for tests and the web page's `data-` attributes).
    pub hint_text: String,
    /// The keys the window's own widgets (the side panel's clicks) stand for, not yet given to
    /// the shell ([`Frame::take_keys`]).
    keys: Vec<KeyEvent>,
    /// The touch controls' state (#978): the rail's switch, the More sheet.
    pub controls: crate::controls::Controls,
    /// The screen's notch and home-bar insets (#974), in points: everything is laid out inside
    /// them. Zero on the desktop.
    pub safe: SafeArea,
    /// Watching, not playing (#996): a replay drives the shell, so the window only looks. The map
    /// zooms, pans and shows tooltips ([`MapView::read_only`]). The side panel, pages and boxes
    /// still take clicks, and their keys still leave [`Frame::take_keys`], but they are the
    /// watcher's to give to free look (`fn_tui::watch::Watcher::free_look_key`), never the game.
    /// A notice's close button only hides it from this window, and its
    /// other buttons wait in [`Frame::take_view_actions`].
    pub watch_only: bool,
    /// The notices a watcher closed, by id, and every one up to `dismissed_through` ("Dismiss
    /// all"). The agent's notices are part of what is replayed (its `Enter` answers the top
    /// one), so watching hides them instead of taking them down.
    dismissed: Vec<u64>,
    dismissed_through: u64,
    /// The notice and toast buttons a watcher clicked, not yet carried out.
    view_actions: Vec<NoticeAction>,
    /// Outlines a replay draws over the map this frame (the agent's attention, #997); see
    /// [`MapView::outlines`].
    pub outlines: Vec<crate::mapview::Outline>,
}

/// The insets a phone keeps clear of widgets (the CSS `safe-area-inset-*`), in points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SafeArea {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

/// The tallest screen, in points, whose side insets run its whole height: a phone held sideways,
/// where the notch or the island sits down one side from top to bottom.
pub const SIDE_NOTCH_MAX_HEIGHT: f32 = 500.0;

/// How tall the clock and signal block at the top of a side status column is, as a multiple of
/// the column's width (the iPhone Duo's: about 80 points under a column about 68 wide).
pub const STATUS_BLOCK_ASPECT: f32 = 1.3;

/// How much of the home indicator's inset a screen with a status column keeps clear
/// ([`SafeArea::for_screen`]).
pub const HOME_BAR_SHARE: f32 = 0.5;

/// What a screen with a status column keeps clear along every edge, in points, for its rounded
/// corners: with no inset to keep them off it, widgets at an edge were cut off where it curves
/// (the title's hint badge, the rail's first button). 16 clears a corner radius up to about 55.
pub const CORNER_MARGIN: f32 = 16.0;

/// Where [`SafeArea::status_corners`] are kept for the frame's widgets to read.
fn corners_id() -> Id {
    Id::unique("fn_gui status corners")
}

impl SafeArea {
    /// Whether the side insets are a status column (the iPhone Duo's status bar, down one side
    /// of a taller screen) rather than a notch running the side's whole height (a phone held
    /// sideways, 500 points tall or less).
    fn side_column(self, size: egui::Vec2) -> bool {
        size.y > SIDE_NOTCH_MAX_HEIGHT && (self.left > 0.0 || self.right > 0.0)
    }

    /// The insets the layout keeps clear of on a screen of `size` points.
    ///
    /// A status column only has anything at its top: the clock and the signal. So the game
    /// runs to both side edges, and the few widgets at the screen's top corners step around
    /// that block ([`SafeArea::status_corners`]), rather than the whole column going unused.
    ///
    /// On such a screen the bottom inset is only the home indicator's line, under the middle:
    /// the bottom bar keeps [`HOME_BAR_SHARE`] of it clear, so it sits low and the screen's
    /// bottom edge isn't a second empty bar under it. Every edge keeps [`CORNER_MARGIN`] for the
    /// screen's rounded corners.
    pub fn for_screen(self, size: egui::Vec2) -> Self {
        if self.side_column(size) {
            Self {
                left: CORNER_MARGIN,
                right: CORNER_MARGIN,
                top: self.top.max(CORNER_MARGIN),
                bottom: (self.bottom * HOME_BAR_SHARE).max(CORNER_MARGIN),
            }
        } else {
            self
        }
    }

    /// The clock and signal block at the top of each status column on `screen`, which
    /// [`SafeArea::for_screen`] no longer keeps clear: as wide as the inset, and
    /// [`STATUS_BLOCK_ASPECT`] times that tall (or the top inset, if that is taller).
    pub fn status_corners(self, screen: egui::Rect) -> Vec<egui::Rect> {
        if !self.side_column(screen.size()) {
            return Vec::new();
        }
        let block = |inset: f32| vec2(inset, (inset * STATUS_BLOCK_ASPECT).max(self.top));
        let mut corners = Vec::new();
        if self.left > 0.0 {
            corners.push(egui::Rect::from_min_size(screen.left_top(), block(self.left)));
        }
        if self.right > 0.0 {
            let size = block(self.right);
            corners.push(egui::Rect::from_min_size(screen.right_top() - vec2(size.x, 0.0), size));
        }
        corners
    }
}

/// The status blocks this frame steps around ([`SafeArea::status_corners`]); none on a screen
/// without a status column.
pub fn status_corners(ctx: &egui::Context) -> Vec<Rect> {
    ctx.data(|d| d.get_temp::<Vec<Rect>>(corners_id())).unwrap_or_default()
}

/// How far down something whose top edge spans `x` at height `top` must move to clear the status
/// blocks: 0 where it doesn't meet one.
pub fn status_drop(ctx: &egui::Context, x: egui::Rangef, top: f32) -> f32 {
    status_corners(ctx)
        .iter()
        .filter(|c| c.x_range().intersects(x) && c.top() <= top && top < c.bottom())
        .map(|c| c.bottom() - top)
        .fold(0.0, f32::max)
}

/// A panel frame's inner margin that starts its contents below a status block.
fn below_status(drop: f32) -> egui::Margin {
    egui::Margin { top: drop.ceil().min(f32::from(i8::MAX)) as i8, ..egui::Margin::ZERO }
}

/// How far down the contents of a panel at the window's `side` edge (`-1.0` left, `1.0` right)
/// must start to clear a status block.
fn edge_drop(ctx: &egui::Context, window: Rect, side: f32) -> f32 {
    let x = if side < 0.0 { window.left() } else { window.right() - 1.0 };
    status_drop(ctx, egui::Rangef::new(x, x + 1.0), window.top())
}

/// How far left `rect` must move to clear a status block on the right: 0 where it doesn't meet
/// one.
pub fn status_shift_left(ctx: &egui::Context, rect: Rect) -> f32 {
    status_corners(ctx)
        .iter()
        .filter(|c| c.intersects(rect))
        .map(|c| rect.right() - c.left())
        .fold(0.0, f32::max)
}

impl SafeArea {
    /// `rect` less the insets.
    pub fn inside(&self, rect: egui::Rect) -> egui::Rect {
        egui::Rect::from_min_max(
            rect.min + vec2(self.left, self.top),
            rect.max - vec2(self.right, self.bottom),
        )
    }
}

impl Frame {
    /// A frame for watching a replay ([`Frame::watch_only`]).
    pub fn watching() -> Self {
        Self { watch_only: true, ..Self::default() }
    }

    /// Where the map widget looks, once a game has shown it.
    pub fn camera(&self) -> Option<&crate::camera::Camera> {
        self.map.as_ref().map(|m| &m.camera)
    }

    /// The shell's size in cells as of the last frame: the window's.
    pub fn size(&self) -> (u16, u16) {
        self.size
    }

    /// The keys this frame's clicks stand for, oldest first, for the shell to take as typed.
    pub fn take_keys(&mut self) -> Vec<KeyEvent> {
        std::mem::take(&mut self.keys)
    }

    /// The notice and toast buttons clicked while watching, oldest first ([`Frame::watch_only`]),
    /// for the replay to carry out in free look.
    pub fn take_view_actions(&mut self) -> Vec<NoticeAction> {
        std::mem::take(&mut self.view_actions)
    }

    /// Lays out one frame of `shell` into `root`, the window's root [`Ui`].
    pub fn show(&mut self, root: &mut Ui, shell: &mut Shell, palette: &Palette) {
        self.show_safe(root, shell, palette);
    }

    /// A notice or toast button: carried out on `app`, or kept for the replay while watching.
    fn notice_action(&mut self, app: &mut App, action: NoticeAction) {
        if self.watch_only {
            self.view_actions.push(action);
        } else {
            app.do_notice_action(action);
        }
    }

    /// `notices` less the ones this watcher closed.
    fn watched_notices(&self, notices: &Notices) -> Notices {
        let mut shown = notices.clone();
        shown.dismiss_through(self.dismissed_through);
        for &id in &self.dismissed {
            shown.dismiss(id);
        }
        shown
    }

    /// A watcher's clicks on the notices it was shown, whose newest was `newest`.
    fn watch_notice_clicks(&mut self, clicks: &[notices::Click], newest: Option<u64>) {
        for click in clicks {
            match *click {
                notices::Click::Dismiss(id) => self.dismissed.push(id),
                notices::Click::DismissAll => {
                    self.dismissed_through = newest.unwrap_or(0).max(self.dismissed_through);
                    let through = self.dismissed_through;
                    self.dismissed.retain(|&id| id > through);
                }
                notices::Click::Act(id, action) => {
                    self.view_actions.push(action);
                    self.dismissed.push(id);
                }
            }
        }
    }

    fn show_safe(&mut self, root: &mut Ui, shell: &mut Shell, palette: &Palette) {
        let corners = self.safe.status_corners(root.max_rect());
        root.ctx().data_mut(|d| d.insert_temp(corners_id(), corners));
        if self.safe == SafeArea::default() {
            return self.show_inside(root, shell, palette);
        }
        // The insets show the game's background, as the TUI's does around the frame.
        let fill = to_egui(palette.token(palette.theme.panel), Color32::BLACK);
        let whole = root.max_rect();
        root.painter().rect_filled(whole, 0.0, fill);
        let inner = self.safe.for_screen(whole.size()).inside(whole);
        root.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
            ui.set_clip_rect(inner);
            self.show_inside(ui, shell, palette);
        });
    }

    fn show_inside(&mut self, root: &mut Ui, shell: &mut Shell, palette: &Palette) {
        let touch = self.controls.force_touch || crate::controls::touch_device(root.ctx());
        crate::controls::set_touch_rows(root.ctx(), touch);
        crate::controls::fit_for_touch(root, touch);
        let metrics = Metrics::new(root.ctx());
        let window = root.available_rect_before_wrap();
        // A screen drawn in cells has no buttons of its own: on touch a bar of its keys sits
        // under it ([`Frame::show_cells`]), so the cells get the rest.
        let keys_bar = if touch && matches!(surface(shell), Surface::CellsFull) {
            crate::controls::bar_height(root.ctx())
        } else {
            0.0
        };
        let (cols, rows) = metrics.grid_in(window.size() - vec2(0.0, keys_bar));
        let (cols, rows) = (cols.max(MIN_WIDTH), rows.max(MIN_HEIGHT));
        if self.size != (cols, rows) {
            shell.resize(cols, rows);
            self.size = (cols, rows);
        }
        let surface = surface(shell);
        let modal = modal(shell);
        self.surface = Some(surface);
        self.modal = modal;
        match (&mut shell.mode, surface) {
            (Mode::Game(app), Surface::Native) => {
                let live = modal.is_none();
                self.show_native(root, app, live, palette, &metrics, (cols, rows));
            }
            (Mode::Title(_), Surface::Title) => {
                self.map = None;
                self.show_title(root, shell, palette, &metrics, cols);
            }
            (Mode::Game(app), Surface::Page(kind)) => {
                self.show_page(root, app, kind, palette, &metrics, cols);
            }
            (Mode::Embark(_), Surface::Embark) => {
                self.map = None;
                self.show_embark(root, shell, palette, &metrics, cols);
            }
            _ => {
                self.map = None;
                self.show_cells(root, shell, palette, &metrics, (cols, rows));
            }
        }
        if let Some(kind) = modal {
            let clicks = boxes::show(root.ctx(), shell, kind, palette, &metrics);
            self.keys.extend(clicks);
        }
        if self.overlay {
            self.show_overlay(root, window, surface, &metrics);
        }
    }

    /// The whole terminal frame, as the terminal would show it.
    fn show_cells(
        &mut self,
        root: &mut Ui,
        shell: &mut Shell,
        palette: &Palette,
        metrics: &Metrics,
        (cols, rows): (u16, u16),
    ) {
        self.hint_text.clear();
        if crate::controls::touch_rows(root.ctx()) {
            let mut keys = Vec::new();
            egui::Panel::bottom("cells-keys")
                .exact_size(crate::controls::bar_height(root.ctx()))
                .resizable(false)
                .frame(egui::Frame::NONE.fill(Color32::BLACK))
                .show(root, |ui| keys = crate::controls::cells_keys(ui, palette));
            self.keys.extend(keys);
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(
            root,
            |ui| {
                let avail = ui.available_rect_before_wrap();
                let started = Instant::now();
                let mut buf = Buffer::empty(ratatui::layout::Rect::new(0, 0, cols, rows));
                shell::draw_under_boxes(shell, palette, &mut buf);
                let layout = CellLayout::new(&buf);
                cells::paint(&ui.painter_at(avail), avail.min, metrics, &layout);
                cells::expose(ui, avail.min, metrics, &layout, buf.area);
                self.timings.cells = started.elapsed().as_secs_f32() * 1000.0;
            },
        );
    }

    /// Shows `bar`, the one row along the window's bottom, under whatever else is shown.
    fn show_bar(&mut self, root: &mut Ui, bar: &hints::Bar, metrics: &Metrics) {
        self.hint_text = bar.text();
        egui::Panel::bottom("hints")
            .exact_size(metrics.cell.y)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(bar.fill))
            .show(root, |ui| hints::show(ui, bar, &metrics.font));
    }

    /// The native title screen (#880): its step, and the hint bar with the step's keys. The
    /// clicks come back as keys, queued for the shell like the side panel's ([`Frame::take_keys`]).
    fn show_title(
        &mut self,
        root: &mut Ui,
        shell: &mut Shell,
        palette: &Palette,
        metrics: &Metrics,
        cols: u16,
    ) {
        let Mode::Title(screen) = &shell.mode else { return };
        let bar = hints::title_bar(title::hint_mode(&screen.page), palette, cols);
        self.show_bar(root, &bar, metrics);
        let mut keys = Vec::new();
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
            keys = crate::title::show(ui, screen, shell.defs(), palette);
        });
        self.keys.extend(keys);
    }

    /// A native full screen: the page frame over the whole window above the hint bar. No side
    /// panel and no map; the map's camera is kept for when the screen closes.
    fn show_page(
        &mut self,
        root: &mut Ui,
        app: &App,
        kind: PageKind,
        palette: &Palette,
        metrics: &Metrics,
        cols: u16,
    ) {
        if !self.watch_only {
            self.show_bar(root, &hints::bar(app, palette, cols), metrics);
        }
        let started = Instant::now();
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
            let clicks = match kind {
                PageKind::Build => screens::build::show(ui, app, palette, metrics),
                PageKind::Research => screens::research::show(ui, app, palette, metrics),
                PageKind::Abilities => screens::abilities::show(ui, app, palette, metrics),
                PageKind::Traders => screens::traders::show(ui, app, palette, metrics),
                PageKind::Saves => screens::saves::show(ui, app, palette, metrics),
                PageKind::Nation => screens::nation::show(ui, app, palette, metrics),
                PageKind::Endeavor => screens::endeavor::show(ui, app, palette, metrics),
                PageKind::Log => screens::log::show(ui, app, palette, metrics),
                PageKind::Help => screens::help::show(ui, app, palette, metrics),
            };
            self.keys.extend(clicks);
        });
        self.timings.cells = started.elapsed().as_secs_f32() * 1000.0;
    }

    /// The native embark screen (#883): the hint bar, the site report as the side panel and the
    /// survey in the middle, with the settle question or the key help over it. The clicks come
    /// back as keys, queued for the shell like the title's ([`Frame::take_keys`]).
    fn show_embark(
        &mut self,
        root: &mut Ui,
        shell: &mut Shell,
        palette: &Palette,
        metrics: &Metrics,
        cols: u16,
    ) {
        let Mode::Embark(screen) = &shell.mode else { return };
        let defs = shell.defs();
        let bar =
            hints::embark_bar(fn_tui::embark::hint_mode(screen), &screen.status, palette, cols);
        self.show_bar(root, &bar, metrics);

        // The question and the help take every key: the map and the panel show but press none.
        let live = !screen.asking() && !screen.helping() && !shell.exit_prompt;
        let panel_fill = to_egui(palette.token(palette.theme.panel), Color32::BLACK);
        let mut keys = Vec::new();
        let drop = edge_drop(root.ctx(), root.available_rect_before_wrap(), 1.0);
        egui::Panel::right("side")
            .default_size(PANEL_DEFAULT)
            .size_range(PANEL_RANGE.0..=PANEL_RANGE.1)
            .resizable(true)
            .frame(egui::Frame::NONE.fill(panel_fill).inner_margin(below_status(drop)))
            .show(root, |ui| {
                keys.extend(embark::side(ui, screen, defs, palette, metrics, live));
            });
        let view = &mut self.embark;
        let mut map_ms = 0.0;
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
            let rect = ui.available_rect_before_wrap();
            let started = Instant::now();
            keys.extend(embark::map(ui, view, rect, screen, defs, palette, live));
            map_ms = started.elapsed().as_secs_f32() * 1000.0;
        });
        self.timings.map = map_ms;
        keys.extend(embark::overlay(root.ctx(), screen, palette, metrics));
        self.keys.extend(keys);
    }

    /// The native game: hint bar, side panel, map and banner. `live` is whether the window takes
    /// the side panel's clicks: not with a box over it.
    fn show_native(
        &mut self,
        root: &mut Ui,
        app: &mut App,
        live: bool,
        palette: &Palette,
        metrics: &Metrics,
        (cols, _rows): (u16, u16),
    ) {
        let fill = |rgb| to_egui(palette.token(rgb), Color32::BLACK);
        let panel_fill = fill(palette.theme.panel);
        let ch = metrics.cell.y;

        // Without the touch controls the hint bar goes first, so the panel beside the map stops
        // above it, as the TUI's status line runs under both. With them (#978) the rail and the
        // panel run the window's height, and the action bar (the mode's keys as buttons) sits
        // under the map alone.
        let window = root.available_rect_before_wrap();
        let touch = crate::controls::touch_device(root.ctx());
        // Watching (#997) shows neither: the replay's own controls and strip take their place.
        let rail = !self.watch_only && crate::controls::rail_shown(root.ctx(), &self.controls);
        let bar = hints::bar(app, palette, cols);
        if rail {
            let wide = crate::controls::wide(window);
            let width =
                if wide { crate::controls::RAIL_WIDE } else { crate::controls::RAIL_NARROW };
            let mut keys = Vec::new();
            let drop = edge_drop(root.ctx(), window, -1.0);
            egui::Panel::left("rail")
                .exact_size(width)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(panel_fill).inner_margin(below_status(drop)))
                .show(root, |ui| {
                    keys = crate::controls::rail(ui, app, palette, wide, live);
                });
            self.keys.extend(keys);
        } else if !self.watch_only {
            self.show_bar(root, &bar, metrics);
        }

        // The native side panel (#877). Its clicks come back as keys, which the window feeds
        // the shell; with a box open it shows but takes none. In a compact window (#979) it is
        // a drawer over the map instead, drawn after the map below.
        let compact = !crate::controls::wide(window);
        if !compact {
            self.controls.drawer_open = false;
            let mut clicks = Vec::new();
            let mut actions = Vec::new();
            let drop = edge_drop(root.ctx(), window, 1.0);
            egui::Panel::right("side")
                .default_size(PANEL_DEFAULT)
                .size_range(PANEL_RANGE.0..=PANEL_RANGE.1)
                .resizable(true)
                .frame(egui::Frame::NONE.fill(panel_fill).inner_margin(below_status(drop)))
                .show(root, |ui| {
                    clicks = side::show(ui, app, palette, metrics, live, &mut actions);
                });
            self.keys.extend(clicks);
            // A toast's button (#945) is carried out at once, as a notice's is below.
            for action in actions.into_iter().filter(|_| live) {
                self.notice_action(app, action);
            }
        }

        if rail {
            self.hint_text = bar.text();
            let mut keys = Vec::new();
            let controls = &mut self.controls;
            egui::Panel::bottom("hints")
                .exact_size(crate::controls::bar_height(root.ctx()))
                .resizable(false)
                .show_separator_line(false)
                .frame(egui::Frame::NONE.fill(panel_fill))
                .show(root, |ui| {
                    keys = crate::controls::action_bar(ui, app, &bar, palette, live, controls);
                });
            self.keys.extend(keys);
        }
        let more_keys =
            crate::controls::more_sheet(root.ctx(), app, palette, &mut self.controls, touch);
        self.keys.extend(more_keys);

        let mut central = Rect::NOTHING;
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
            let avail = ui.available_rect_before_wrap();
            central = avail;
            // The banner's strip is reserved whenever a tool is active, so the map does not
            // jump when a box opens over it; the menu hides the banner itself.
            let top = if app.ui.banner() { BANNER_HEIGHT as f32 * ch } else { 0.0 };
            let map_rect = Rect::from_min_max(avail.min + vec2(0.0, top), avail.max);
            if top > 0.0 {
                let strip = Rect::from_min_max(avail.min, avail.min + vec2(avail.width(), top));
                if app.ui.modal.is_none() {
                    show_banner(ui, strip, app, palette, &metrics.font);
                } else {
                    ui.painter().rect_filled(strip, 0.0, Color32::from_rgb(8, 8, 12));
                }
            }
            let first_cell = self.first_cell.take();
            let view = self.map.get_or_insert_with(|| MapView::new(app));
            view.read_only = self.watch_only;
            view.outlines.clone_from(&self.outlines);
            if let Some(cell) = first_cell {
                view.camera.cell = cell;
            }
            view.show(ui, map_rect, app, palette);
            self.timings.map = view.last_paint_ms;
            // In a compact window the time controls float at the map's top right while the
            // drawer is closed, and More with them; otherwise More has its corner when the rail
            // (and its bar) is off.
            // What sits in the map's top corners steps below a status block there.
            let ctx = ui.ctx().clone();
            let top_right = Rect::from_min_max(
                map_rect.min
                    + vec2(
                        0.0,
                        status_drop(
                            &ctx,
                            (map_rect.right() - 1.0..=map_rect.right()).into(),
                            map_rect.top(),
                        ),
                    ),
                map_rect.max,
            );
            let top_left = Rect::from_min_max(
                map_rect.min
                    + vec2(
                        0.0,
                        status_drop(
                            &ctx,
                            (map_rect.left()..=map_rect.left() + 1.0).into(),
                            map_rect.top(),
                        ),
                    ),
                map_rect.max,
            );
            let mut notices_at = top_right;
            if self.watch_only {
                // A replay has its own pace controls; the game's would only look like them.
            } else if compact && !self.controls.drawer_open {
                let keys = crate::controls::float_time(
                    ui.ctx(),
                    top_right,
                    app,
                    palette,
                    live,
                    rail,
                    &mut self.controls,
                );
                self.keys.extend(keys);
                notices_at.min.y += crate::controls::float_height(ui.ctx()) + 6.0;
                // Clear of the drawer's tab on the right edge, which a notice used to cover.
                notices_at.max.x -= crate::controls::drawer_tab_width(ui.ctx());
            } else if compact && self.controls.drawer_open {
                // Beside the open drawer, not over it.
                notices_at.max.x -= PANEL_DEFAULT.min(map_rect.width() * 0.75);
                if !rail && live {
                    crate::controls::corner_more(ui.ctx(), top_left, palette, &mut self.controls);
                }
            } else if !rail && live {
                crate::controls::corner_more(ui.ctx(), top_left, palette, &mut self.controls);
            }
            // The corner notices (#945), over the map's top right.
            let watched;
            let shown = if self.watch_only {
                watched = self.watched_notices(app.ui.alerts.notices());
                &watched
            } else {
                app.ui.alerts.notices()
            };
            let newest = shown.newest_id();
            let notice_clicks = notices::show(ui.ctx(), notices_at, shown, palette, metrics, live);
            if self.watch_only {
                self.watch_notice_clicks(&notice_clicks, newest);
            } else if live {
                notices::apply(app, &notice_clicks);
            }
        });
        if compact {
            if self.controls.drawer_open {
                self.show_drawer(root.ctx(), central, app, live, palette, metrics);
            } else {
                let alerts = app.ui.alerts.open().len();
                crate::controls::drawer_tab(
                    root.ctx(),
                    central,
                    palette,
                    alerts,
                    &mut self.controls,
                );
            }
        }
    }

    /// The side panel as a drawer over the right of `over` (#979, board 2): a tap on the map
    /// beside it closes it and does nothing else, as does its chevron. The game keeps running.
    fn show_drawer(
        &mut self,
        ctx: &egui::Context,
        over: Rect,
        app: &mut App,
        live: bool,
        palette: &Palette,
        metrics: &Metrics,
    ) {
        let panel_fill = to_egui(palette.token(palette.theme.panel), Color32::BLACK);
        let edge = to_egui(palette.token(palette.theme.accent_soft), Color32::GRAY);
        let width = PANEL_DEFAULT.min(over.width() * 0.75);
        let drawer = Rect::from_min_max(egui::pos2(over.right() - width, over.top()), over.max);
        let beside = Rect::from_min_max(over.min, egui::pos2(drawer.left(), over.bottom()));
        let mut clicks = Vec::new();
        let mut actions = Vec::new();
        let mut close = false;
        egui::Area::new(Id::unique("fn_gui drawer")).fixed_pos(over.min).order(Order::Middle).show(
            ctx,
            |ui| {
                ui.set_min_size(over.size());
                // The map beside the drawer, dimmed: a tap or the start of a drag there is the
                // drawer's, so it never reaches the map as a click or a pan.
                let scrim =
                    ui.interact(beside, ui.scope_id().with("scrim"), egui::Sense::click_and_drag());
                ui.painter().rect_filled(beside, 0.0, Color32::from_black_alpha(60));
                if live && (scrim.clicked() || scrim.drag_started()) {
                    close = true;
                }
                ui.painter().rect_filled(drawer, 0.0, panel_fill);
                ui.painter().vline(drawer.left(), drawer.y_range(), egui::Stroke::new(1.0, edge));
                // Its contents start below a status block over its top.
                let drop = status_drop(ui.ctx(), drawer.x_range(), drawer.top());
                let drawer = Rect::from_min_max(drawer.min + vec2(0.0, drop), drawer.max);
                if crate::controls::drawer_close(ui, palette, drawer.min) {
                    close = true;
                }
                let header = crate::controls::drawer_header(ui.ctx());
                let body = Rect::from_min_max(drawer.min + vec2(0.0, header), drawer.max);
                ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
                    ui.set_clip_rect(body);
                    clicks = side::show(ui, app, palette, metrics, live, &mut actions);
                });
            },
        );
        self.keys.extend(clicks);
        for action in actions.into_iter().filter(|_| live) {
            self.notice_action(app, action);
        }
        if close {
            self.controls.drawer_open = false;
        }
    }

    fn show_overlay(&self, root: &Ui, window: Rect, surface: Surface, metrics: &Metrics) {
        let t = self.timings;
        let cell = self.map.as_ref().map_or(0.0, |m| m.camera.cell);
        let note = format!(
            "{surface:?}  cell {cell:.0}px  map {:.1} ms  cells {:.1} ms  sim {:.1} ms  \
             frame {:.1} ms  ({}x{} cells)",
            t.map, t.cells, t.sim, t.frame, self.size.0, self.size.1
        );
        let painter = root.ctx().layer_painter(LayerId::new(Order::Tooltip, Id::unique("timing")));
        let font = FontId::new(12.0, FontFamily::Monospace);
        let at = window.left_bottom() + vec2(6.0, -metrics.cell.y - 4.0);
        let galley = painter.layout_no_wrap(note.clone(), font.clone(), Color32::from_gray(255));
        painter.rect_filled(
            Rect::from_min_size(at - vec2(0.0, galley.size().y), galley.size()).expand(3.0),
            2.0,
            Color32::from_black_alpha(190),
        );
        painter.text(at, Align2::LEFT_BOTTOM, note, font, Color32::from_gray(255));
    }
}

/// The active tool's banner across the top of the map: `━ HARVEST ━ Enter: set a corner · Esc:
/// leave`, in the same tint as the hint bar's badge.
fn show_banner(ui: &mut Ui, strip: Rect, app: &App, palette: &Palette, font: &FontId) {
    let Some(tint) = banner::tint(&app.ui) else { return };
    let style = palette.banner_style(tint);
    let fg = style.fg.map_or(Color32::WHITE, |c| to_egui(c, Color32::WHITE));
    let bg = style.bg.map_or(Color32::BLACK, |c| to_egui(c, Color32::BLACK));
    ui.painter().rect_filled(strip, 0.0, bg);
    let text = format!(
        "━ {} ━ {}",
        banner::badge(&app.session, &app.ui),
        banner::segments(&app.session, &app.ui).join("  ·  ")
    );
    ui.scope_builder(UiBuilder::new().max_rect(strip.shrink2(vec2(font.size * 0.5, 0.0))), |ui| {
        ui.add(
            egui::Label::new(RichText::new(text).font(font.clone()).color(fg).strong())
                .selectable(false)
                .truncate(),
        );
    });
}

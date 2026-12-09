//! What the player is looking at: the cursor, the part of the map in view and the modal state.
//! Nothing here touches the terminal, so the render and input tests drive it directly.

use crate::alerts::Category;
use crate::build::Placement;
use crate::msglog::LineKey;
use crate::saves::Slot;
use crate::{Alerts, Session, Tool};
use fn_sim::building::BuildingId;
use fn_sim::world::{Unit, UnitId};
use fn_sim::{Nation, Pos};

use crate::layout;

/// How close (in tiles) the cursor may come to the edge of the view before the view scrolls.
pub const SCROLL_MARGIN: i32 = 3;

/// How tall the active tool banner is, in rows of the map area (#307): the top row, while any
/// tool other than `Select` is active.
pub const BANNER_HEIGHT: i32 = 1;

/// A question that can lose progress. It is asked in a centred box (`crate::ask`) that takes the
/// keys until it is answered (#655).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// The game menu's Quit….
    Quit,
    /// The game menu's New map…: the next seed, the same nation.
    NewMap,
    /// The game menu's Switch nation… list: the same map, played as this nation.
    Nation(Nation),
    /// `F9`: the quicksave replaces the game.
    QuickLoad,
    /// `Enter` in the saves screen: loads the named slot in place of the game.
    LoadSave(String),
    /// `S` in the saves screen: writes over the named slot.
    SaveOver(String),
}

/// A full screen (`crate::page`, #652): it covers the map and the side panel, every row above the
/// status line, and closes on `Esc` or on the key that opened it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Log,
    Help,
    /// `G`: the end game's progress (#242, `docs/design/endgame.md`, "Showing progress"), a
    /// page of rows that scroll like the log and the help (`endeavor.rs`).
    Endeavor,
    /// `T`: the tech tree. It moves a card cursor ([`UiState::tech`]) and does not scroll.
    Research,
    /// `F6`: the save slots. It moves a highlight ([`UiState::save_cursor`]) over
    /// [`UiState::save_slots`] and does not scroll.
    Saves,
    /// `N`: every settler grouped by activity, every store and the nation's traits (today's
    /// panel's own Modifiers, moved here, #308, docs/design/side-panel.md "The Nation screen").
    /// It moves a pointer ([`UiState::nation_cursor`]) over the roster.
    Nation,
    /// `I` (#719): every bending ability the settlement has or may yet unlock, with what each
    /// does and whether it can be used now. It moves a pointer ([`UiState::ability_cursor`]) over
    /// `crate::bend::abilities`; `Enter` picks the one under it for the Bend tool.
    Abilities,
    /// `M` (#438): the caravan camped now, its deals, its request and what is under way. It
    /// moves a pointer ([`UiState::trade_cursor`]) over the offers; `Enter` takes, `X` cancels.
    Traders,
    /// `Enter` on an Airship Dock in Select mode (#763, docs/design/horizons-phase-6.md): the
    /// nation to sail to, its deals and how many times each, then the SEND THE AIRSHIP box. The
    /// picks are [`UiState::airship`]; there is no key that opens it from anywhere else.
    Airship,
    /// `V` on a machine in Select mode: where its automated output goes (`crate::split`). The
    /// machine and pointer are [`UiState::split`].
    Split,
    /// `Enter` on a good on the United City screen's Goods tab: the pipeline planner
    /// (`crate::planner`), the chain that makes it at a rate. The good, rate and pointer are
    /// [`UiState::planner`].
    Planner,
    /// `O` on a good in the planner or on the Goods tab: the good's own screen (`crate::good`),
    /// what makes it, what uses it and every way to get more. [`UiState::good`] holds it.
    Good,
    /// `R` on a building that makes something in Select mode, or `Enter` on one with nobody
    /// inside (#1068): its recipes to pick from, its crafters, its batch and its goods in stores
    /// (`crate::building`). [`UiState::building`] holds it.
    Building,
}

/// The two tabs of the key help (`?`, #662): the keys, and the legend of the map's glyphs. `Tab`
/// switches between them; the screen always opens on the keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HelpTab {
    #[default]
    Keys,
    Legend,
    /// The guides (`HelpTab::guide`): the opening (`fn_ui::guides::getting_started`), how
    /// settlers work (`fn_ui::guides::settlers`), and machines that run on their own
    /// (`fn_ui::flow::walkthrough`).
    Start,
    Settlers,
    Machines,
}

impl HelpTab {
    /// The next tab, wrapping from the last to the first.
    pub fn other(self) -> Self {
        match self {
            Self::Keys => Self::Legend,
            Self::Legend => Self::Start,
            Self::Start => Self::Settlers,
            Self::Settlers => Self::Machines,
            Self::Machines => Self::Keys,
        }
    }

    /// A guide tab's paragraphs; `None` for Keys and Legend.
    pub fn guide(self, session: &crate::Session) -> Option<Vec<crate::flow::Para>> {
        match self {
            Self::Keys | Self::Legend => None,
            Self::Start => Some(crate::guides::getting_started(session)),
            Self::Settlers => Some(crate::guides::settlers(session)),
            Self::Machines => Some(crate::flow::walkthrough(session)),
        }
    }
}

/// The two tabs of the United City screen (`G` after the gate, #1028): the city itself, and
/// the goods its residents want with what makes them. `Tab` switches between them; the screen
/// always opens on the city. Before the gate there is only the Endeavor, and `Tab` does nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CityTab {
    #[default]
    City,
    Goods,
}

/// Something that captures every key while it is open: no tool key, screen key or clock action
/// reaches `App::act` (`App::modal_key`). The game menu draws as a centred box (`crate::menu`);
/// the Build picker draws as a full screen, like a [`Screen`] (#652).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modal {
    /// `U`: every building the nation can place or may yet unlock, highlighted one at a time
    /// ([`UiState::build_cursor`], `crate::build`), on a full screen. `Enter` on an unlocked one
    /// picks it and leaves the Build tool active with it; `Esc` or `U` leaves the tool and the
    /// choice as they were.
    Build,
    /// `Esc` with nothing else to close (#306, `crate::menu`): Resume, Save…, Load…, Key
    /// help, New map…, Switch nation… and Quit… ([`UiState::menu_cursor`], #655). Pauses the clock
    /// while it's open; `Resume` or `Esc` (`App::close_menu`) restores whatever it was.
    Menu,
    /// The LOST TEACHING box (#743, `crate::teaching`): the oldest pending teaching draft, its
    /// cursor [`UiState::teaching_cursor`]. Opens by itself once per offer and pauses the
    /// clock; "Decide later" or `Esc` closes it and restores the pause.
    Teaching,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UiState {
    /// The tile under the keyboard cursor, always on the map.
    pub cursor: Pos,
    /// The map tile at the top-left of the view.
    pub view: Pos,
    /// How many tiles the view shows across and down (the map region of the terminal).
    viewport: (i32, i32),
    /// How many cells a full screen's page covers across and down (`crate::page`, #652): the map
    /// and the side panel together, every row above the status line.
    page: (i32, i32),
    /// The map's width and height in tiles.
    bounds: (i32, i32),
    /// The active tool: `Select` until a tool key (`H` `X` `P` `B` `U`) picks another.
    pub tool: Tool,
    /// `O` while the Harvest tool is active (#81, #277): the next rectangle applied is a
    /// standing order, re-queued every time its resource ripens again, instead of a one-off
    /// designation. The client has no equivalent key; it reads held Shift instead
    /// (`crate::tools::Pick::repeating`). Resets whenever the tool changes (`set_tool`), and has
    /// no effect outside the Harvest tool.
    pub repeating: bool,
    /// The chute whose foot is being picked (#683, `crate::chute`): set when the Build tool places
    /// a chute site, or by `O` on a chute in Select mode. While set, `Enter` on the map sets the
    /// foot at the cursor and `Esc` leaves it unset; changing tools drops it.
    pub linking: Option<Pos>,
    /// The building the Build tool places, kept across tool changes so `U` returns to it
    /// (`crate::tools::switch_tool`; the client keeps the same choice in its own `BuildChoice`
    /// resource, since it belongs to the frontend, not the `Session`).
    pub choice: Option<BuildingId>,
    /// The rectangle's first corner, set by the tool's first `Enter`. The rectangle runs from
    /// here to the cursor; only a tool has one, and switching tools drops it.
    pub anchor: Option<Pos>,
    /// The tool list in the panel (`/`, #664), while it is open: the row the cursor is on, an
    /// index into `crate::toolpanel::choices`. Closed by picking, by `Esc` and by opening a
    /// screen.
    pub tool_list: Option<usize>,
    /// The last rectangle's result ("designate harvest: 12 done, 3 skipped"), shown in the Tool
    /// section until the tool changes.
    pub notice: String,
    /// What the last rectangle marked ("Marked 7 trees.") and the cursor tile it was applied
    /// at (`marked_now`).
    pub marked: Option<(Pos, String)>,
    /// A save or load result ("Quicksaved (tick 40)"), or a gate one (#643): it takes the status
    /// line's key hints until the next key.
    pub status: String,
    /// The status line's badge for `status`: `None` for a save or load (" SAVE "), or the
    /// badge of whatever else set it (" GATE ", #643). Cleared with `status`.
    pub status_badge: Option<&'static str>,
    pub prompt: Option<Prompt>,
    /// The whole process should stop: `Ctrl+C`, or the Quit box's "Quit the game". `Shell` reads
    /// it.
    pub quit: bool,
    /// The Quit box asked to leave the game for the title screen. `Shell` reads it.
    pub to_title: bool,
    /// The unit the side panel's inspector is about (#653), if one is selected.
    pub selected: Option<UnitId>,
    /// Whether the cursor tracks the selected unit (`F`).
    pub following: bool,
    /// Set when the cursor was sent somewhere to be looked at ([`Self::go_to`]: the message
    /// log's `Enter`, a notice's jump button, #945). The terminal's view is centred there at
    /// once; a frontend with a camera of its own (the window's) takes the request with
    /// [`Self::take_centring`] and centres on the cursor.
    centring: bool,
    /// The screen over the map, if one is open.
    pub screen: Option<Screen>,
    /// The first row of the open screen that shows.
    pub scroll: usize,
    /// Whether this is the `--watch` spectator's own state (#774): its message log is filtered
    /// with `Tab`, not the digits the studio takes for its panes.
    pub spectating: bool,
    /// The message log's filter (`1` to `5`): one kind of line, or `None` for all (#661).
    pub log_filter: Option<Category>,
    /// The message log's cursor: the line it is on, by id so a new line at the top does not move
    /// it. `None` is the newest line.
    pub log_cursor: Option<LineKey>,
    /// The message log's open folds, by the id of each one's first line.
    pub log_open: Vec<u64>,
    /// Which tab of the key help shows (`Tab` switches it, [`HelpTab`]).
    pub help_tab: HelpTab,
    /// Which tab of the United City screen shows (`Tab` switches it, [`CityTab`]).
    pub city_tab: CityTab,
    /// Whether the production overlay is on (`Y`, `crate::flow`).
    pub flow_view: bool,
    /// The modal dialog over the map, if one is open (#285).
    pub modal: Option<Modal>,
    /// The Build modal's highlight: an index into `crate::build::picker_rows`.
    pub build_cursor: usize,
    /// The game menu's highlight: an index into the list [`Self::menu_page`] shows (#306).
    pub menu_cursor: usize,
    /// Which list the game menu shows: its rows, or Switch nation…'s list of nations (#655).
    pub menu_page: crate::menu::MenuPage,
    /// The confirm box's highlight: an index into its answers (`crate::ask`), `0` (the safe
    /// answer) whenever a box opens (`App::ask`).
    pub ask_cursor: usize,
    /// Whether the open confirm box can offer "Save, then …": there is a save directory.
    /// Read when the box opens (`App::ask`).
    pub ask_can_save: bool,
    /// Whether the host can end the program (#866): `false` in the browser, where there is
    /// nothing to quit to. Set by the host (`App::with_can_quit`) and carried across a new map or
    /// a load. With it off, `Ctrl+C` does nothing, the menu's Quit… row becomes "Title screen…"
    /// and the Quit box offers no "Quit the game" (`crate::ask::current`).
    pub can_quit: bool,
    /// The world tick of the last save or load of this game, for the confirm box's "last saved
    /// N minutes ago" in game time (`crate::ask`); `None` for a game never saved.
    pub saved_at: Option<u64>,
    /// The research screen's cursor: a column of the tech tree and a card in it.
    pub tech: (usize, usize),
    /// The research screen's page: the tech tree, or From newcomers once the gate stands. Opens
    /// on the tree.
    pub research_page: crate::research::ResearchPage,
    /// The CHOOSE A SCHOOL box over the research screen (#729): the school option `Enter` asked
    /// about. While set, `Enter` sets it as the target and `Esc` backs out.
    pub school_confirm: Option<fn_sim::research::TechId>,
    /// The LOST TEACHING box's cursor (#743): 0 is "Decide later".
    pub teaching_cursor: usize,
    /// The tick of the newest teaching offer the box has opened for by itself (owner #733: once
    /// per offer), so "Decide later" doesn't bring it straight back.
    pub teaching_seen: Option<u64>,
    /// The Nation screen's cursor: an index into its roster (`crate::nation::roster`), in the
    /// screen's own grouped order.
    pub nation_cursor: usize,
    /// The abilities screen's pointer: an index into `crate::bend::abilities`, which opens on
    /// the ability the Bend tool channels now.
    pub ability_cursor: usize,
    /// The Traders screen's pointer: a slot of the visit camped now (`crate::trade`).
    pub trade_cursor: usize,
    /// The Airship screen's picks (#763): the dock it is for, the nation and deal under the
    /// pointer and the times each deal is taken. `Some` exactly while the screen is open.
    pub airship: Option<crate::airship::Picks>,
    /// The Split screen's machine and pointer. `Some` exactly while the screen is open.
    pub split: Option<crate::split::SplitEdit>,
    /// The planner's good, rate and pointer. `Some` exactly while the screen is open.
    pub planner: Option<crate::planner::PlanEdit>,
    /// The good's screen: the good, the way under the pointer and where `Esc` goes back to.
    pub good: Option<crate::good::GoodEdit>,
    /// The building panel's building and pointer. `Some` while the panel (or a good's screen
    /// opened from it) is open.
    pub building: Option<crate::building::BuildingEdit>,
    /// A plan being stamped on the map (`crate::stamp`): its ghost block follows the cursor
    /// (its top-left). `Some` exactly while stamping.
    pub stamp: Option<crate::stamp::StampEdit>,
    /// The Goods tab's pointer, over `endeavor::goods_ledger`'s rows.
    pub goods_cursor: usize,
    /// The saves screen's slots (newest first), read from disk when the screen opens or a save
    /// changes them (`App::refresh_saves`), not on every frame.
    pub save_slots: Vec<Slot>,
    /// The saves screen's highlight: an index into [`Self::save_slots`].
    pub save_cursor: usize,
    /// The name being typed for a new save (`N` in the saves screen, #704); it takes every key
    /// until `Enter` or `Esc`.
    pub save_name: Option<String>,
    /// Bend results, tech completions and deaths: the Alerts section and the message log.
    pub alerts: Alerts,
}

impl UiState {
    /// The cursor on the first settler, with the view centred on it, for a terminal of
    /// `screen` columns by rows.
    pub fn new(session: &Session, screen: (u16, u16)) -> Self {
        let map = &session.world.map;
        let cursor = session
            .world
            .units
            .first()
            .map_or(Pos::new(map.width() / 2, map.height() / 2), |u| u.pos);
        let mut ui = Self {
            cursor,
            view: Pos::new(0, 0),
            viewport: layout::viewport(screen.0, screen.1),
            page: layout::page_size(screen.0, screen.1),
            bounds: (map.width(), map.height()),
            tool: Tool::Select,
            repeating: false,
            linking: None,
            choice: None,
            anchor: None,
            tool_list: None,
            notice: String::new(),
            marked: None,
            status: String::new(),
            status_badge: None,
            prompt: None,
            quit: false,
            to_title: false,
            selected: None,
            following: false,
            centring: false,
            screen: None,
            scroll: 0,
            spectating: false,
            log_filter: None,
            log_cursor: None,
            log_open: Vec::new(),
            help_tab: HelpTab::default(),
            city_tab: CityTab::default(),
            flow_view: false,
            modal: None,
            build_cursor: 0,
            menu_cursor: 0,
            menu_page: crate::menu::MenuPage::Rows,
            ask_cursor: 0,
            ask_can_save: false,
            can_quit: true,
            saved_at: None,
            tech: (0, 0),
            research_page: crate::research::ResearchPage::default(),
            school_confirm: None,
            teaching_cursor: 0,
            teaching_seen: None,
            nation_cursor: 0,
            ability_cursor: 0,
            trade_cursor: 0,
            airship: None,
            split: None,
            planner: None,
            good: None,
            building: None,
            stamp: None,
            goods_cursor: 0,
            save_slots: Vec::new(),
            save_cursor: 0,
            save_name: None,
            alerts: Alerts::default(),
        };
        ui.center_view();
        ui
    }

    /// `Tab` in the key help: the next tab (`Shift+Tab`, `back`: the one before), from its top.
    pub fn switch_help_tab(&mut self, back: bool) {
        self.help_tab = if back {
            self.help_tab.other().other().other().other()
        } else {
            self.help_tab.other()
        };
        self.scroll = 0;
    }

    /// `Tab` in the United City screen: the other tab, from its top. Nothing happens before
    /// the gate, when there is only the Endeavor.
    /// `Y`: the production overlay on or off, with a notice saying what it shows.
    pub fn toggle_flow(&mut self, session: &Session) {
        self.flow_view = !self.flow_view;
        self.notice = crate::flow::toggled_notice(self.flow_view, session);
    }

    pub fn switch_city_tab(&mut self, session: &Session) {
        if !session.world.united() {
            return;
        }
        self.city_tab = match self.city_tab {
            CityTab::City => CityTab::Goods,
            CityTab::Goods => CityTab::City,
        };
        self.scroll = 0;
    }

    /// `Tab` in the research screen: the other page, with the cursor on its target or its first
    /// researchable card. Nothing happens before the gate, when there is no other page.
    pub fn switch_research_page(&mut self, session: &Session) {
        if !crate::research::has_newcomers(session) {
            return;
        }
        self.research_page = self.research_page.other();
        let view = crate::research::screen_page(session, self.research_page);
        self.tech = crate::screens::research::initial_cursor(session, &view);
    }

    /// The research screen's cards: the page that is open.
    pub fn research_view(&self, session: &Session) -> crate::research::ScreenView {
        crate::research::screen_page(session, self.research_page)
    }

    /// The map region of the terminal, in tiles.
    pub fn viewport(&self) -> (i32, i32) {
        self.viewport
    }

    /// The size of a full screen's page, in cells (`crate::page`, #652).
    pub fn page(&self) -> (i32, i32) {
        self.page
    }

    /// Whether a full screen covers the map and the side panel (#652): any [`Screen`], or the
    /// Build picker, which takes the keys like a modal but draws as a full screen.
    pub fn full_screen(&self) -> bool {
        self.screen.is_some() || self.modal == Some(Modal::Build)
    }

    /// Whether the active tool banner is showing (#307): any tool other than `Select`. The view
    /// keeps the cursor out from under it.
    pub fn banner(&self) -> bool {
        self.tool != Tool::Select
    }

    /// The part of [`Self::viewport`] the tool banner (top) leaves free: the view keeps the
    /// cursor and the selected unit inside it. A selected unit takes none of the map: it is the
    /// side panel's inspector (#653).
    pub fn visible(&self) -> (i32, i32) {
        let (w, h) = self.viewport;
        let top = if self.banner() { BANNER_HEIGHT } else { 0 };
        (w, (h - top).max(1))
    }

    /// The terminal changed size: the view keeps the cursor in sight at the new size.
    pub fn resize(&mut self, width: u16, height: u16) {
        self.viewport = layout::viewport(width, height);
        self.page = layout::page_size(width, height);
        self.follow();
    }

    /// Moves the cursor `(dx, dy)` tiles, stopping at the map edge, and scrolls the view if the
    /// cursor came within [`SCROLL_MARGIN`] of its edge.
    pub fn move_cursor(&mut self, dx: i32, dy: i32) {
        self.following = false;
        self.cursor = self.clamp_to_map(Pos::new(self.cursor.x + dx, self.cursor.y + dy));
        self.follow();
    }

    /// Puts the cursor on `pos` (clamped to the map) and scrolls the view to keep it in sight:
    /// a pointer's click (`crate::pointer`, #842/#843), where the arrows step one tile at a time.
    pub fn point_at(&mut self, pos: Pos) {
        self.following = false;
        self.cursor = self.clamp_to_map(pos);
        self.follow();
    }

    /// Jumps the view `(dx, dy)` quarter screens and carries the cursor the same distance
    /// (Ctrl+arrows, PageUp and PageDown).
    pub fn jump(&mut self, dx: i32, dy: i32) {
        self.following = false;
        let (w, h) = self.visible();
        let (dx, dy) = (dx * (w / 4).max(1), dy * (h / 4).max(1));
        self.view = self.clamp_view(Pos::new(self.view.x + dx, self.view.y + dy));
        self.cursor = self.clamp_to_map(Pos::new(self.cursor.x + dx, self.cursor.y + dy));
        self.follow();
    }

    /// Switches to `tool`, dropping the corner, the last result and the `O` toggle (the standing
    /// order on Harvest, #277; it has no key of its own while leaving the tool, so leaving the
    /// tool is the only way back to its plain behaviour). The building
    /// choice is not a tool's own state (`crate::tools::switch_tool` resolves it): it outlives
    /// the switch, so coming back to Build returns to it.
    pub fn set_tool(&mut self, tool: Tool) {
        self.tool = tool;
        self.anchor = None;
        self.notice.clear();
        self.marked = None;
        self.repeating = false;
        self.linking = None;
        // Entering a tool shows the banner (#307), which the view must keep the cursor clear
        // of.
        self.follow();
    }

    /// "Harvest · repeating" while the standing-order toggle (`O`, #277) is on; `None` the rest
    /// of the time, including outside Harvest, where `O` does nothing. Shown in the
    /// status line (`crate::draw::tool_status`) and the Tool section's heading
    /// (`crate::panel::sections`), so the player can tell what the next rectangle will do
    /// without looking at the map.
    pub fn repeating_label(&self) -> Option<String> {
        if self.tool == Tool::Harvest && self.repeating {
            return Some(format!("{} · repeating", self.tool.name()));
        }
        None
    }

    /// The building the Build tool's ghosts would place (`crate::build::valid_choice`): `None`
    /// outside the Build tool, with nothing placeable yet, or while a chute's foot is being
    /// picked (#683), when the cursor points at the foot instead. While a pair's partner is
    /// being picked (#698) it is the pair's own building in any tool, the new end that `Enter`
    /// would place, unless the cursor is on an end already.
    pub fn ghost_building(&self, session: &Session) -> Option<BuildingId> {
        if let Some(head) = self.linking {
            return crate::link::partner_ghost(session, head, self.cursor);
        }
        if self.tool != Tool::Build {
            return None;
        }
        crate::build::valid_choice(&crate::build::picker_rows(session), self.choice)
    }

    /// The Build tool's ghosts (`crate::build::ghosts`, #212): the footprint under the cursor
    /// with no corner set, or one per stamp of the rectangle being dragged. Empty outside the
    /// Build tool, or with nothing chosen yet.
    pub fn ghosts(&self, session: &Session) -> Vec<Placement> {
        // The Gate tool's one ghost (#643): the gate centred on the cursor, judged by the
        // endeavor's own placement check.
        if self.tool == Tool::Gate {
            return crate::gate::placement(session, self.cursor).into_iter().collect();
        }
        match self.ghost_building(session) {
            Some(b) => crate::build::ghosts(session, self.anchor, self.cursor, b),
            None => Vec::new(),
        }
    }

    /// The corners of the rectangle being dragged: the anchor and the cursor, if a tool has an
    /// anchor.
    pub fn rect(&self) -> Option<(Pos, Pos)> {
        (self.tool != Tool::Select).then_some(self.anchor).flatten().map(|a| (a, self.cursor))
    }

    /// What the last rectangle marked, while it is still the news: until the cursor moves from
    /// where it was applied or a new corner is set (#657). `None` after either.
    pub fn marked_now(&self) -> Option<&str> {
        let (at, text) = self.marked.as_ref()?;
        (self.tool != Tool::Select && self.anchor.is_none() && *at == self.cursor)
            .then_some(text.as_str())
    }

    /// The rectangle being dragged as (width, height) in tiles.
    pub fn rect_size(&self) -> Option<(i32, i32)> {
        self.rect().map(|(a, b)| ((a.x - b.x).abs() + 1, (a.y - b.y).abs() + 1))
    }

    /// Whether `pos` is inside the rectangle being dragged.
    pub fn in_rect(&self, pos: Pos) -> bool {
        self.rect().is_some_and(|(a, b)| {
            (a.x.min(b.x)..=a.x.max(b.x)).contains(&pos.x)
                && (a.y.min(b.y)..=a.y.max(b.y)).contains(&pos.y)
        })
    }

    fn clamp_to_map(&self, p: Pos) -> Pos {
        Pos::new(p.x.clamp(0, self.bounds.0 - 1), p.y.clamp(0, self.bounds.1 - 1))
    }

    /// `view` kept within the map: the view never shows past an edge, and a map smaller than
    /// the view sits at the origin.
    fn clamp_view(&self, view: Pos) -> Pos {
        let max = |bound: i32, shown: i32| (bound - shown).max(0);
        let shown = self.visible();
        Pos::new(
            view.x.clamp(0, max(self.bounds.0, shown.0)),
            view.y.clamp(0, max(self.bounds.1, shown.1)),
        )
    }

    /// How far down the top of [`Self::visible`]'s window sits from the top of the full
    /// viewport (#307): [`BANNER_HEIGHT`] rows while the tool banner shows, else none. `view`
    /// can never go negative, though, so the one spot this can't keep clear of the banner is the
    /// map's own top [`BANNER_HEIGHT`] rows once the view is already at the map's own top edge.
    fn top_margin(&self) -> i32 {
        if self.banner() { BANNER_HEIGHT } else { 0 }
    }

    /// Scrolls just far enough that the cursor is [`SCROLL_MARGIN`] tiles inside the view's edges
    /// (less in a view too small for that), then keeps the view on the map.
    fn follow(&mut self) {
        let scroll = |view: i32, cursor: i32, shown: i32, offset: i32| {
            let margin = SCROLL_MARGIN.min((shown - 1) / 2).max(0);
            if cursor < view + offset + margin {
                cursor - offset - margin
            } else if cursor > view + offset + shown - 1 - margin {
                cursor - offset - (shown - 1 - margin)
            } else {
                view
            }
        };
        let shown = self.visible();
        let view = Pos::new(
            scroll(self.view.x, self.cursor.x, shown.0, 0),
            scroll(self.view.y, self.cursor.y, shown.1, self.top_margin()),
        );
        self.view = self.clamp_view(view);
    }

    fn center_view(&mut self) {
        let shown = self.visible();
        let view =
            Pos::new(self.cursor.x - shown.0 / 2, self.cursor.y - self.top_margin() - shown.1 / 2);
        self.view = self.clamp_view(view);
    }

    /// Where on the map region (column, row) the cursor is drawn, if it's in view: `None` under
    /// the tool banner, the same as off the edge of the view (#307).
    pub fn cursor_cell(&self) -> Option<(i32, i32)> {
        let (x, y) = (self.cursor.x - self.view.x, self.cursor.y - self.view.y);
        let shown = self.visible();
        let top = self.top_margin();
        ((0..shown.0).contains(&x) && (top..top + shown.1).contains(&y)).then_some((x, y))
    }

    /// The selected unit, if one is selected and alive: the side panel's inspector shows it.
    pub fn selected_unit<'a>(&self, session: &'a Session) -> Option<&'a Unit> {
        let id = self.selected?;
        session.world.units.iter().find(|u| u.id == id)
    }

    /// The settler a Bend rectangle is asked of right now (#367): the selected unit, while the
    /// Bend tool is out and that unit lives and isn't a beast. The sim refuses one who can't
    /// cast the ability, with the reason.
    pub fn bend_caster(&self, session: &Session) -> Option<UnitId> {
        if self.tool != Tool::Bend {
            return None;
        }
        self.selected_unit(session).filter(|u| !u.is_beast()).map(|u| u.id)
    }

    /// Selects `id` (or deselects). The inspector shows the unit; the view only shifts if the
    /// cursor is out of it.
    pub fn select(&mut self, id: Option<UnitId>) {
        self.selected = id;
        if id.is_none() {
            self.following = false;
        }
        self.follow();
    }

    /// `Enter` in Select mode: selects the unit under the cursor; with several there, the next
    /// one after the selected. On a building's own tile (any of its footprint, not its door)
    /// with nobody visibly standing there, it cycles the occupants instead (#226, #229), the
    /// same way, so `Enter` still reaches a scholar sitting inside; the inspector lists
    /// them in the same order (`crate::build::occupant_rows`). Nothing happens with neither.
    pub fn select_here(&mut self, session: &Session) {
        let here = self.selectable_here(session);
        let next = match here.iter().position(|&id| Some(id) == self.selected) {
            Some(i) => here[(i + 1) % here.len()],
            None => match here.first() {
                Some(&id) => id,
                None => return,
            },
        };
        self.select(Some(next));
    }

    /// The units `Enter` in Select mode could select at the cursor, in the order it cycles them:
    /// whoever stands there, else (on a building's own tile with nobody visibly there, #226,
    /// #229) its occupants. Empty when `Enter` would do nothing, which is how a click on the
    /// map knows whether it points at a unit (`crate::pointer`).
    pub fn selectable_here(&self, session: &Session) -> Vec<UnitId> {
        let world = &session.world;
        let mut here: Vec<UnitId> = world.units_at(self.cursor).map(|u| u.id).collect();
        if here.is_empty()
            && world.building_at(self.cursor).is_some()
            && let Some(anchor) = world.footprint_at(self.cursor).map(|f| f.anchor)
        {
            here = world.occupants(anchor).collect();
        }
        here
    }

    /// The whole footprint of the building or build site under the cursor, while the Select tool
    /// is out and the map has the screen: every frontend marks it, so where one of several
    /// Workshops side by side ends reads at a glance. `None` on a 1x1 one (the cursor already
    /// covers it) and with any other tool, whose own marks (a drag, a ghost) speak for the map.
    pub fn cursor_footprint(&self, session: &Session) -> Option<fn_sim::geom::Footprint> {
        if self.tool != Tool::Select || self.screen.is_some() {
            return None;
        }
        session.world.footprint_at(self.cursor).filter(|f| f.w > 1 || f.h > 1)
    }

    /// `Enter` in the message log (#661): puts the cursor on `place` and centres the view there,
    /// as a jump to a place does. The cursor stops following a settler.
    pub fn go_to(&mut self, place: Pos) {
        self.following = false;
        self.cursor = self.clamp_to_map(place);
        self.center_view();
        self.centring = true;
    }

    /// Whether the cursor was sent somewhere ([`Self::go_to`]) since the last call, which clears
    /// it: a frontend with its own camera centres it on the cursor when this is true.
    pub fn take_centring(&mut self) -> bool {
        std::mem::take(&mut self.centring)
    }

    /// `Enter` in the Nation screen (`N`, #308): puts the cursor on `id` and opens the selection
    /// bar on it, the way [`Self::cycle`] does for Tab, but by id rather than by stepping; a dead
    /// or missing id is a no-op (the screen's own roster is read from the same `Session`, so this
    /// should never happen).
    pub fn select_unit(&mut self, session: &Session, id: UnitId) {
        let Some(unit) = session.world.units.iter().find(|u| u.id == id) else { return };
        self.cursor = self.clamp_to_map(unit.pos);
        self.select(Some(id));
    }

    /// `Tab` (`step` 1) and Shift+`Tab` (`step` -1): the next or previous unit in the order of
    /// the people list, wrapping round; the cursor goes to it. With none selected, Tab starts at
    /// the first and Shift+Tab at the last.
    pub fn cycle(&mut self, session: &Session, step: i32) {
        let units = &session.world.units;
        if units.is_empty() {
            return;
        }
        let n = units.len() as i32;
        let at = self.selected.and_then(|id| units.iter().position(|u| u.id == id));
        let to = match (at, step.signum()) {
            (Some(i), s) => (i as i32 + s).rem_euclid(n),
            (None, s) if s < 0 => n - 1,
            (None, _) => 0,
        } as usize;
        let unit = &units[to];
        self.selected = Some(unit.id);
        self.cursor = self.clamp_to_map(unit.pos);
        self.follow();
    }

    /// `F`: starts or stops following the selected unit. Only a selected unit can be followed.
    pub fn toggle_follow(&mut self, session: &Session) {
        if self.selected_unit(session).is_none() {
            return;
        }
        self.following = !self.following;
        self.track(session);
    }

    /// After the world moved: a selected unit that died is deselected, and a followed one drags
    /// the cursor (and the view) along.
    pub fn track(&mut self, session: &Session) {
        let Some(unit) = self.selected_unit(session) else {
            if self.selected.is_some() {
                self.select(None);
            }
            return;
        };
        if self.following {
            let pos = self.clamp_to_map(unit.pos);
            if pos != self.cursor {
                self.cursor = pos;
                self.follow();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use fn_sim::Nation;

    use super::*;

    /// A 100x80 map (the world's own size doesn't matter here) on a 120x40 terminal: an 88x39
    /// view.
    fn ui() -> UiState {
        let mut ui = UiState::new(&Session::new(7, Nation::Earth, 100, 80), (120, 40));
        ui.cursor = Pos::new(50, 40);
        ui.center_view();
        ui
    }

    #[test]
    fn a_new_view_is_centred_on_the_cursor_and_stays_on_the_map() {
        let s = Session::new(7, Nation::Earth, 100, 80);
        let ui = UiState::new(&s, (120, 40));
        assert_eq!(ui.cursor, s.world.units[0].pos);
        assert!(ui.view.x >= 0 && ui.view.x <= 100 - 88);
        assert!(ui.view.y >= 0 && ui.view.y <= 80 - 39);
        assert!(ui.cursor_cell().is_some());
    }

    #[test]
    fn the_cursor_moves_inside_the_view_without_scrolling_it() {
        let mut ui = ui();
        let view = ui.view;
        ui.move_cursor(3, -2);
        assert_eq!(ui.cursor, Pos::new(53, 38));
        assert_eq!(ui.view, view);
    }

    #[test]
    fn the_view_scrolls_when_the_cursor_comes_within_three_tiles_of_an_edge() {
        let mut ui = ui();
        ui.view = Pos::new(10, 10);
        ui.cursor = Pos::new(10 + 3, 10 + 3);
        ui.move_cursor(0, 0);
        assert_eq!(ui.view, Pos::new(10, 10), "exactly 3 tiles in is still fine");
        ui.move_cursor(-1, -1);
        assert_eq!(ui.view, Pos::new(9, 9), "2 tiles in scrolls one tile");
        // The far edge: the last column in view is x + 87, and 3 tiles in from it is x + 84.
        ui.cursor = Pos::new(9 + 84, 9 + 35);
        ui.move_cursor(0, 0);
        assert_eq!(ui.view, Pos::new(9, 9));
        ui.move_cursor(1, 1);
        assert_eq!(ui.view, Pos::new(10, 10));
    }

    #[test]
    fn the_view_never_scrolls_past_the_map() {
        let mut ui = ui();
        ui.move_cursor(-500, -500);
        assert_eq!(ui.cursor, Pos::new(0, 0));
        assert_eq!(ui.view, Pos::new(0, 0));
        ui.move_cursor(500, 500);
        assert_eq!(ui.cursor, Pos::new(99, 79));
        assert_eq!(ui.view, Pos::new(100 - 88, 80 - 39));
    }

    #[test]
    fn a_jump_moves_the_view_and_carries_the_cursor_a_quarter_screen() {
        let mut ui = ui();
        ui.view = Pos::new(6, 20);
        ui.cursor = Pos::new(40, 40);
        ui.jump(-1, 0);
        // A quarter of 88 columns.
        assert_eq!((ui.view.x, ui.cursor.x), (0, 18), "the view stops at the map edge");
        ui.jump(0, 1);
        assert_eq!((ui.view.y, ui.cursor.y), (20 + 9, 40 + 9), "a quarter of 39 rows");
        assert_eq!(ui.cursor_cell(), Some((18, 40 + 9 - 29)));
    }

    #[test]
    fn the_rectangle_runs_from_the_anchor_to_the_cursor_whichever_way_it_was_dragged() {
        let mut ui = ui();
        assert_eq!((ui.rect(), ui.rect_size()), (None, None));
        ui.anchor = Some(Pos::new(50, 40));
        assert_eq!(ui.rect(), None, "Select mode has no rectangle");
        ui.tool = Tool::Harvest;
        assert_eq!(ui.rect_size(), Some((1, 1)), "one tile is Enter twice");
        ui.move_cursor(-4, 2);
        assert_eq!(ui.rect(), Some((Pos::new(50, 40), Pos::new(46, 42))));
        assert_eq!(ui.rect_size(), Some((5, 3)));
        assert!(ui.in_rect(Pos::new(46, 40)) && ui.in_rect(Pos::new(50, 42)));
        assert!(!ui.in_rect(Pos::new(45, 40)) && !ui.in_rect(Pos::new(50, 43)));
        ui.set_tool(Tool::Stockpile);
        assert_eq!((ui.anchor, ui.rect(), ui.notice.as_str()), (None, None, ""));
    }

    #[test]
    fn a_map_smaller_than_the_view_stays_put() {
        let mut ui = UiState::new(&Session::new(7, Nation::Earth, 48, 32), (120, 40));
        assert_eq!(ui.view, Pos::new(0, 0));
        ui.move_cursor(100, 100);
        assert_eq!(ui.view, Pos::new(0, 0));
        ui.jump(1, 1);
        assert_eq!(ui.view, Pos::new(0, 0));
        assert_eq!(ui.cursor, Pos::new(47, 31));
    }

    #[test]
    fn resizing_keeps_the_cursor_in_sight() {
        let mut ui = ui();
        ui.cursor = Pos::new(50, 40);
        ui.resize(80, 24);
        let (w, h) = ui.viewport();
        assert_eq!((w, h), (48, 23));
        let (cx, cy) = ui.cursor_cell().expect("still in view");
        assert!((SCROLL_MARGIN..w - SCROLL_MARGIN).contains(&cx));
        assert!((SCROLL_MARGIN..h - SCROLL_MARGIN).contains(&cy));
    }

    /// `Enter` on a building's own tile with nobody visibly there cycles its occupants (#226,
    /// #229), the same way it cycles several units sharing one tile: past the last it wraps
    /// back to the first.
    #[test]
    fn enter_on_a_building_with_nobody_visible_cycles_its_occupants() {
        use fn_sim::Nation;
        use fn_sim::geom::Footprint;
        let mut s = Session::new(7, Nation::Fire, 64, 64);
        let hall = s.defs.building_id("study_hall").unwrap();
        let at = Pos::new(30, 30);
        for dy in 0..3 {
            for dx in 0..3 {
                let t = s.world.map.get_mut(Pos::new(at.x + dx, at.y + dy)).unwrap();
                t.terrain = fn_sim::Terrain::Land;
                t.resource = None;
            }
        }
        let foot = Footprint::new(at, 2, 2);
        s.world.put_building(foot, hall, &s.defs);
        let door = foot.entrance();
        s.world.units[0].pos = door;
        s.world.units[1].pos = door;
        let ids = [s.world.units[0].id, s.world.units[1].id];
        assert!(s.world.enter_building(0, at, &s.defs));
        assert!(s.world.enter_building(1, at, &s.defs));

        let mut ui = UiState::new(&s, (120, 40));
        // On the door itself: nobody is visibly there (#226), and it isn't the building's own
        // tile, so nothing happens.
        ui.cursor = door;
        ui.select_here(&s);
        assert_eq!(ui.selected, None);

        // On a footprint tile: cycles the occupants in id order, same as several units on one
        // tile would, including wrapping back to none and round again.
        ui.cursor = at;
        ui.select_here(&s);
        assert_eq!(ui.selected, Some(ids[0]));
        ui.select_here(&s);
        assert_eq!(ui.selected, Some(ids[1]));
        ui.select_here(&s);
        assert_eq!(ui.selected, Some(ids[0]), "wraps back to the first");
    }

    /// The tool banner (#307) hides the view's top row: the cursor never renders there, with or
    /// without a unit selected (which takes no map rows, #653). Away from the map's own top edge,
    /// where the view still has room to scroll ([`UiState::top_margin`]'s own doc comment on the
    /// one spot it can't).
    #[test]
    fn the_banner_keeps_the_cursor_out_from_under_the_top_row() {
        let mut ui = ui();
        assert!(!ui.banner());
        ui.set_tool(Tool::Harvest);
        assert!(ui.banner());
        // Scroll close to the map's top edge, not onto it: with no banner this would put the
        // cursor at screen row 0; with one, `set_tool`'s own `follow` already pushed the view
        // down so it clears row 0, the banner's own row, by at least a tile.
        ui.cursor = Pos::new(50, 5);
        ui.move_cursor(0, 0);
        let (_, y) = ui.cursor_cell().expect("still in view");
        assert!(y >= 1, "row 0 is the banner: {y}");

        // Selecting a unit too changes nothing: it takes no map rows (the id doesn't need to be
        // a real unit's).
        ui.select(Some(UnitId(0)));
        ui.cursor = Pos::new(50, 5);
        ui.move_cursor(0, 0);
        let (_, y) = ui.cursor_cell().expect("still in view");
        assert!(y >= 1, "the banner margin holds with a unit selected: {y}");
        assert_eq!(ui.visible().1, ui.viewport().1 - BANNER_HEIGHT, "no bar under the map");

        // Leaving the tool drops the margin: the plain look, and the signal, come back.
        ui.set_tool(Tool::Select);
        assert!(!ui.banner());
    }
}

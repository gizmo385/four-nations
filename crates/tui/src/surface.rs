//! The agent surface (#313, #315): `Host` wraps a [`Shell`] built the way `--start` builds one,
//! and gives an agent exactly what a human player has -- reads built from `fn_ui`'s view models,
//! the map's per-cell look (#314) and the renderer, and keys fed to the same `Shell::key` a
//! keyboard feeds. It does no I/O and reads no clock (docs/design/agent-play.md, "Architecture").
//!
//! **Time is lockstep** ([`Host::end_turn`]): the sim stands still between calls, and a turn is
//! a fixed slice of game time (`Host::turn_seconds`, 20 by default), so every call gets the same
//! amount of the world moving. A turn ends early the moment an alert worth an agent's attention
//! lands (`fn_ui::alerts::Entry::worth_stopping`: a death, an arrival, an endeavor event -- which
//! covers #347's "is now a bending master" too -- a finished tech, a season event, or a bend
//! that *failed*; a bend that merely finished is routine and never stops it on its own, #377) or
//! a need flag shows that wasn't already up at the call's start and hasn't shown yet in this
//! same call (a flag that flickers on and off doesn't count twice), which stands in for a
//! human's continuous attention without telling the agent anything the alert log and the side
//! panel don't already say. [`Observation::stopped`] names which.
//!
//! **Keys, not commands** ([`Host::press_keys`], [`Host::act`]): every action goes through
//! `Shell::key`, the same path a human's keyboard feeds, so an agent can't do anything a key
//! can't. A short, fixed list of keys is refused outright -- the ones that would run ticks on
//! their own, save, load, quit or leave the game for a new map or nation -- because the host
//! owns time and the session, not the agent (docs/design/agent-play.md, "Action"). Named actions
//! (`designate`, `build`, `select`, `research`, `cursor`, `keys`, #316) spare an agent counting
//! cursor steps and tracking modal state: [`Host::act`] plans each [`ActionStep`] from `UiState`
//! (the cursor, the open screen or modal, and the active tool) and presses exactly the keys a
//! player would, closing any open screen or modal first where the step needs the plain map, and
//! leaving the active tool's own key to switch tools (it already does that unconditionally,
//! except `designate {tool: "bend"}`, #333, #952: `B` opens the abilities list, so that presses
//! it, moves the pointer from the ability the Bend tool channels now to the one named (none
//! named: it stays), and presses `Enter`, as `build` does with `U`). A
//! step whose plan can't be made (an unknown tech, a building the Build modal doesn't offer, a
//! tile off the map, an unknown or locked bend ability, ...) presses nothing and the steps
//! after it don't run either.
//!
//! **A run log** ([`RunLog`]) remembers every key actually pressed and every turn run, in order,
//! so it can be replayed with `Shell::play` (a seed plus keys is the whole game, as a key script
//! always is) and exported as a `--keys` script (`RunLog::to_keys_script`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::keyev::{KeyCode, KeyEvent, KeyModifiers};
use fn_sim::score::ScoreStart;
use fn_sim::world::TICKS_PER_SECOND;
use fn_sim::{Nation, Pos};
use fn_ui::alerts::{Entry as AlertEntry, Kind as AlertKind};
use fn_ui::inspect::Line;
use fn_ui::view::{activity_counts, nation_view, need_flags, season_view, side_view};
use fn_ui::{Session, Tool};
use serde::{Deserialize, Serialize};

pub use fn_runfmt::{Prelude, PreludeOpening};

/// A run log's first line: `fn_runfmt`'s [`fn_runfmt::RunLogHeader`] with the typed nation. The
/// file formats live in `fn_runfmt` (#606), serde-only so `xtask` can share them; the game types
/// they name (`nation`, a `script` line's `wake_on`) are fixed here.
pub type RunLogHeader = fn_runfmt::RunLogHeader<Nation>;

/// One line of a run log file after the header (the doc comments on `fn_runfmt::LogLine`
/// describe each kind): `fn_agent serve` writes them and `fn_tui --watch` reads them back.
/// `Keys.keys` is the pressed keys as a `--keys` script (`key_token`'s syntax, parsed back by
/// `crate::keys::parse`), not the raw [`KeyEvent`]s, which have no `serde` of their own.
pub type LogLine = fn_runfmt::LogLine<Nation, EventKind>;

/// The reason of `lines`' `End` line, if it is the one that ended the run (#511): see
/// `fn_runfmt::run_end_reason`.
pub fn run_end_reason(lines: &[LogLine]) -> Option<&str> {
    fn_runfmt::run_end_reason(lines)
}

use crate::app::App;
use crate::cli::{self, Args};
use crate::color::{ColorDepth, Palette};
use crate::frame::{render_shell, to_text};
use crate::input::{self, Action};
use crate::keys::{self, Step};
use crate::layout;
use crate::map::{CellLook, Ground, Mark, Overlays, Thing, cell_look, style_cell};
use crate::menu::{MenuPage, MenuRow};
use crate::panel::hint_text;
use crate::shell::{Mode, Shell};
use crate::state::Modal;

/// At most this wide or tall a [`Host::look`] may ask for (#315's acceptance criteria): big
/// enough to read a whole screen's worth of map, small enough that a call stays cheap.
pub const MAX_LOOK: (u16, u16) = (64, 40);

/// How many game seconds one [`Host::end_turn`] turn covers, until races (#318) make it data
/// per preset.
pub const DEFAULT_TURN_SECONDS: u32 = 20;

// ------------------------------------------------------------------------------------------
// Host
// ------------------------------------------------------------------------------------------

/// Wraps a [`Shell`] for an agent (#313, #315): built the way `--start` builds one (seed,
/// nation, map size, difficulty and an optional site), with no save directory. Does no I/O and
/// reads no clock; every tick comes from [`Host::end_turn`], never the wall clock.
pub struct Host {
    shell: Shell,
    /// Built once for `--ascii` (so [`Host::frame`] is plain text) and truecolor (so a blocked
    /// Build ghost still draws as the ghost, the richer of the two a player might see):
    /// `cell_look`'s one colour-depth-dependent choice (`map`'s doc comment).
    palette: Palette,
    turn_seconds: u32,
    /// How many `end_turn` turns have completed.
    turn: u32,
    /// The id of the newest line of `ui.alerts.history()` that already belongs to a turn
    /// `observe` has reported: an `observe` between turns, or right after one, reports exactly
    /// what's new since then. An id, not a count: the history is bounded
    /// (`fn_ui::alerts::MAX_HISTORY`) and drops its oldest lines once full, so a count stops
    /// growing there and a long game's `events()` and `alerts` came back empty for good (#1115,
    /// `fable-water-full` after T2131).
    alerts_through: u64,
    /// The persistent event log [`Self::end_turn`] grows every turn it runs: the same alert
    /// kinds that are worth stopping for, mapped to [`EventKind`], plus a need flag the first
    /// time it's ever shown this whole session ([`Self::needs_ever_seen`]). Never rotated or
    /// cleared, so [`Self::events_since`] can always answer "since mark M" for the life of this
    /// `Host` (#478, docs/design/agent-scripting.md, "The trampoline": `events()`).
    events: Vec<Event>,
    /// Every need-flag word [`Self::end_turn`] has ever seen shown, across every call this
    /// session has made (not reset per call, unlike `end_turn`'s own local early-stop `seen`):
    /// the set [`Self::end_turn`] checks before adding a [`EventKind::Need`] event, so a flag
    /// already up when this `Host` was built is never "first shown" again later.
    needs_ever_seen: BTreeSet<String>,
    log: RunLog,
    /// [`Self::new`]'s own arguments, kept only so [`Self::header`] can describe how to rebuild
    /// this session (a watcher, #319, or `fn_agent verify`, #317/#318, start from a header, not
    /// from this live `Host`).
    header: RunLogHeader,
    /// [`Host::look`]'s character assignments, kept for the whole session rather than rebuilt
    /// each call (#332): a description keeps the character it was first given, whatever else is
    /// in a later region, so the legend reads the same call after call instead of depending on
    /// what else that particular region happened to contain.
    char_pool: CharPool,
    /// Where turn 0 is for scoring (#548): set by [`Self::with_prelude`].
    score_start: ScoreStart,
}

impl Host {
    /// A new agent session: `seed`, `nation`, `map_size` and `rough` as `--size`/`--rough` would
    /// (only read with `site`), `difficulty` as `--difficulty`, and `site` as `--start X,Y`
    /// (`None` for the plain `SEED NATION` path, centred on the map). Never opens embark or the
    /// title screen: a bad `site` or `difficulty` is an error instead.
    pub fn new(
        seed: u64,
        nation: Nation,
        map_size: Option<String>,
        difficulty: Option<String>,
        site: Option<(i32, i32)>,
        rough: bool,
    ) -> Result<Self, String> {
        let args = Args {
            seed: Some(seed),
            nation: Some(nation),
            frame: false,
            size: cli::DEFAULT_SIZE,
            ticks: 0,
            keys: Vec::new(),
            ascii: false,
            ansi: false,
            color: None,
            embark: false,
            start: site,
            map_size,
            rough,
            difficulty,
            fast: false,
            scenario: None,
            watch: None,
            pace: None,
            at: None,
            record: None,
            fps: None,
        };
        let shell = Shell::for_args(&args, cli::DEFAULT_SIZE, None, 0)?;
        let palette = Palette::new(shell.defs(), nation, ColorDepth::TrueColor, true);
        let data_digest = shell.defs().id_hash();
        let header = RunLogHeader {
            seed,
            nation,
            turn_seconds: DEFAULT_TURN_SECONDS,
            ticks_per_turn: DEFAULT_TURN_SECONDS * TICKS_PER_SECOND,
            map_size: args.map_size,
            difficulty: args.difficulty,
            site,
            rough,
            data_digest,
            crate_version: env!("CARGO_PKG_VERSION").to_owned(),
            build: Some(crate::buildid::CURRENT.to_owned()),
            prelude: None,
            playtest: false,
        };
        let mut host = Self {
            shell,
            palette,
            turn_seconds: DEFAULT_TURN_SECONDS,
            turn: 0,
            alerts_through: 0,
            events: Vec::new(),
            needs_ever_seen: BTreeSet::new(),
            log: RunLog::new(seed, nation),
            header,
            char_pool: CharPool::default(),
            score_start: ScoreStart::default(),
        };
        // Seeds `needs_ever_seen` from whatever's already flagged the moment this session
        // exists, the same way `end_turn`'s own local `seen` is seeded at the start of a call:
        // a flag already up before any turn has run is never "first shown" later.
        host.needs_ever_seen =
            need_flags(&host.app().session).into_iter().map(|(w, _)| w).collect();
        Ok(host)
    }

    /// Sets how many game seconds one `end_turn` turn covers (20 by default); at least one.
    pub fn with_turn_seconds(mut self, turn_seconds: u32) -> Self {
        self.turn_seconds = turn_seconds.max(1);
        self.header.turn_seconds = self.turn_seconds;
        self.header.ticks_per_turn = self.turn_seconds * TICKS_PER_SECOND;
        self
    }

    /// Marks this session's run as a playtest (#576): the header says so, for the watcher and the
    /// run browser. Nothing about the game changes.
    pub fn with_playtest(mut self) -> Self {
        self.header.playtest = true;
        self
    }

    /// Runs `prelude` before anyone plays (#481, docs/design/agent-scripting.md, "Scenario
    /// starts"): the deterministic autoplay opening it names, fast-forwarded `prelude.minutes`
    /// game minutes, directly against this session's own world (`prelude::run`). Turn 0 starts
    /// right after, and nothing the prelude logged shows in the first `observe`
    /// (`Self::alerts_through` is reset to skip it) -- a player who starts the same scenario
    /// sees exactly the same screen a fresh `Host::new` never built up to. `Self::header` keeps
    /// `prelude` from here on, so `--watch`, `--resume` and `fn_agent keys` can run it again.
    pub fn with_prelude(self, prelude: Prelude) -> Self {
        self.with_prelude_cached_in(
            prelude,
            crate::cache::root().as_deref(),
            crate::buildid::CURRENT,
        )
    }

    /// [`Self::with_prelude`] with the prelude cache's folder and build given
    /// (`prelude::run_with`), for tests.
    fn with_prelude_cached_in(
        mut self,
        prelude: Prelude,
        root: Option<&Path>,
        build: &str,
    ) -> Self {
        self.score_start = prelude::run_with(self.app_mut(), &prelude, root, build);
        self.alerts_through = self.newest_alert_id();
        self.header.prelude = Some(prelude);
        self
    }

    /// A new agent session from a `data/scenarios.toml` preset (`crate::scenario::find`, #481,
    /// docs/design/agent-scripting.md, "Scenario starts"): the same as [`Self::new`] with the
    /// preset's own seed, nation, map size, difficulty and site, plus [`Self::with_prelude`] if
    /// it names one. `fn_agent serve --scenario ID` and `fn_tui --scenario ID` both go through
    /// this (or `crate::shell::Shell`'s own copy of it), so they start the same world.
    pub fn from_scenario(id: &str) -> Result<Self, String> {
        let scenario = crate::scenario::find(id)?;
        let site = scenario.start()?;
        let host = Self::new(
            scenario.seed,
            scenario.nation,
            scenario.map_size.clone(),
            scenario.difficulty.clone(),
            site,
            false,
        )?;
        Ok(match scenario.prelude {
            Some(prelude) => host.with_prelude(prelude),
            None => host,
        })
    }

    /// The run log so far: every key pressed and every turn run, in order.
    pub fn log(&self) -> &RunLog {
        &self.log
    }

    /// How many game seconds one `end_turn` turn covers (`Self::with_turn_seconds`).
    pub fn turn_seconds(&self) -> u32 {
        self.turn_seconds
    }

    /// How many ticks one `end_turn` turn runs (`Self::turn_seconds` times
    /// `TICKS_PER_SECOND`): what a run log needs to turn a turn count back into the `<tick N>`
    /// a key script would use (`fn_agent keys`, docs/design/agent-play.md, "Racing").
    pub fn ticks_per_turn(&self) -> u32 {
        self.turn_seconds * TICKS_PER_SECOND
    }

    /// The world's own tick: for a run log's diagnostics (`fn_agent`'s own `Turn` event), which
    /// names the tick a turn ended on. Not part of [`Observation`] (#315: an observation only
    /// says what a screen does, and no screen prints the raw tick), but harmless to read here
    /// since it changes nothing and isn't returned to an agent.
    pub fn tick(&self) -> u64 {
        self.app().session.ticks_elapsed()
    }

    /// Where turn 0 is for scoring (#548): tick 0 and an empty care tally, or the world as the
    /// scenario prelude left it ([`Self::with_prelude`]).
    pub fn score_start(&self) -> &ScoreStart {
        &self.score_start
    }

    /// `Defs::id_hash`: a stable hash of the bundled data's id tables (docs/design/agent-play.md,
    /// "Racing"), for a run log's header -- a replay only holds for the same code and data, so
    /// the header records what the run was made against.
    pub fn data_digest(&self) -> u64 {
        self.shell.defs().id_hash()
    }

    /// Enough of how this session started to rebuild it (`seed`, `nation`, `turn_seconds`,
    /// `map_size`, `difficulty`, `site` and `rough`, [`Self::new`]'s own arguments), plus
    /// `ticks_per_turn`, `data_digest` and `crate_version` (what the run was made against): the
    /// first line a run log writes (docs/design/agent-play.md, "Racing": "Run log"), and what
    /// `fn_tui --watch` (#324) and `fn_agent keys`/`verify` (#317/#318) read to start one of
    /// their own.
    pub fn header(&self) -> RunLogHeader {
        self.header.clone()
    }

    /// Rebuilds the session `header` describes (`Self::new`, with `header`'s own
    /// `turn_seconds`), then replays `lines` into it in order -- `Keys` through
    /// [`Self::press_keys`], `Look` through [`Self::look`], `Inspect` through [`Self::inspect`]
    /// and `Turn` as one [`Self::end_turn`] call each (every `Turn` line is already one whole
    /// turn's worth of ticks, never a partial one: [`Self::end_turn`]'s own early-stop only ever
    /// decides whether a *later* turn in the same call runs, not whether this one does) -- so an
    /// agent run can be played as a chain of short sessions, each with a run log the size of one
    /// chunk's own context instead of the whole game's (`fn_agent serve --resume`, #341). `Header`
    /// and `End` lines are skipped: a header only ever makes sense first, and an `End` is a fact
    /// about where a previous session stopped, not something to replay.
    ///
    /// Refuses a log made against different data, the same rule and message
    /// `watch::Watcher::new` applies (#324): a replay only holds for the same data a header's
    /// `Host` was built against. Every other error here is `Self::press_keys`'s own (a line that
    /// somehow doesn't parse as a key script) -- it shouldn't happen to a log this crate wrote
    /// itself, but a corrupted or hand-edited log should fail loudly rather than desync.
    ///
    /// If `header` names a `prelude` (#481), it runs again right after `Self::new`, exactly as
    /// the live `Host` that wrote it did, before any of `lines` replays: `lines` only ever holds
    /// what happened from turn 0 on.
    pub fn resume(header: &RunLogHeader, lines: &[LogLine]) -> Result<Self, String> {
        let mut host = Self::rebuild(header)?;
        for line in lines {
            host.replay_line(line)?;
        }
        Ok(host)
    }

    /// `Self::resume`'s first half: the session `header` describes, at turn 0 (its prelude, if
    /// any, already run), after the data digest check. [`referee::score`] starts from it too and
    /// replays the same way, but stops at a horizon.
    fn rebuild(header: &RunLogHeader) -> Result<Self, String> {
        let mut host = Self::new(
            header.seed,
            header.nation,
            header.map_size.clone(),
            header.difficulty.clone(),
            header.site,
            header.rough,
        )?
        .with_turn_seconds(header.turn_seconds);
        let digest = host.data_digest();
        if digest != header.data_digest {
            return Err(format!(
                "this run log was made against different data (digest {:#x}, the data here is \
                 {digest:#x}); it can't be resumed",
                header.data_digest
            ));
        }
        if let Some(prelude) = header.prelude {
            host = host.with_prelude(prelude);
        }
        host.header.playtest = header.playtest;
        Ok(host)
    }

    /// Replays one log line into this host: `Self::resume`'s loop body.
    fn replay_line(&mut self, line: &LogLine) -> Result<(), String> {
        match line {
            // `Script`, `Wake`, `Note`, `Call`, `Plan` and `Score` are #479/#497's own
            // commentary (`LogLine`'s own doc comment): nothing a `Host` ever made, so nothing
            // to replay back into one.
            LogLine::Header(_)
            | LogLine::End { .. }
            | LogLine::Script { .. }
            | LogLine::Wake { .. }
            | LogLine::Note { .. }
            | LogLine::Call { .. }
            | LogLine::Plan { .. }
            | LogLine::Score { .. }
            | LogLine::Say { .. }
            | LogLine::Think { .. } => {}
            LogLine::Keys { keys, label, note } => {
                self.press_keys(keys, label.clone(), note.clone())?;
            }
            LogLine::Look { x, y, w, h } => {
                self.look(*x, *y, *w, *h);
            }
            LogLine::Inspect { x, y } => {
                self.inspect(*x, *y);
            }
            LogLine::Turn { .. } => {
                self.end_turn(1);
            }
        }
        Ok(())
    }

    /// `Host::new` never leaves embark or the title screen open (a bad site or difficulty is an
    /// error instead), so this always holds.
    fn app(&self) -> &App {
        match &self.shell.mode {
            Mode::Game(app) => app,
            _ => unreachable!("Host always wraps a game; embark is out of scope (#315)"),
        }
    }

    fn app_mut(&mut self) -> &mut App {
        match &mut self.shell.mode {
            Mode::Game(app) => app,
            _ => unreachable!("Host always wraps a game; embark is out of scope (#315)"),
        }
    }

    // --------------------------------------------------------------------------------------
    // Keys
    // --------------------------------------------------------------------------------------

    /// Plays `script` (`--keys` syntax, without `<tick N>`) through `Shell::key`, skipping any
    /// key [`Self::refuses`] refuses; `label` and `note` are kept with the pressed keys in the
    /// run log. Errors if `script` doesn't parse or asks for a tick.
    pub fn press_keys(
        &mut self,
        script: &str,
        label: Option<String>,
        note: Option<String>,
    ) -> Result<PressResult, String> {
        let steps = keys::parse(script)?;
        if steps.iter().any(|s| matches!(s, Step::Tick(_))) {
            return Err(
                "<tick N> isn't allowed in press_keys; call end_turn instead (the host owns \
                 time)"
                    .into(),
            );
        }
        let mut pressed = Vec::new();
        let mut refused = 0usize;
        for step in steps {
            let Step::Key(key) = step else { unreachable!("ticks are refused above") };
            if self.refuses(key) {
                refused += 1;
                continue;
            }
            self.shell.key(key);
            pressed.push(key);
        }
        let result = PressResult { pressed: pressed.len(), refused };
        self.log.push(LogEntry::Keys { keys: pressed, label, note });
        Ok(result)
    }

    /// Whether `key` is refused outright: `Space`, `+`, `-`, `.` (the host owns the clock),
    /// Ctrl+C (quit), `F5`, `F9` (save and load at once) and `F6` (the saves screen) -- the same
    /// bindings `input::bindings` already names, so a future rebinding can't quietly change what
    /// parity allows -- plus `Enter` on the Esc menu's Save…, Load…, New map…, Switch nation… or
    /// Quit… row (#655: new map, switch nation and quit have no key of their own any more, so
    /// the menu is the only way to them, and an agent plays the one game it was given), plus
    /// `Esc` itself when nothing is open to close and it would only open the game menu (#327:
    /// every row but Resume and Key help is refused, so for an agent the menu is only a trap,
    /// not a tool).
    pub fn refuses(&self, key: KeyEvent) -> bool {
        if let Some(action) = input::map_key(key)
            && matches!(
                action,
                Action::TogglePause
                    | Action::Faster
                    | Action::Slower
                    | Action::Step
                    | Action::QuickSave
                    | Action::AskQuickLoad
                    | Action::ShowSaves
                    | Action::QuitNow
            )
        {
            return true;
        }
        if key.code == KeyCode::Enter {
            let ui = &self.app().ui;
            if ui.modal == Some(Modal::Menu) && ui.prompt.is_none() {
                // The nations list is Switch nation…'s own page: every row of it asks to start
                // over.
                if ui.menu_page == MenuPage::Nations {
                    return true;
                }
                let row = MenuRow::ALL[ui.menu_cursor];
                if matches!(
                    row,
                    MenuRow::Save
                        | MenuRow::Load
                        | MenuRow::NewMap
                        | MenuRow::SwitchNation
                        | MenuRow::Quit
                ) {
                    return true;
                }
            }
        }
        if key.code == KeyCode::Esc && self.opens_menu() {
            return true;
        }
        false
    }

    /// Whether an `Esc` right now would do nothing but `App::cancel`'s own last resort
    /// (`App::open_menu`): no prompt, modal or screen open, the Select tool, and nothing
    /// selected -- the exact condition `App::cancel` checks before it opens the menu.
    fn opens_menu(&self) -> bool {
        let ui = &self.app().ui;
        ui.prompt.is_none()
            && ui.modal.is_none()
            && ui.screen.is_none()
            && ui.tool == Tool::Select
            && ui.selected.is_none()
    }

    // --------------------------------------------------------------------------------------
    // Time
    // --------------------------------------------------------------------------------------

    /// Runs `turns` turns of `turn_seconds` game seconds each, through the same path a
    /// `<tick N>` of a key script takes (`App::run_ticks`). Stops early at the end of the first
    /// turn in which an alert worth an agent's attention lands -- a death, an arrival, an
    /// endeavor event (including #347's "is now a bending master"), a finished tech, a season
    /// event, or a bend that *failed*; a bend that merely finished is routine and never stops it
    /// on its own, since a settlement that bends a lot would otherwise stop every turn or two
    /// (#377, `fn_ui::alerts::Entry::worth_stopping`) -- or a need flag shows that wasn't
    /// already up when this call started and hasn't shown yet in an earlier turn of this same
    /// call -- so a flag that clears and comes back within the call's own window (thirst easing
    /// off and returning a few turns later, say) doesn't count as new every time it recurs, only
    /// the first time. Returns the observation after whichever turn it stopped on, with
    /// [`Observation::stopped`] naming why (`None` only when every requested turn ran with
    /// nothing to report). Every alert the turns covered -- worth stopping for or not -- is
    /// still in the observation's own `alerts` list either way (`Self::observe`).
    pub fn end_turn(&mut self, turns: u32) -> Observation {
        // Everything already flagged when the call started never counts as new; `first_new_flag`
        // folds in every turn's own flags too, so only something genuinely unseen in this
        // call's whole window can stop it.
        let mut seen: BTreeSet<String> =
            need_flags(&self.app().session).into_iter().map(|(w, _)| w).collect();
        let mut stopped = None;
        for _ in 0..turns {
            let before_alerts = self.newest_alert_id();
            let ticks = self.turn_seconds * TICKS_PER_SECOND;
            self.app_mut().run_ticks(ticks);
            self.turn += 1;
            let tick = self.app().session.world.tick;
            self.log.push(LogEntry::Turn { index: self.turn, tick });
            let after_alerts = self.newest_alert_id();
            self.alerts_through = after_alerts;
            if after_alerts > before_alerts {
                let history = self.app().ui.alerts.history();
                let fresh: Vec<&AlertEntry> =
                    history.iter().filter(|e| e.id > before_alerts).collect();
                let worth: Vec<&str> =
                    fresh.iter().filter(|e| e.worth_stopping()).map(|e| e.text.as_str()).collect();
                let new_events: Vec<Event> = fresh
                    .iter()
                    .filter_map(|entry| {
                        event_kind_for_alert(entry).map(|kind| Event {
                            turn: self.turn,
                            kind,
                            text: entry.text.clone(),
                        })
                    })
                    .collect();
                let stop_now = !worth.is_empty();
                if stop_now {
                    stopped = Some(format!("new alert: {}", worth.join("; ")));
                }
                self.events.extend(new_events);
                if stop_now {
                    break;
                }
            }
            let now_needs = need_flags(&self.app().session);
            for (word, _) in &now_needs {
                if self.needs_ever_seen.insert(word.clone()) {
                    self.events.push(Event {
                        turn: self.turn,
                        kind: EventKind::Need,
                        text: format!("need flag: {word} first shown"),
                    });
                }
            }
            if let Some(flag) = first_new_flag(&mut seen, now_needs) {
                stopped = Some(format!("need flag: {flag} first shown"));
                break;
            }
        }
        let mut obs = self.observe();
        obs.stopped = stopped;
        obs
    }

    /// The id of the newest alert line (0 when there are none).
    fn newest_alert_id(&self) -> u64 {
        self.app().ui.alerts.history().last().map_or(0, |e| e.id)
    }

    /// The persistent event log's own current length (`Self::events`): a script run's starting
    /// mark (docs/design/agent-scripting.md, "`run_script`": `events()`), captured once when
    /// the run begins so [`Self::events_since`] can later answer "since the script started".
    pub fn event_mark(&self) -> usize {
        self.events.len()
    }

    /// Every event [`Self::end_turn`] has logged since `mark` (`Self::event_mark`), oldest
    /// first: the same categories `Self::end_turn`'s own doc comment stops for, turn-tagged.
    pub fn events_since(&self, mark: usize) -> Vec<Event> {
        self.events[mark.min(self.events.len())..].to_vec()
    }

    // --------------------------------------------------------------------------------------
    // Reads
    // --------------------------------------------------------------------------------------

    /// Turn, clock, season, tool, notice, people (activity counts and need flags), research,
    /// stores, stockpile capacity, endeavor, the cursor's own tile and alerts since the last
    /// turn: everything `side_view`, `stockpile_capacity` and the alert log already say, free,
    /// changing nothing and taking no game time.
    pub fn observe(&self) -> Observation {
        let app = self.app();
        let (session, ui) = (&app.session, &app.ui);
        let side = side_view(session, ui.tool, &ui.notice, ui.choice, &ui.alerts);
        let activity =
            activity_counts(session).into_iter().map(|(a, n)| (a.label().to_owned(), n)).collect();
        let needs = need_flags(session).into_iter().collect();
        // `season_view`'s own heading is "Spring · Y1"; the bare name before " · " is the same
        // word the panel's divider prints (uppercased there, a styling difference the
        // observation-containment test treats as such -- docs/design/agent-play.md, "The map").
        let season = season_view(session, 0)
            .map(|s| s.heading.split(" · ").next().unwrap_or(&s.heading).to_owned());
        let history = ui.alerts.history();
        let alerts =
            history.iter().filter(|e| e.id > self.alerts_through).map(|e| e.text.clone()).collect();
        Observation {
            turn: self.turn,
            clock: side.clock,
            season,
            tool: ui.tool.name().to_owned(),
            notice: side.notice,
            people: PeopleView { total: side.people, activity, needs },
            research: ResearchView {
                // The panel's compact Research row (#416, `panel::research_row`) reads
                // "Research: none set" with no target, not the plain internal label; with a
                // target, the tech's own name still shows (the bar row's own Strong text).
                label: if let Some(copying) = side.research.copying.clone() {
                    copying
                } else if side.research.label == fn_ui::research::NO_TARGET {
                    "Research: none set".to_owned()
                } else if side.research.label == fn_ui::research::NOTHING_OPEN {
                    "Research: nothing open".to_owned()
                } else {
                    side.research.label
                },
                // The row's short shape (target, bar, percent) drops the points pool and the
                // rate from the panel entirely, so there's no on-screen text left to echo here
                // (#320, "Observation containment": an agent must never see what a player
                // watching the screen couldn't).
                pool: String::new(),
                rate: String::new(),
                notes: side.research.bill.iter().chain(&side.research.waiting).cloned().collect(),
            },
            stores: side.stores.into_iter().map(StoreView::from).collect(),
            stockpile: fn_ui::view::stockpile_capacity(session).into(),
            endeavor: side.endeavor.map(|e| {
                // The same text the Gate row's second line carries (`panel::gate_rows`, #416,
                // #663): `fn_ui::endeavor::gate_detail`, which says what is missing while `next`
                // lists anything, so this never claims signs are met while one is still short
                // (#320, "Observation containment").
                let line = fn_ui::endeavor::gate_detail(&e.next, &e.line);
                // The Gate row only ever names the first missing sign; the rest of `e.next`
                // (`fn_ui::endeavor::NEXT_SHOWN`'s headroom for a future comma-joined row) isn't
                // shown anywhere yet, so `next` stops at one too (#320, "Observation
                // containment"; a richer row is a TUI change first, docs/design/agent-play.md,
                // "The parity rule").
                let next = e.next.into_iter().take(1).collect();
                EndeavorView { name: e.name, count: e.count, line, next }
            }),
            cursor: self.cursor_view(ui.cursor),
            alerts,
            stopped: None,
        }
    }

    /// That tile's Cursor-section lines (`fn_ui::inspect::tooltip_lines`), as if the cursor sat
    /// there, without moving it: logged, for a watcher's attention ghosts (#319).
    pub fn inspect(&mut self, x: i32, y: i32) -> CursorView {
        let view = self.cursor_view(Pos::new(x, y));
        self.log.push(LogEntry::Inspect { x, y });
        view
    }

    fn cursor_view(&self, pos: Pos) -> CursorView {
        let app = self.app();
        let lines = fn_ui::inspect::tooltip_lines(&app.session, app.ui.tool, pos)
            .unwrap_or_default()
            .into_iter()
            .filter_map(line_text)
            .collect();
        CursorView { x: pos.x, y: pos.y, lines }
    }

    /// A map region, at most [`MAX_LOOK`]: `things`, `ground` and `marks`, through the same
    /// `cell_look` and `style_cell` the painter uses (#314), so this can't show anything the
    /// screen hides. Each cell's `things` character is the very glyph `--ascii` draws there
    /// (marks never change a cell's glyph, only its colour and modifier, so `style_cell` alone
    /// decides it); `ground` is the same glyph `style_cell` would choose with nothing on top,
    /// which only matters apart from `things` where something is (#320, "Map-cell equality").
    /// `legend` is this response's own subset of [`Self::char_pool`]'s session-long assignment
    /// (#332): one character per distinct thing or ground actually present, so there are no
    /// collisions within it (docs/design/agent-play.md, "The map") -- the real glyph when
    /// another description hasn't already claimed it this session, a fallback character on the
    /// rare ascii collision (docs/design/agent-play.md, "Frames and keys": "F, *, $, %, = and S
    /// each mean two or more things") -- and, once given, a description's character never
    /// changes for the rest of the session, whatever else later shares a region with it.
    pub fn look(&mut self, x: i32, y: i32, w: u16, h: u16) -> MapView {
        let (w, h) = (w.clamp(1, MAX_LOOK.0), h.clamp(1, MAX_LOOK.1));
        // Taken out of `self` so the loop below can hold `self.app()`'s borrow (`session`,
        // `ui`, `defs`) and still assign characters through it; put back before returning.
        let mut pool = std::mem::take(&mut self.char_pool);
        let app = self.app();
        let (session, ui) = (&app.session, &app.ui);
        let defs = &session.defs;
        let over = Overlays::gather(session, ui);
        let mut legend = BTreeMap::new();
        let mut things = Vec::with_capacity(h as usize);
        let mut ground = Vec::with_capacity(h as usize);
        let mut marks = Vec::new();
        for row in 0..h {
            let mut thing_line = String::with_capacity(w as usize);
            let mut ground_line = String::with_capacity(w as usize);
            for col in 0..w {
                let pos = Pos::new(x + i32::from(col), y + i32::from(row));
                match cell_look(session, ui, &self.palette, &over, pos) {
                    Some(cell) => {
                        let thing_glyph = style_cell(&cell, defs, &self.palette).glyph;
                        let ground_only = CellLook {
                            thing: Thing::Ground,
                            ground: cell.ground,
                            marks: Vec::new(),
                        };
                        let ground_glyph = style_cell(&ground_only, defs, &self.palette).glyph;
                        let thing_desc = describe_thing(session, &cell.thing, pos);
                        let thing_ch = pool.char_for(&thing_desc, thing_glyph);
                        legend.insert(thing_ch.to_string(), thing_desc);
                        thing_line.push(thing_ch);
                        let ground_desc = describe_ground(session, cell.ground);
                        let ground_ch = pool.char_for(&ground_desc, ground_glyph);
                        legend.insert(ground_ch.to_string(), ground_desc);
                        ground_line.push(ground_ch);
                        if !cell.marks.is_empty() {
                            let kinds = cell.marks.iter().map(describe_mark).collect();
                            marks.push(MarkView { x: pos.x, y: pos.y, kinds });
                        }
                    }
                    None => {
                        thing_line.push(' ');
                        ground_line.push(' ');
                    }
                }
            }
            things.push(thing_line);
            ground.push(ground_line);
        }
        self.char_pool = pool;
        self.log.push(LogEntry::Look { x, y, w, h });
        MapView { x, y, w, h, things, ground, legend, marks }
    }

    /// A map region, at most [`MAX_LOOK`], as one `#{x, y, thing, ground, marks}` per on-map
    /// cell (#480, docs/design/agent-scripting.md, "Plumbing: 1:1 with `Host`"): `thing` and
    /// `ground` are the same descriptions [`Host::look`]'s own legend would decode its glyph
    /// to, and `marks` the same kind names, so a script can read a region without parsing a
    /// legend first -- the porcelain layer's own `find` is built on this. Unlike [`Host::look`],
    /// this takes no `&mut self` and logs nothing: it draws no attention ghost (docs/design/
    /// agent-scripting.md, "Plumbing": "script reads don't draw attention ghosts"), since the
    /// porcelain calls it once per loop iteration and a per-call ghost would outline the whole
    /// search area every turn. A cell off the map is simply missing from the result, not a
    /// blank entry.
    pub fn cells(&self, x: i32, y: i32, w: u16, h: u16) -> Vec<CellView> {
        let (w, h) = (w.clamp(1, MAX_LOOK.0), h.clamp(1, MAX_LOOK.1));
        let app = self.app();
        let (session, ui) = (&app.session, &app.ui);
        let over = Overlays::gather(session, ui);
        let mut out = Vec::with_capacity((w as usize) * (h as usize));
        for row in 0..h {
            for col in 0..w {
                let pos = Pos::new(x + i32::from(col), y + i32::from(row));
                let Some(cell) = cell_look(session, ui, &self.palette, &over, pos) else {
                    continue;
                };
                let thing = describe_thing(session, &cell.thing, pos);
                let ground = describe_ground(session, cell.ground);
                let marks = cell.marks.iter().map(describe_mark).collect();
                out.push(CellView { x: pos.x, y: pos.y, thing, ground, marks });
            }
        }
        out
    }

    /// Whether `building` could be designated with its anchor (top-left tile) at `(x, y)`
    /// (#509): `#{ok, reason}`, read-only -- it presses no keys, writes no `keys` line in the
    /// run log, and changes nothing in the world. Reuses the Build tool's own confirm check
    /// (`fn_ui::build::placement_at`, `World::check_build`) rather than a second copy of it, so
    /// this can never say a spot works when the real `build` step would refuse it, or the other
    /// way round. `building` not in the Build modal's own list, or there but locked, gives
    /// `ok: false` with a reason naming which, the same way [`Self::plan_build`] does for an
    /// actual `build` step; a tile off the map does too.
    pub fn can_build(&self, building: &str, x: i32, y: i32) -> CanBuildView {
        let session = &self.app().session;
        let rows = fn_ui::build::picker_rows(session);
        let Some(row) = rows.iter().find(|r| r.name == building) else {
            return CanBuildView {
                ok: false,
                reason: Some(format!("no such building {building:?} in the Build modal")),
            };
        };
        if let Some(reason) = &row.requires {
            return CanBuildView { ok: false, reason: Some(reason.clone()) };
        }
        let anchor = Pos::new(x, y);
        if !self.in_bounds(anchor) {
            return CanBuildView { ok: false, reason: Some(format!("({x},{y}) isn't on the map")) };
        }
        let placement = fn_ui::build::placement_at(session, anchor, row.id);
        match placement.refused {
            None => CanBuildView { ok: true, reason: None },
            Some(err) => {
                let reason = fn_ui::build::describe_build_error(session, err);
                CanBuildView { ok: false, reason: Some(reason) }
            }
        }
    }

    /// `nation`, `research`, `endeavor`, `log`, `help`, `build` or `bend`, as data:
    /// `nation_view`, `research::screen_view`, `endeavor::screen_view`, `input::help_rows`,
    /// `fn_ui::build::picker_rows` or `fn_ui::bend::view`, reachable in the TUI the same way (`N`,
    /// `T`, `G`, `L`, `?`, `U`, `B`).
    pub fn screen(&self, name: &str) -> Result<ScreenView, String> {
        match name {
            "nation" => Ok(ScreenView::Nation(self.nation_screen())),
            "research" => Ok(ScreenView::Research(self.research_screen())),
            "endeavor" => Ok(ScreenView::Endeavor(self.endeavor_screen())),
            "log" => Ok(ScreenView::Log(LogScreenView {
                lines: self.app().ui.alerts.history().iter().map(|e| e.text.clone()).collect(),
            })),
            "help" => Ok(ScreenView::Help(HelpScreenView {
                rows: input::help_rows()
                    .into_iter()
                    .map(|r| HelpRowView {
                        group: r.group.title().to_owned(),
                        keys: r.keys,
                        what: r.what,
                    })
                    .collect(),
            })),
            "build" => Ok(ScreenView::Build(self.build_screen())),
            "bend" => Ok(ScreenView::Bend(self.bend_screen())),
            "good" => self.good_screen().map(ScreenView::Good),
            "planner" => self.planner_screen().map(ScreenView::Planner),
            "traders" => Ok(ScreenView::Traders(self.traders_screen())),
            other => Err(format!(
                "no such screen {other:?} (nation, research, endeavor, log, help, build, bend, \
                 good, planner or traders)"
            )),
        }
    }

    /// The Traders screen (`M`, #438) as data (#1115): the caravan camped now, or when the next
    /// is due. Free and always readable, like `nation`: `fn_ui::trade::view`'s own rows.
    fn traders_screen(&self) -> TradersScreenView {
        match fn_ui::trade::view(&self.app().session) {
            fn_ui::trade::TradersView::Camp(c) => TradersScreenView {
                camped: true,
                name: c.name,
                leaves: c.left,
                offers: c.offers.into_iter().map(TraderOfferView::from).collect(),
                tea: c.tea,
                away: None,
            },
            fn_ui::trade::TradersView::Away(text) => TradersScreenView {
                camped: false,
                name: String::new(),
                leaves: String::new(),
                offers: Vec::new(),
                tea: None,
                away: Some(text),
            },
        }
    }

    /// The good screen while it's open (#1047), else why not.
    fn good_screen(&self) -> Result<GoodScreenView, String> {
        let app = self.app();
        let edit = match (app.ui.screen, app.ui.good) {
            (Some(fn_ui::state::Screen::Good), Some(edit)) => edit,
            _ => {
                return Err("no good screen is open: on the United City's Goods tab (G, then \
                            Tab), O opens the good under the pointer"
                    .to_owned());
            }
        };
        let v = fn_ui::good::view(&app.session, edit.item);
        let chosen = edit.cursor.min(v.ways.len().saturating_sub(1));
        let flow = |l: fn_ui::good::FlowLine| FlowLineView {
            label: l.label,
            per_min: format!("{:.1}", l.per_min),
            note: l.note,
        };
        Ok(GoodScreenView {
            name: v.name,
            stores: v.stores,
            source: v.source,
            made: format!("{:.1}", v.made),
            used: format!("{:.1}", v.used),
            making: v.making.into_iter().map(flow).collect(),
            using: v.using.into_iter().map(flow).collect(),
            ways: v
                .ways
                .into_iter()
                .enumerate()
                .map(|(i, w)| WayView {
                    label: w.label,
                    adds: w.adds,
                    costs: w.costs,
                    locked: w.locked,
                    chosen: i == chosen,
                })
                .collect(),
            close: v.close,
        })
    }

    /// The pipeline planner while it's open (#1029), else why not.
    fn planner_screen(&self) -> Result<PlannerScreenView, String> {
        let app = self.app();
        let edit = match (app.ui.screen, app.ui.planner) {
            (Some(fn_ui::state::Screen::Planner), Some(edit)) => edit,
            _ => {
                return Err("the planner isn't open: on the United City's Goods tab (G, then \
                            Tab), Enter opens it on the good under the pointer"
                    .to_owned());
            }
        };
        let p = fn_ui::planner::plan(&app.session, edit.goal, edit.per_min);
        let rate = |v: f32| format!("{v:.1}");
        let chosen = edit.cursor.min(p.steps.len().saturating_sub(1));
        let machines: Vec<String> = p.steps.iter().map(|s| s.machine.clone()).collect();
        let from_stores = p
            .bus
            .iter()
            .map(|b| {
                let parts: Vec<String> =
                    b.takers.iter().map(|&(i, v)| format!("{} {}", machines[i], rate(v))).collect();
                format!(
                    "{} {} a min by haul from stores: {}",
                    b.name,
                    rate(b.per_min),
                    parts.join(", ")
                )
            })
            .collect();
        Ok(PlannerScreenView {
            goal: p.goal,
            per_min: rate(p.per_min),
            how: p.how,
            steps: p
                .steps
                .into_iter()
                .enumerate()
                .map(|(i, s)| PlanStepView {
                    machine: s.machine,
                    made: s.made,
                    per_min: rate(s.per_min),
                    needed: s.needed,
                    busy: format!("{:.0}%", s.busy * 100.0),
                    built: s.built,
                    locked: s.locked,
                    inputs: s
                        .inputs
                        .into_iter()
                        .map(|inp| {
                            let (travel, why) = match inp.travel {
                                fn_ui::planner::Travel::Touching => ("touching", None),
                                fn_ui::planner::Travel::Haulers { why } => ("haulers", Some(why)),
                                fn_ui::planner::Travel::Stores => ("from stores", None),
                            };
                            PlanInputView {
                                name: inp.name,
                                per_min: rate(inp.per_min),
                                from: inp
                                    .from
                                    .map_or_else(|| "stores".to_owned(), |j| machines[j].clone()),
                                travel: travel.to_owned(),
                                why,
                            }
                        })
                        .collect(),
                    chosen: i == chosen,
                })
                .collect(),
            from_stores,
        })
    }

    fn nation_screen(&self) -> NationScreenView {
        let v = nation_view(&self.app().session);
        NationScreenView {
            nation: v.nation,
            population: v.population,
            clock: v.clock,
            groups: v
                .groups
                .into_iter()
                .map(|(a, units)| {
                    (a.label().to_owned(), units.into_iter().map(|u| u.name).collect())
                })
                .collect(),
            stores: v.stores.into_iter().map(StoreView::from).collect(),
            traits: v.traits,
        }
    }

    fn research_screen(&self) -> ResearchScreenView {
        let session = &self.app().session;
        let v = fn_ui::research::screen_view(session);
        // The From newcomers page (#938): what `Tab` turns to once the gate stands, column by
        // column with the page's own headers ("FIRE: 2 here", "FUSIONS"). Before the gate there
        // is no such page, so nothing is reported.
        let newcomers = fn_ui::research::has_newcomers(session).then(|| {
            let page = fn_ui::research::newcomers_view(session);
            page.titles
                .into_iter()
                .zip(page.columns)
                .map(|(title, cards)| NewcomerColumnView { title, cards: tech_card_views(cards) })
                .collect()
        });
        ResearchScreenView {
            teachings: teachings_view(session),
            columns: v.columns.into_iter().map(tech_card_views).collect(),
            newcomers,
        }
    }

    fn endeavor_screen(&self) -> EndeavorScreenView {
        let v = fn_ui::endeavor::screen_view(&self.app().session);
        EndeavorScreenView {
            name: v.name,
            count: v.count,
            stage: v.stage,
            action: v.action,
            united: v.united.map(|u| {
                let [settlers, citizens, notables] = u.standing;
                let session = &self.app().session;
                UnitedCityView {
                    population: u.population,
                    by_nation: u.by_nation,
                    next_milestone: u.next,
                    standing: StandingView { notables, citizens, settlers },
                    goods: fn_ui::endeavor::session_goods_ledger(session)
                        .into_iter()
                        .map(|g| GoodsRowView {
                            name: g.name,
                            made: format!("{:.1}", g.made),
                            used: format!("{:.1}", g.used),
                            stores: g.stores,
                            made_at: g.made_at,
                            wanted_by: g.wanted_by,
                            short: g.short,
                        })
                        .collect(),
                    spirits: u.balance.map(|b| SpiritsView {
                        balance: b.value,
                        trend: format!("{:+.1} a minute", b.trend),
                        terms: b.terms,
                        portal: b
                            .portal_open
                            .then(|| fn_ui::screens::endeavor::portal_line(b.spirits)),
                    }),
                }
            }),
            groups: v
                .groups
                .into_iter()
                .map(|g| EndeavorGroupView {
                    heading: g.heading,
                    signs: g
                        .signs
                        .into_iter()
                        .map(|s| SignRowView {
                            name: s.name,
                            met: s.met,
                            hint: s.hint,
                            value: s.value,
                            closest: s.closest,
                            found: s
                                .found
                                .into_iter()
                                .map(|f| FoundScrollView {
                                    name: f.name,
                                    distance: f.distance,
                                    status: f.status,
                                })
                                .collect(),
                        })
                        .collect(),
                })
                .collect(),
            tasks: v
                .tasks
                .into_iter()
                .map(|t| StageTaskView {
                    name: t.name,
                    who: t.who,
                    materials: t.materials,
                    chi: t.chi,
                    done: t.done,
                    status: t.status,
                })
                .collect(),
        }
    }

    /// `fn_ui::build::picker_rows`, the Build screen's own list (#327, #658): every row's name,
    /// size ("1x1" or "2x2", the same text `BuildingDetail::footprint` formats), cost ("5 Wood")
    /// and, for a locked one, the tech that unlocks it -- the four columns the screen draws, in
    /// its order (buildable rows first) -- so an agent can read the list the way the screen
    /// shows it, without a `build` step to probe it blind.
    fn build_screen(&self) -> BuildScreenView {
        let session = &self.app().session;
        let rows = fn_ui::build::picker_rows(session)
            .into_iter()
            .map(|r| {
                let locked = r.locked();
                BuildRowView {
                    name: r.name,
                    size: r.size,
                    cost: r.price,
                    locked,
                    needs: r.tech.unwrap_or_default(),
                }
            })
            .collect();
        BuildScreenView { rows }
    }

    /// `fn_ui::bend::view`, the Bend tool banner's own content (#586): the abilities the
    /// Bend tool can channel, each as the banner and the Tool row draw it, the one the banner
    /// names now flagged. Readable whichever tool is active, the way `build_screen` is, at no
    /// cost.
    fn bend_screen(&self) -> BendScreenView {
        let view = fn_ui::bend::view(&self.app().session);
        BendScreenView {
            abilities: view
                .rows
                .into_iter()
                .map(|r| BendRowView { name: r.name, casters: r.casters, current: r.current })
                .collect(),
        }
    }

    /// The rendered frame as ASCII text (`frame::render_shell`, `--ascii`): the parity escape
    /// hatch (docs/design/agent-play.md, "Frames and keys"). Resizes the view, as `--frame`
    /// does; changes nothing else and takes no game time. `w`/`h` are clamped up to
    /// [`layout::MIN_WIDTH`]/[`layout::MIN_HEIGHT`] first (#334), so a size the renderer can't
    /// lay out ever renders the game at the smallest size it does support instead of just
    /// `draw::too_small_text`'s own one-line notice -- [`Self::frame_size`] tells a caller when
    /// that happened.
    pub fn frame(&mut self, w: u16, h: u16) -> String {
        let buf = render_shell(&mut self.shell, &self.palette, Self::clamp_frame_size(w, h));
        to_text(&buf)
    }

    /// The size [`Self::frame`] actually renders at for a `w`/`h` request: both clamped up to
    /// the renderer's own minimum ([`layout::MIN_WIDTH`]/[`layout::MIN_HEIGHT`]).
    pub fn clamp_frame_size(w: u16, h: u16) -> (u16, u16) {
        (w.max(layout::MIN_WIDTH), h.max(layout::MIN_HEIGHT))
    }

    // --------------------------------------------------------------------------------------
    // Action (#316)
    // --------------------------------------------------------------------------------------

    /// Runs `steps` in order, each planned from `UiState` and pressed through `Shell::key`
    /// (docs/design/agent-play.md, "Action"). A step whose plan can't be made (an unknown tech,
    /// a building the Build modal doesn't offer, a tile off the map, ...) presses nothing; its
    /// reason is returned and the steps after it don't run, but the steps before it already
    /// happened. `note` is the agent's one-line reason, kept with the keys in the run log
    /// (truncated to 80 characters), and never affects the game.
    ///
    /// `ActResult::notices` carries each `designate` or `build` step's own notice (#327: the "N
    /// done, M skipped: reason" text a player sees in the Tool section), so a mostly-skipped
    /// rectangle is as visible to an agent as it is to a player, even in a call with several
    /// steps. Only a `designate` or `build` step is ever recorded: a `confirm` always
    /// overwrites `UiState::notice` with that step's own fresh result (never a stale one,
    /// whatever ran before it), but every other step kind (`select`, `research`, `cursor`,
    /// `keys`) never touches `UiState::notice` at all, so reading it after one of those would
    /// only ever surface whatever an earlier designate or build call (in this `act` or a
    /// previous one) left there (#334) -- not this step's own notice, since it set none.
    pub fn act(&mut self, steps: &[ActionStep], note: Option<String>) -> ActResult {
        let mut pressed = Vec::new();
        let mut labels = Vec::new();
        let mut notices = Vec::new();
        let mut error = None;
        for (index, step) in steps.iter().enumerate() {
            match self.plan_step(step) {
                Ok(keys) => {
                    for key in keys {
                        if self.refuses(key) {
                            continue;
                        }
                        self.shell.key(key);
                        pressed.push(key);
                    }
                    labels.push(step_label(step));
                    if matches!(
                        step,
                        ActionStep::Designate { .. }
                            | ActionStep::Build { .. }
                            | ActionStep::Gate { .. }
                            | ActionStep::CancelGate
                            | ActionStep::KeepTeaching { .. }
                            | ActionStep::Recipe { .. }
                    ) {
                        let notice = self.app().ui.notice.clone();
                        if !notice.is_empty() {
                            notices.push(StepNotice { step: index, notice });
                        }
                    }
                    if let Some(reason) = self.refusal_after(step, &mut pressed) {
                        error = Some(ActError { step: index, reason });
                        break;
                    }
                }
                Err(reason) => {
                    error = Some(ActError { step: index, reason });
                    break;
                }
            }
        }
        let label = (!labels.is_empty()).then(|| labels.join("; "));
        let note = note.map(|n| n.chars().take(80).collect::<String>());
        self.log.push(LogEntry::Keys { keys: pressed.clone(), label: label.clone(), note });
        ActResult {
            keys: pressed.into_iter().map(key_token).collect(),
            label,
            notices,
            error,
            observe: self.observe(),
        }
    }

    /// The keys one step presses, or why it can't be planned at all: read-only (nothing is
    /// pressed here, so a failed step truly presses nothing). Validates first (an off-map tile,
    /// an unknown tech, a building the Build modal doesn't offer, an unknown settler, a `keys`
    /// step that doesn't parse or asks for a tick), then plans the keys from the current
    /// `UiState`.
    fn plan_step(&self, step: &ActionStep) -> Result<Vec<KeyEvent>, String> {
        match step {
            ActionStep::Designate { tool, from, to, standing, ability, caster } => self
                .plan_designate(
                    *tool,
                    from.pos(),
                    to.pos(),
                    *standing,
                    ability.as_deref(),
                    caster.as_deref(),
                ),
            ActionStep::Build { building, from, to } => {
                self.plan_build(building, from.pos(), to.pos())
            }
            ActionStep::Select { x: Some(x), y: Some(y), name: None } => {
                self.plan_select_at(Pos::new(*x, *y))
            }
            ActionStep::Select { x: None, y: None, name: Some(name) } => {
                self.plan_select_named(name)
            }
            ActionStep::Select { .. } => {
                Err("select needs either x and y, or name, but not both or neither".into())
            }
            ActionStep::Research { tech } => self.plan_research(tech),
            ActionStep::Cursor { x, y } => self.plan_cursor(Pos::new(*x, *y)),
            ActionStep::Keys { script } => self.plan_keys(script),
            ActionStep::Gate { x, y } => self.plan_gate(Pos::new(*x, *y)),
            ActionStep::CancelGate => self.plan_cancel_gate(),
            ActionStep::KeepTeaching { tech } => self.plan_keep_teaching(tech),
            ActionStep::Recipe { x, y, recipe } => self.plan_recipe(Pos::new(*x, *y), recipe),
        }
    }

    /// `recipe {x, y, recipe}` (#1115): the building panel's keys (`R` on the building with the
    /// cursor on it, the arrows from the recipe it is on to the named one, `Enter`, `Esc`).
    /// Validated first, so a wrong name or a building with nothing to set presses nothing; the
    /// recipe is matched on its output's name, singular or plural, any case.
    fn plan_recipe(&self, pos: Pos, recipe: &str) -> Result<Vec<KeyEvent>, String> {
        if !self.in_bounds(pos) {
            return Err(format!("recipe: ({},{}) isn't on the map", pos.x, pos.y));
        }
        let session = &self.app().session;
        let edit = fn_ui::building::open(session, pos).map_err(|why| format!("recipe: {why}"))?;
        let view = fn_ui::building::view(session, &edit);
        let want = recipe.trim().to_lowercase();
        let name_of =
            |r: &fn_ui::building::RecipeRow| session.defs.item(r.output).name.to_lowercase();
        let Some(target) = view.recipes.iter().position(|r| {
            let n = name_of(r);
            want == n || want == format!("{n}s") || want.strip_suffix('s') == Some(n.as_str())
        }) else {
            let known: Vec<String> =
                view.recipes.iter().map(|r| session.defs.item(r.output).name.clone()).collect();
            return Err(format!(
                "recipe: the {} has no recipe {recipe:?} (it makes {})",
                view.name,
                known.join(", ")
            ));
        };
        if let Some(tech) = &view.recipes[target].locked {
            return Err(format!("recipe: {recipe} needs {tech}"));
        }
        let mut keys = self.close_overlay_keys();
        keys.extend(self.close_tool_keys());
        keys.extend(walk_keys(self.app().ui.cursor, pos));
        keys.push(char_key('r'));
        keys.extend(step_rows(edit.cursor, target));
        keys.push(enter_key());
        keys.push(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        Ok(keys)
    }

    /// Why a step that ran was refused anyway, once its keys are pressed (#1115): a `gate`
    /// the sim turned down (a tree in the way; the Gate tool is still armed, so it is put away)
    /// or a `recipe` the sim refused. Both leave the reason as the Tool section's notice, which
    /// is what a player reads. `None` for every other step, and for one that worked.
    fn refusal_after(&mut self, step: &ActionStep, pressed: &mut Vec<KeyEvent>) -> Option<String> {
        match step {
            ActionStep::Gate { .. } if self.app().ui.tool == Tool::Gate => {
                let why = self.app().ui.notice.clone();
                // Drop the armed tool the way a player would, so the next step starts clean.
                let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
                self.shell.key(esc);
                pressed.push(esc);
                Some(format!("gate: {}", if why.is_empty() { "placement refused" } else { &why }))
            }
            ActionStep::Recipe { .. } if self.app().ui.notice.starts_with("Can't") => {
                Some(format!("recipe: {}", self.app().ui.notice))
            }
            _ => None,
        }
    }

    /// `gate {x, y}` (#643): `G` for the Endeavor screen, `Enter` there to arm the Gate tool, a
    /// cursor walk to the tile that centres the gate's footprint on `anchor`, `Enter`. Refused
    /// before anything is pressed while the endeavor isn't Ready, with the same reason the
    /// screen's own `Enter` gives; a blocked site is pressed anyway and comes back as the
    /// step's notice ("Can't place The Harmony Gate: an oak tree is in the way"), as a `build`
    /// step's does.
    fn plan_gate(&self, anchor: Pos) -> Result<Vec<KeyEvent>, String> {
        let session = &self.app().session;
        let cursor = fn_ui::gate::cursor_for(session, anchor)
            .ok_or_else(|| "gate: there is nothing to build".to_owned())?;
        if !self.in_bounds(anchor) || !self.in_bounds(cursor) {
            return Err(format!("gate: ({},{}) isn't on the map", anchor.x, anchor.y));
        }
        if let Some(why) = fn_ui::gate::place_refusal(session) {
            return Err(format!("gate: {why}"));
        }
        let mut keys = self.close_overlay_keys();
        keys.push(char_key('g'));
        keys.push(enter_key());
        keys.extend(walk_keys(self.app().ui.cursor, cursor));
        keys.push(enter_key());
        Ok(keys)
    }

    /// `cancel_gate` (#643): `G`, `X` there to withdraw the site, `Esc` back to the map. Refused
    /// before anything is pressed when there's no site, or work on it has started.
    fn plan_cancel_gate(&self) -> Result<Vec<KeyEvent>, String> {
        let session = &self.app().session;
        if let Some(why) = fn_ui::gate::withdraw_refusal(session) {
            return Err(format!("cancel_gate: {why}"));
        }
        let mut keys = self.close_overlay_keys();
        keys.push(char_key('g'));
        keys.push(char_key('x'));
        keys.push(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        Ok(keys)
    }

    /// `designate`: Esc to close any open screen or modal (the tool's letter and `o` wouldn't
    /// reach the game otherwise), the tool's letter (or, for `tool: "bend"`, `B` and the arrows
    /// that reach the ability's row and `Enter`, [`Self::bend_ability_keys`]), `o` for a
    /// standing order, a cursor walk to `from` (Shift for runs of 10), Enter, a walk to `to`,
    /// Enter.
    fn plan_designate(
        &self,
        tool: DesignateTool,
        from: Pos,
        to: Pos,
        standing: bool,
        ability: Option<&str>,
        caster: Option<&str>,
    ) -> Result<Vec<KeyEvent>, String> {
        if !self.in_bounds(from) || !self.in_bounds(to) {
            return Err(format!(
                "designate: ({},{}) to ({},{}) isn't on the map",
                from.x, from.y, to.x, to.y
            ));
        }
        if standing && tool != DesignateTool::Harvest {
            return Err("standing orders are only for the harvest tool".into());
        }
        if ability.is_some() && tool != DesignateTool::Bend {
            return Err("ability is only for the bend tool".into());
        }
        if caster.is_some() && tool != DesignateTool::Bend {
            return Err("caster is only for the bend tool".into());
        }
        let mut keys = self.close_overlay_keys();
        let mut cursor = self.app().ui.cursor;
        if tool == DesignateTool::Bend {
            // A bend drawn with a settler selected is asked of them (#367): select the caster
            // first (which puts the cursor on them), or let go of anyone left selected so the
            // bend stays open to all.
            match caster {
                Some(name) => {
                    keys = self.plan_select_named(name)?;
                    let view = nation_view(&self.app().session);
                    if let Some(u) =
                        view.groups.iter().flat_map(|(_, us)| us).find(|u| u.name == name)
                    {
                        cursor = u.tile;
                    }
                }
                None if self.app().ui.selected.is_some() => {
                    keys.extend(self.close_tool_keys());
                    keys.push(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                }
                None => {}
            }
            keys.extend(self.bend_ability_keys(ability)?);
        } else {
            let letter = tool
                .tool()
                .letter()
                .expect("every designate tool has a letter")
                .to_ascii_lowercase();
            // A tool's key only ever picks that tool, and pressed again re-picks it, dropping a
            // corner left set (docs/design/tool-pickers.md).
            keys.push(char_key(letter));
        }
        if standing {
            keys.push(char_key('o'));
        }
        keys.extend(walk_keys(cursor, from));
        keys.push(enter_key());
        keys.extend(walk_keys(from, to));
        keys.push(enter_key());
        Ok(keys)
    }

    /// The keys that arm the Bend tool with `name` (the ability's own display name, as the Bend
    /// tool's banner shows it, listed by `screen {"bend"}`), for `plan_designate`'s own
    /// `tool: "bend"` (#333, #952): `B` opens the abilities list with the pointer on the ability
    /// the tool channels now, the arrows move it to the named one's row and `Enter` arms the
    /// tool, as `plan_build` does for `U`. With no name the pointer stays, so `Enter` re-arms the
    /// ability channelled now. An unknown name, or one the settlement can't use yet (not
    /// researched, or the wrong rank), is a planning error: nothing is pressed for it, same as
    /// any other step that can't be planned.
    fn bend_ability_keys(&self, name: Option<&str>) -> Result<Vec<KeyEvent>, String> {
        let session = &self.app().session;
        let rows = fn_ui::bend::abilities(session);
        let start = fn_ui::screens::abilities::initial_cursor(&rows);
        let target = match name {
            None => start,
            Some(name) => rows
                .iter()
                .position(|r| r.name == name)
                .ok_or_else(|| format!("no such ability {name:?}"))?,
        };
        let row = rows.get(target).ok_or("the nation has no ability to bend")?;
        if !row.usable() {
            return Err(format!("{} isn't usable yet", row.name));
        }
        let mut keys = vec![char_key('b')];
        keys.extend(step_rows(start, target));
        keys.push(enter_key());
        Ok(keys)
    }

    /// `build`: as `plan_designate`, but `u` and the Build modal's own navigation (arrows/`W`/
    /// `S`, as the list is flat) to `building`, then Enter, replace the tool's letter.
    fn plan_build(&self, building: &str, from: Pos, to: Pos) -> Result<Vec<KeyEvent>, String> {
        if !self.in_bounds(from) || !self.in_bounds(to) {
            return Err(format!(
                "build: ({},{}) to ({},{}) isn't on the map",
                from.x, from.y, to.x, to.y
            ));
        }
        let session = &self.app().session;
        let rows = fn_ui::build::picker_rows(session);
        let target = rows
            .iter()
            .position(|r| r.name == building)
            .ok_or_else(|| format!("no such building {building:?} in the Build modal"))?;
        if rows[target].locked() {
            return Err(format!("{building} isn't unlocked yet"));
        }
        let choice = fn_ui::build::valid_choice(&rows, self.app().ui.choice);
        let start = choice.and_then(|id| rows.iter().position(|r| r.id == id)).unwrap_or(0);
        let mut keys = self.close_overlay_keys();
        keys.push(char_key('u'));
        keys.extend(step_rows(start, target));
        keys.push(enter_key());
        keys.extend(walk_keys(self.app().ui.cursor, from));
        keys.push(enter_key());
        keys.extend(walk_keys(from, to));
        keys.push(enter_key());
        Ok(keys)
    }

    /// `select {x,y}`: Esc to Select mode and close any open screen or modal if needed, a cursor
    /// walk, Enter.
    fn plan_select_at(&self, pos: Pos) -> Result<Vec<KeyEvent>, String> {
        if !self.in_bounds(pos) {
            return Err(format!("select: ({},{}) isn't on the map", pos.x, pos.y));
        }
        let mut keys = self.close_overlay_keys();
        keys.extend(self.close_tool_keys());
        keys.extend(walk_keys(self.app().ui.cursor, pos));
        keys.push(enter_key());
        Ok(keys)
    }

    /// `select {name}`: `N`, row navigation (one settler per key, as the roster is a flat list
    /// with no page shortcut that lands exactly), Enter.
    fn plan_select_named(&self, name: &str) -> Result<Vec<KeyEvent>, String> {
        let session = &self.app().session;
        let view = nation_view(session);
        let id = view
            .groups
            .iter()
            .flat_map(|(_, units)| units.iter())
            .find(|u| u.name == name)
            .map(|u| u.id)
            .ok_or_else(|| format!("no such settler {name:?}"))?;
        let target = crate::nation::roster(&view)
            .iter()
            .position(|&i| i == id)
            .expect("the roster holds every settler nation_view does");
        let mut keys = self.close_overlay_keys();
        keys.push(char_key('n'));
        keys.extend(step_rows(0, target));
        keys.push(enter_key());
        Ok(keys)
    }

    /// `research`: `t`, arrow navigation to the card (reusing `crate::research::step`, the same
    /// function the screen's own arrows call, so the path it finds is one the screen would take
    /// too), Enter, Esc (closing the screen again, so a later step starts from the plain map).
    fn plan_research(&self, tech: &str) -> Result<Vec<KeyEvent>, String> {
        let session = &self.app().session;
        let find = |view: &fn_ui::research::ScreenView| {
            view.columns.iter().enumerate().find_map(|(c, col)| {
                col.iter().position(|card| card.is_tech() && card.name == tech).map(|r| (c, r))
            })
        };
        let mut keys = self.close_overlay_keys();
        keys.push(char_key('t'));
        let view = fn_ui::research::screen_view(session);
        let (view, page, target) = match find(&view) {
            Some(target) => (view, fn_ui::research::ResearchPage::Tree, target),
            // Not on the tree: a borrowed tech or a fusion on the From newcomers page (#938),
            // which `Tab` turns to once the gate stands.
            None if fn_ui::research::has_newcomers(session) => {
                let page = fn_ui::research::newcomers_view(session);
                let target = find(&page).ok_or_else(|| format!("no such tech {tech:?}"))?;
                keys.push(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
                (page, fn_ui::research::ResearchPage::Newcomers, target)
            }
            None => return Err(format!("no such tech {tech:?}")),
        };
        let card = &view.columns[target.0][target.1];
        if !card.closed.is_empty() {
            return Err(format!("research: {}", card.closed));
        }
        let start = crate::research::initial_cursor(session, &view);
        keys.extend(research_nav_keys(&view, start, target));
        keys.push(enter_key());
        // A school option asks first (CHOOSE A SCHOOL, #729): the step names the tech, so it
        // answers the box with a second Enter. Without it the Esc below cancelled the box and
        // the target was never set.
        if crate::research::needs_confirm(session, page, target).is_some() {
            keys.push(enter_key());
        }
        keys.push(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        Ok(keys)
    }

    /// `keep_teaching {tech}` (#744): see [`ActionStep::KeepTeaching`].
    fn plan_keep_teaching(&self, tech: &str) -> Result<Vec<KeyEvent>, String> {
        let app = self.app();
        let session = &app.session;
        let offers = fn_ui::teaching::summary(session).map(|v| v.offers).unwrap_or_default();
        let (index, row) = offers
            .iter()
            .enumerate()
            .find_map(|(i, o)| o.keeps.iter().position(|k| k.name == tech).map(|r| (i, r)))
            .ok_or_else(|| format!("keep_teaching: no draft offers {tech:?}"))?;
        if index > 0 {
            let first: Vec<String> = offers[0].keeps.iter().map(|k| k.name.clone()).collect();
            return Err(format!(
                "keep_teaching: {tech} is in a later draft; answer the first one first ({})",
                first.join(" or ")
            ));
        }
        // The box's rows: "Decide later", then one per teaching.
        let want = row + 1;
        let mut keys = Vec::new();
        let from = if app.ui.modal == Some(Modal::Teaching) {
            app.ui.teaching_cursor
        } else {
            let view = fn_ui::research::screen_view(session);
            let column = view.teachings.ok_or("keep_teaching: the TEACHINGS column is empty")?;
            keys.extend(self.close_overlay_keys());
            keys.push(char_key('t'));
            let start = crate::research::initial_cursor(session, &view);
            keys.extend(research_nav_keys(&view, start, (column, 0)));
            keys.push(enter_key());
            0
        };
        let (code, n) =
            if want >= from { (KeyCode::Down, want - from) } else { (KeyCode::Up, from - want) };
        keys.extend(std::iter::repeat_n(KeyEvent::new(code, KeyModifiers::NONE), n));
        keys.push(enter_key());
        Ok(keys)
    }

    /// `cursor {x,y}`: Esc to close any open screen or modal if needed (so the walk moves the
    /// map's own cursor, not a screen's), then the walk alone -- a plain tool's cursor moves the
    /// same way whatever tool is active, so there is nothing else to plan.
    fn plan_cursor(&self, pos: Pos) -> Result<Vec<KeyEvent>, String> {
        if !self.in_bounds(pos) {
            return Err(format!("cursor: ({},{}) isn't on the map", pos.x, pos.y));
        }
        let mut keys = self.close_overlay_keys();
        keys.extend(walk_keys(self.app().ui.cursor, pos));
        Ok(keys)
    }

    /// `keys {script}`: the script as written, in `--keys` syntax, without `<tick>` (`end_turn`
    /// is how an agent spends game time; a tick here is refused the same way `press_keys`
    /// refuses one).
    fn plan_keys(&self, script: &str) -> Result<Vec<KeyEvent>, String> {
        let steps = keys::parse(script)?;
        if steps.iter().any(|s| matches!(s, Step::Tick(_))) {
            return Err(
                "<tick N> isn't allowed in a keys step; call end_turn instead (the host owns \
                 time)"
                    .into(),
            );
        }
        Ok(steps
            .into_iter()
            .map(|s| match s {
                Step::Key(key) => key,
                Step::Tick(_) => unreachable!("ticks are refused above"),
            })
            .collect())
    }

    /// Esc for each of an open modal and an open screen, in that order (the order `App::key`
    /// itself checks them in): closing both leaves the plain map and the active tool, which is
    /// where every step's own keys assume they start.
    fn close_overlay_keys(&self) -> Vec<KeyEvent> {
        let ui = &self.app().ui;
        let n = usize::from(ui.modal.is_some()) + usize::from(ui.screen.is_some());
        std::iter::repeat_n(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), n).collect()
    }

    /// Esc enough times to reach the Select tool (`App::cancel`: one Esc drops a corner without
    /// changing tool, so a tool with one set needs a second to actually leave it); none if
    /// already there. Assumes no modal or screen is open ([`Self::close_overlay_keys`] first).
    fn close_tool_keys(&self) -> Vec<KeyEvent> {
        let ui = &self.app().ui;
        let n = if ui.tool == Tool::Select {
            0
        } else if ui.anchor.is_some() {
            2
        } else {
            1
        };
        std::iter::repeat_n(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), n).collect()
    }

    /// Whether `pos` is on the map at all (`Host::look`'s own regions clamp instead; a step's
    /// tile has to be an exact one, so off the map is a planning failure, not a silent clamp).
    fn in_bounds(&self, pos: Pos) -> bool {
        let (w, h) = self.app().session.map_size();
        (0..w).contains(&pos.x) && (0..h).contains(&pos.y)
    }
}

// ------------------------------------------------------------------------------------------
// Scenario starts (#481, docs/design/agent-scripting.md, "Scenario starts")

/// Runs a scenario's prelude directly on a session's own [`fn_sim::World`] (module doc,
/// "Scenario starts"): the one span outside [`Host::end_turn`] this file lets touch `World`
/// directly, allow-listed by the parity lint (#320) the same way `end_turn` and a future
/// `referee` module are, since it's the other place that applies `Command`s and runs ticks --
/// before an agent, or a player, ever gets to see the game. [`Host::with_prelude`] calls this,
/// and so does `crate::shell::Shell`'s own `--scenario` path, so a human and an agent reach
/// exactly the same start.
pub(crate) mod prelude {
    use std::path::{Path, PathBuf};

    use fn_sim::World;
    use fn_sim::autoplay::{Economy, Opening};
    use fn_sim::score::ScoreStart;
    use fn_sim::world::TICKS_PER_SECOND;
    use fn_ui::{STARTING_UNITS, Session};

    use super::{App, Prelude, PreludeOpening};

    /// More than every `fn_ui::alerts::Kind::toast_seconds` (10, today): the `dt` `Self::run`
    /// ages every alert by right after the prelude, so whatever it logged is already expired as
    /// a toast the instant it becomes history -- a scenario's prelude is the settlement's past,
    /// not something anyone just watched happen.
    const CATCH_UP_DT: f32 = 15.0;

    /// Issues `prelude`'s opening every `Opening::due` tick, for `prelude.minutes` game minutes,
    /// directly against `app.session`'s own world -- the same loop `fn_sim::balance` and
    /// `tests/balance.rs` drive by hand -- with the same fixed starting headcount every new
    /// game gets (`fn_ui::STARTING_UNITS`). Settles once at the end (`App::settle`, with
    /// `CATCH_UP_DT`): without it, the first real `end_turn` or frame would be the first time
    /// `ui.alerts` ever saw the world, and would read the whole prelude's backlog as alerts
    /// that just happened -- including ones `end_turn`'s own early-stop treats as worth
    /// stopping for.
    ///
    /// Returns where turn 0 is for scoring (#548): the world's tick and care tally as the
    /// prelude left them.
    ///
    /// The world the prelude leaves is cached on disk (`cached_path`), so a start this build has
    /// already played loads in a fraction of a second instead of replaying an hour of game time.
    pub(crate) fn run(app: &mut App, prelude: &Prelude) -> ScoreStart {
        run_with(app, prelude, crate::cache::root().as_deref(), crate::buildid::CURRENT)
    }

    /// [`run`] with the cache folder and the build given (tests give their own). `None`, or an
    /// `unknown` build, plays the prelude and keeps nothing.
    pub(crate) fn run_with(
        app: &mut App,
        prelude: &Prelude,
        root: Option<&Path>,
        build: &str,
    ) -> ScoreStart {
        let path = root
            .filter(|_| build != "unknown")
            .and_then(|root| cached_path(root, build, &app.session, prelude));
        let cached = path.as_deref().and_then(|p| read(p, &app.session));
        match cached {
            Some(world) => app.session.world = world,
            None => {
                play(&mut app.session, prelude);
                if let Some(path) = &path
                    && let Ok(text) = app.session.world.save(&app.session.defs)
                {
                    crate::cache::write(path, &text);
                }
            }
        }
        // The past is no news: it raises no corner notices (#962) any more than it toasts.
        let notices = app.ui.alerts.notices().is_on();
        app.ui.alerts.notices_mut().set_on(false);
        app.settle(CATCH_UP_DT);
        app.ui.alerts.notices_mut().set_on(notices);
        ScoreStart::of(&app.session.world)
    }

    fn play(session: &mut Session, prelude: &Prelude) {
        let total_ticks = (prelude.minutes * 60.0 * TICKS_PER_SECOND as f32).round() as u64;
        for tick in 0..total_ticks {
            if Opening::due(tick) {
                step(session, prelude.opening);
            }
            session.world.tick(&session.defs);
        }
        match prelude.opening {
            PreludeOpening::EconomyUnited => {
                session.world.complete_endeavor(&session.defs);
            }
            PreludeOpening::Republic => session.world.start_republic(&session.defs),
            _ => {}
        }
    }

    /// Where this build keeps what `prelude` makes of `session`'s world:
    /// `<cache>/preludes/<build>/<hash>.save`, where the hash covers the save of the world
    /// before the prelude (so the seed, nation, map, site, difficulty and data, whatever made
    /// it) and the prelude itself. The build id covers the code: the same build and the same
    /// start always play to the same world (`tests/save.rs`,
    /// `a_loaded_world_carries_on_exactly_like_the_original`). `None` if the world can't be saved.
    fn cached_path(
        root: &Path,
        build: &str,
        session: &Session,
        prelude: &Prelude,
    ) -> Option<PathBuf> {
        let before = session.world.save(&session.defs).ok()?;
        let key = format!("{before}\n{prelude:?}");
        let name = format!("{:016x}.save", crate::cache::fnv1a(key.as_bytes()));
        Some(root.join("preludes").join(crate::cache::safe(build)).join(name))
    }

    /// The world kept at `path`, if there is one and it loads with `session`'s data.
    fn read(path: &Path, session: &Session) -> Option<World> {
        let text = std::fs::read_to_string(path).ok()?;
        World::load(&text, &session.defs).ok()
    }

    fn step(session: &mut Session, opening: PreludeOpening) {
        match opening {
            PreludeOpening::Economy | PreludeOpening::EconomyUnited | PreludeOpening::Republic => {
                Economy::new(STARTING_UNITS).step(&mut session.world, &session.defs);
            }
            PreludeOpening::EconomyBranchFirst => {
                Economy::new(STARTING_UNITS)
                    .with_branch_first()
                    .step(&mut session.world, &session.defs);
            }
            PreludeOpening::Opening => {
                Opening::new(STARTING_UNITS).step(&mut session.world, &session.defs);
            }
        }
    }
}

/// The first of `now`'s need words that isn't already in `seen` ([`Host::end_turn`]'s own doc
/// comment, #331): the thing that stops an `end_turn` call, if anything does. Every word in
/// `now` is folded into `seen` regardless, so a flag that clears and later shows again within
/// the same call can't count as new a second time -- only the call's very first sight of it
/// can. A pure, standalone function (no `Session` or ticks) so a test can drive the exact rule
/// with a flag's own flicker, one turn's worth of `need_flags` output at a time, without
/// needing the AI to actually clear and re-trip a real need on a schedule.
fn first_new_flag(seen: &mut BTreeSet<String>, now: Vec<(String, usize)>) -> Option<String> {
    let flag = now.iter().find(|(w, _)| !seen.contains(w)).map(|(w, _)| w.clone());
    seen.extend(now.into_iter().map(|(w, _)| w));
    flag
}

/// `entry`'s own [`EventKind`], or `None` for a kind [`Host`]'s persistent event log never
/// carries: reusing [`AlertEntry::worth_stopping`] as the single source of truth for "worth an
/// agent's attention" means a finished `Bend`, `Agent` (`--watch` replay only) and `BendTip`
/// (a gentle, one-time onboarding nudge, #382) are all `None` here exactly because they're
/// `false` there -- the only `Bend` this ever sees `true` for is a failed one (`worth_stopping`'s
/// own doc comment), so it alone becomes [`EventKind::BendFailed`].
fn event_kind_for_alert(entry: &AlertEntry) -> Option<EventKind> {
    // Traders never stop a turn (`worth_stopping`), but an agent wants to hear when a caravan
    // comes and goes: the Traders screen is where the deals are, and they close with the visit.
    if entry.kind == AlertKind::Trade {
        return Some(EventKind::Caravan);
    }
    if !entry.worth_stopping() {
        return None;
    }
    match entry.kind {
        AlertKind::Death => Some(EventKind::Death),
        AlertKind::Arrival => Some(EventKind::Arrival),
        AlertKind::Tech => Some(EventKind::Tech),
        AlertKind::Endeavor => Some(EventKind::Endeavor),
        AlertKind::Season => Some(EventKind::Season),
        AlertKind::Stockpile => Some(EventKind::Stockpile),
        AlertKind::Bend => Some(EventKind::BendFailed),
        // "Tsomo is starving" (#1109): the named form of a Starving need flag.
        AlertKind::Starving => Some(EventKind::Need),
        AlertKind::Trade => unreachable!("answered above"),
        AlertKind::Chart | AlertKind::Agent | AlertKind::BendTip | AlertKind::Research => None,
    }
}

/// One line of a tooltip as plain text (`fn_ui::inspect::Line`): a hint with no words
/// (`Hint::ApplyTool`, already implied by the tool banner) leaves nothing out of the lines
/// `panel::hint_text` would skip too.
fn line_text(line: Line) -> Option<String> {
    match line {
        Line::Title(s) | Line::Detail(s) => Some(s),
        Line::Hint(h) => hint_text(h),
    }
}

// ------------------------------------------------------------------------------------------
// Action (#316): named steps, lowered to keys by `Host::act`
// ------------------------------------------------------------------------------------------

/// One step of [`Host::act`] (docs/design/agent-play.md, "Action"): a tag-and-fields shape
/// (`{"step": "designate", ...}`), so it reads straight off an MCP tool call's JSON (#317)
/// without a translation layer of its own.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum ActionStep {
    /// `{tool, from, to, standing?, ability?}`: a rectangle designation. `standing` (default
    /// `false`) is only for `tool: "harvest"`. `tool: "remove"` (#953, `x`) takes away everything
    /// the player made in the rectangle: marks, unfinished build sites, stockpile tiles and
    /// finished buildings (marked to be taken down), skipping landmarks; it has no flags, and an
    /// empty rectangle presses its keys and removes nothing. `tool: "clear"` is the ground only
    /// (`e`). `ability` (#333) is only for `tool: "bend"`: the ability's
    /// own name (as the Bend tool's own banner shows it, listed by `screen {"bend"}`), lowered to `B`
    /// (which opens the abilities list on the ability the tool channels now), as many arrow
    /// presses as it takes to reach that one's row, and `Enter` (#952); with none given, `B`
    /// `Enter` re-arms the ability active now.
    /// `standing` or `ability` set on the wrong tool, or an `ability` that's unknown or not yet
    /// usable, fails to plan.
    Designate {
        tool: DesignateTool,
        from: Coord,
        to: Coord,
        #[serde(default)]
        standing: bool,
        #[serde(default)]
        ability: Option<String>,
        /// `caster` (bend only, #367): the settler the bend is asked of, by name as `screen
        /// {"nation"}`'s roster shows it. Lowered to selecting them first, so only they claim
        /// it. Without one, a settler left selected is let go first, so the bend stays open.
        #[serde(default)]
        caster: Option<String>,
    },
    /// `{building, from, to}`: the Build modal's own name for the building (as `look`'s legend
    /// and `screen {"nation"}` would show it), and the rectangle to place it over.
    Build { building: String, from: Coord, to: Coord },
    /// `{x, y}` or `{name}`, not both and not neither: the unit at a tile, or the settler with
    /// that name (`screen {"nation"}`'s own roster).
    Select {
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        #[serde(default)]
        name: Option<String>,
    },
    /// `{tech}`: the tech's own name (`screen {"research"}`'s cards, or its `newcomers` cards
    /// once the gate stands, #938).
    Research { tech: String },
    /// `{x, y}`: moves the cursor there, with no `Enter` (so `observe`'s `cursor` field reads
    /// it, without designating or selecting anything).
    Cursor { x: i32, y: i32 },
    /// `{script}`: `--keys` syntax, without `<tick N>` (`Host::end_turn` is how an agent spends
    /// game time).
    Keys { script: String },
    /// `{x, y}` (#643): place the endeavor's gate with its top-left tile on `(x, y)`, once the
    /// endeavor is Ready, the Endeavor screen's own way (`G`, `Enter`, the cursor, `Enter`). Its
    /// footprint is the gate building's own (`screen {"endeavor"}`'s `action` says when it can be
    /// placed). Refused with the reason while the endeavor isn't Ready.
    Gate { x: i32, y: i32 },
    /// `{}` (#643): withdraw the gate's site before work on it starts (`G`, `X`, `Esc`). Refused
    /// when there is no site or work has started.
    CancelGate,
    /// `{tech}` (#744): keep that teaching from the oldest pending draft, the LOST TEACHING
    /// box's own way (#743). With the box open, the arrows to its `Keep` row and `Enter`;
    /// otherwise `T`, the arrows to the TEACHINGS column's `! Choose a teaching`, `Enter` to
    /// open the box, then the same. The rest of the draft is lost. Refused when no draft
    /// offers it, or when it is in a later draft than the one the box shows
    /// (`screen {"research"}`'s `teachings.offers`, oldest first).
    KeepTeaching { tech: String },
    /// `{x, y, recipe}` (#1115): set the building at `(x, y)` to the recipe that makes `recipe`
    /// (its output's name, "Lanterns" or "Parkas"; as the building's own panel lists them), the
    /// panel's own way: `R` on the building, the arrows to the row, `Enter`, `Esc`. Refused
    /// before anything is pressed when no building stands there, it has no recipe to set, the
    /// name matches none of its recipes, or the recipe is still locked behind a tech.
    Recipe { x: i32, y: i32, recipe: String },
}

/// A tile, for [`ActionStep::Designate`] and [`ActionStep::Build`]'s `from` and `to`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Coord {
    pub x: i32,
    pub y: i32,
}

impl Coord {
    fn pos(self) -> Pos {
        Pos::new(self.x, self.y)
    }
}

/// The tools [`ActionStep::Designate`] may name (docs/design/agent-play.md, "Action"): every
/// designation tool except `Build`, which has its own step since it needs the modal first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DesignateTool {
    Harvest,
    /// Take away everything the player made in the rectangle (#953): `x` plus the rectangle.
    Remove,
    /// Clear the ground (docs/design/clearing.md, #411/#426): `e` plus the rectangle. Ground
    /// only; buildings are `remove`'s.
    Clear,
    Stockpile,
    Bend,
    /// Sow an empty farm plot (issue #198, #333): `c` plus the rectangle.
    Sow,
}

impl DesignateTool {
    fn tool(self) -> Tool {
        match self {
            Self::Harvest => Tool::Harvest,
            Self::Remove => Tool::Remove,
            Self::Clear => Tool::Clear,
            Self::Stockpile => Tool::Stockpile,
            Self::Bend => Tool::Bend,
            Self::Sow => Tool::Sow,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Harvest => "harvest",
            Self::Remove => "remove",
            Self::Clear => "clear",
            Self::Stockpile => "stockpile",
            Self::Bend => "bend",
            Self::Sow => "sow",
        }
    }
}

/// What [`Host::act`] did: every key actually pressed (as [`RunLog::to_keys_script`]'s own
/// tokens, so a watcher or a test can read them without decoding `KeyEvent`), the step that
/// failed if one did (the steps before it already happened; the ones after it did not run), and
/// the resulting [`Host::observe`].
#[derive(Clone, Debug, Serialize)]
pub struct ActResult {
    pub keys: Vec<String>,
    /// Every step that ran, in order, joined as the mockup's own "designate harvest 6x4 at
    /// (86,60)" style (`None` if every step failed to plan, so nothing ran): the same label
    /// kept in [`Host::log`].
    pub label: Option<String>,
    /// Each `designate` or `build` step's own notice (#327), in the order its step ran: the "N
    /// done, M skipped: reason" text a player sees in the Tool section, so a mostly-skipped
    /// rectangle is obvious even several steps into one `act` call. Empty for a call with no
    /// `designate` or `build` step, or where one left no notice to show.
    pub notices: Vec<StepNotice>,
    pub error: Option<ActError>,
    pub observe: Observation,
}

/// One step's own notice, from [`Host::act`]'s `notices` (#327): `step` indexes the same
/// `steps` array `ActError::step` would, so an agent can tell which designate or build it
/// belongs to even when several ran in the one call.
#[derive(Clone, Debug, Serialize)]
pub struct StepNotice {
    pub step: usize,
    pub notice: String,
}

/// Which step of an [`Host::act`] call failed, and why (`Host::plan_step`'s own reason: an
/// unknown tech, a building the Build modal doesn't offer, a tile off the map, a settler by a
/// name nobody has, or a `keys` script that doesn't parse or asks for a tick).
#[derive(Clone, Debug, Serialize)]
pub struct ActError {
    pub step: usize,
    pub reason: String,
}

/// A plain character key, unmodified (`keys::char_key`'s own rule for a lower-case letter).
fn char_key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn enter_key() -> KeyEvent {
    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
}

/// A cursor walk from `from` to `to`, x then y: Shift-steps (`input::SHIFT_STEP`, 10 tiles) for
/// as much of the distance as they cover, then single steps for the rest, so no walk needs more
/// keys than it has to and none ever needs an F-key (docs/design/agent-play.md, "Action").
fn walk_keys(from: Pos, to: Pos) -> Vec<KeyEvent> {
    let mut keys = Vec::new();
    push_axis(&mut keys, to.x - from.x, KeyCode::Right, KeyCode::Left);
    push_axis(&mut keys, to.y - from.y, KeyCode::Down, KeyCode::Up);
    keys
}

fn push_axis(keys: &mut Vec<KeyEvent>, delta: i32, positive: KeyCode, negative: KeyCode) {
    let code = if delta >= 0 { positive } else { negative };
    let mut remaining = delta.unsigned_abs();
    let shift_step = input::SHIFT_STEP.unsigned_abs();
    for _ in 0..remaining / shift_step {
        keys.push(KeyEvent::new(code, KeyModifiers::SHIFT));
    }
    remaining %= shift_step;
    keys.extend(std::iter::repeat_n(KeyEvent::new(code, KeyModifiers::NONE), remaining as usize));
}

/// `Down` or `Up`, one per row, from `start` to `target` (the Build modal's list and the Nation
/// screen's roster are both flat, so this always lands exactly: `crate::build::step` and
/// `crate::nation::step` only ever clamp at either end, never partway, and `target` is always a
/// valid index of the same list).
fn step_rows(start: usize, target: usize) -> Vec<KeyEvent> {
    let (code, n) = if target >= start {
        (KeyCode::Down, target - start)
    } else {
        (KeyCode::Up, start - target)
    };
    std::iter::repeat_n(KeyEvent::new(code, KeyModifiers::NONE), n).collect()
}

/// `Left`/`Right` to `target`'s column, then `Up`/`Down` to its row within it, one key per card
/// (`crate::research::step`'s own rule: a column move is sign-only and a row move can clamp to
/// a shorter column, which only matters while still crossing columns). Replaying
/// `crate::research::step` here, the same function the screen's own arrows call, means the path
/// this finds is one the screen would take too, clamps included.
fn research_nav_keys(
    view: &fn_ui::research::ScreenView,
    start: crate::research::Cursor,
    target: crate::research::Cursor,
) -> Vec<KeyEvent> {
    let mut keys = Vec::new();
    let mut at = start;
    while at.0 != target.0 {
        let dx = if target.0 > at.0 { 1 } else { -1 };
        at = crate::research::step(view, at, dx, 0);
        keys.push(KeyEvent::new(
            if dx > 0 { KeyCode::Right } else { KeyCode::Left },
            KeyModifiers::NONE,
        ));
    }
    while at.1 != target.1 {
        let dy = if target.1 > at.1 { 1 } else { -1 };
        at = crate::research::step(view, at, 0, dy);
        keys.push(KeyEvent::new(
            if dy > 0 { KeyCode::Down } else { KeyCode::Up },
            KeyModifiers::NONE,
        ));
    }
    keys
}

/// One column of research cards as `screen {"research"}` reports them. The TEACHINGS column's
/// Choose and More rows are left out (they are `teachings`). `crate::research::card_word`, not
/// `TechState::label`: every card's own row carries the short word ("Locked", or "Target" for the
/// chosen tech); the longer sentence (`label`, "Needs prereqs") only shows for whichever card the
/// cursor is on, under the grid (#320, "Observation containment").
fn tech_card_views(cards: Vec<fn_ui::research::TechCard>) -> Vec<TechCardView> {
    cards
        .into_iter()
        .filter(fn_ui::research::TechCard::is_tech)
        .map(|c| TechCardView {
            state: crate::research::card_word(&c).to_owned(),
            name: c.name,
            cost: c.cost,
            unlock: c.unlock,
            needs: c.needs,
            closed: c.closed,
            items: c.items,
            bill: c.bill,
            steps: c.steps,
        })
        .collect()
}

/// What [`Host::act`] records in the run log for one step (the mockup's own "designate harvest
/// 6x4 at (86,60)" style, docs/design/agent-play.md, "Watching").
fn step_label(step: &ActionStep) -> String {
    match step {
        ActionStep::Designate { tool, from, to, .. } => {
            let (w, h) = ((to.x - from.x).abs() + 1, (to.y - from.y).abs() + 1);
            format!("designate {} {w}x{h} at ({},{})", tool.name(), from.x, from.y)
        }
        ActionStep::Build { building, from, to } => {
            let (w, h) = ((to.x - from.x).abs() + 1, (to.y - from.y).abs() + 1);
            format!("build {building} {w}x{h} at ({},{})", from.x, from.y)
        }
        ActionStep::Select { name: Some(name), .. } => format!("select {name}"),
        ActionStep::Select { x: Some(x), y: Some(y), .. } => format!("select ({x},{y})"),
        ActionStep::Select { .. } => "select".to_owned(),
        ActionStep::Research { tech } => format!("research {tech}"),
        ActionStep::Cursor { x, y } => format!("cursor ({x},{y})"),
        ActionStep::Keys { script } => format!("keys {script}"),
        ActionStep::Gate { x, y } => format!("place gate at ({x},{y})"),
        ActionStep::CancelGate => "withdraw gate site".to_owned(),
        ActionStep::KeepTeaching { tech } => format!("keep teaching {tech}"),
        ActionStep::Recipe { x, y, recipe } => format!("set ({x},{y}) to {recipe}"),
    }
}

/// `thing` in a few words, for [`Host::look`]'s legend: the actual unit's name for
/// [`Thing::Unit`] (`pos`'s own occupant, since the cell's `Thing` only keeps its nation), the
/// display name for a building or item, "-" for [`Thing::Ground`] (nothing on top; `ground`
/// already names what's under it).
fn describe_thing(session: &Session, thing: &Thing, pos: Pos) -> String {
    let defs = &session.defs;
    let nation = session.nation();
    match thing {
        Thing::Avatar { .. } => "the Avatar".to_owned(),
        Thing::Unit { .. } => session
            .unit_name_at(pos)
            .map(|name| format!("settler ({name})"))
            .unwrap_or_else(|| "settler".to_owned()),
        Thing::Beast { beast, .. } => format!("beast ({})", defs.beast(*beast).name),
        Thing::Ghost { building, free } => {
            let name = defs.building(*building).display_name(nation);
            format!("{name} ghost ({})", if *free { "fits" } else { "blocked" })
        }
        Thing::Occupied { building, n } => {
            format!("{} ({n} inside)", defs.building(*building).display_name(nation))
        }
        Thing::Plot(stage) => format!("farm plot ({stage:?})"),
        Thing::Building { building, .. } => {
            defs.building(*building).display_name(nation).to_owned()
        }
        Thing::GateStage(stage_id) => format!("Harmony Gate ({stage_id})"),
        Thing::Site { building, .. } => {
            format!("{} (site)", defs.building(*building).display_name(nation))
        }
        Thing::Item(item) => defs.item(*item).name.clone(),
        Thing::Flame => "flame".to_owned(),
        Thing::EarthTent => "camp shelter".to_owned(),
        Thing::AirShield => "air shield".to_owned(),
        Thing::Sapling => "sapling".to_owned(),
        Thing::Spirit => "friendly spirit".to_owned(),
        Thing::Link => "link line".to_owned(),
        Thing::Flow(dir) => format!("goods passing across ({dir:?})").to_lowercase(),
        Thing::Camp { trader: true, .. } => "traders".to_owned(),
        Thing::Camp { trader: false, .. } => "traders' camp".to_owned(),
        Thing::RestingResource(r) => format!("{} (resting)", defs.resource(*r).name),
        Thing::Resource(r) => defs.resource(*r).name.clone(),
        Thing::Ground => "-".to_owned(),
    }
}

/// `ground` in a few words: the biome's name, or the terrain's own.
pub(crate) fn describe_ground(session: &Session, ground: Ground) -> String {
    match ground {
        Ground::Terrain(t) => format!("{t:?}").to_lowercase(),
        Ground::Biome(id) => session.defs.biome(id).name.clone(),
    }
}

/// One mark's kind, as [`Host::look`]'s `marks` names it (this crate's `map` module doc comment
/// lists every kind).
pub(crate) fn describe_mark(mark: &Mark) -> String {
    match mark {
        Mark::Cursor => "cursor",
        Mark::Footprint => "footprint",
        Mark::Harvest => "harvest",
        Mark::Standing => "standing",
        Mark::Sowing => "sowing",
        Mark::Clear => "clear",
        Mark::Bend => "bend",
        Mark::Build => "build",
        Mark::Stockpile => "stockpile",
        Mark::Dragged(_) => "dragged",
        Mark::Within(_) => "within",
        Mark::Ghost { .. } => "ghost",
        Mark::Door { .. } => "door",
        Mark::Wet => "wet",
        Mark::Warm => "warmth",
        Mark::Powered => "powered",
        Mark::FootReach => "foot reach",
        Mark::Sheltered => "sheltered",
        Mark::Irrigated => "irrigated",
        Mark::Rain => "rain",
        Mark::AvatarAccent => "avatar",
    }
    .to_owned()
}

/// Assigns one character per distinct description, for the whole session (kept on [`Host`] as
/// [`Host::char_pool`], not rebuilt per call, #332): preferring each description's own `--ascii`
/// glyph (so [`Host::look`]'s `things` and `ground` read as the frame does, #320's "Map-cell
/// equality"), and only falling back to a pool character on the rare ascii collision -- two
/// different descriptions sharing one glyph, which colour alone would tell apart
/// (docs/design/agent-play.md, "Frames and keys"). Once a description has a character it keeps
/// it for the rest of the session, whatever else later shares a region with it -- so the legend
/// reads the same call after call -- and no two descriptions are ever given the same character,
/// so a single response's legend (built from the subset of this session's assignments its own
/// region touches) never collides either (docs/design/agent-play.md, "The map").
#[derive(Default)]
struct CharPool {
    by_description: BTreeMap<String, char>,
    used: BTreeSet<char>,
}

/// Printable ASCII, cheapest and least ambiguous characters first; `?` once the pool runs out
/// (an agent's region would need more than this many distinct things or grounds at once, which
/// no bundled map comes close to).
const POOL: &str =
    "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()[]{};:'\"\\|/~`+=_<>";

impl CharPool {
    /// `preferred` is the glyph `style_cell` would actually draw for `description`; used as is
    /// unless an earlier, different description already claimed it this session, in which case
    /// the next free pool character stands in instead. Either way, once `description` has a
    /// character this returns the same one for the rest of the session.
    fn char_for(&mut self, description: &str, preferred: char) -> char {
        if let Some(&ch) = self.by_description.get(description) {
            return ch;
        }
        let ch = if !self.used.contains(&preferred) {
            preferred
        } else {
            POOL.chars().find(|c| !self.used.contains(c)).unwrap_or('?')
        };
        self.by_description.insert(description.to_owned(), ch);
        self.used.insert(ch);
        ch
    }
}

// ------------------------------------------------------------------------------------------
// Reads, as data (serde-serializable, built only from fn_ui's view models, the map's cell
// look and the renderer, #315's acceptance criteria)
// ------------------------------------------------------------------------------------------

/// What one [`Event`] is about: the same categories [`Host::end_turn`]'s own doc comment names
/// as worth stopping for -- every [`fn_ui::alerts::Kind`] `Entry::worth_stopping` ever answers
/// `true` for, mapped 1:1 except `Bend`, which only ever reaches here failed (a finished one
/// is routine and never worth stopping, #377) and so becomes [`Self::BendFailed`] -- plus
/// [`Self::Need`], a need flag shown for the first time this session, which isn't an alert at
/// all. docs/design/agent-scripting.md, "`run_script`": "Event kinds are the alert kinds plus
/// needs".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Death,
    Arrival,
    Tech,
    Endeavor,
    Season,
    Stockpile,
    BendFailed,
    Need,
    /// A caravan made camp, found nowhere to, left, or a deal or request was done (#1115): the
    /// Traders alerts, which never stop a turn.
    Caravan,
}

impl EventKind {
    /// The same word [`EventKind`]'s own `snake_case` serde form uses (`"death"`, `"need"`,
    /// ...): for building the wake report's own `since_start.events` counts without a JSON
    /// round trip.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Death => "death",
            Self::Arrival => "arrival",
            Self::Tech => "tech",
            Self::Endeavor => "endeavor",
            Self::Season => "season",
            Self::Stockpile => "stockpile",
            Self::BendFailed => "bend_failed",
            Self::Need => "need",
            Self::Caravan => "caravan",
        }
    }
}

/// One line of [`Host`]'s own persistent event log (`Host::events_since`): what `end_turn`
/// stopped for, or would have, turn-tagged -- not reset or rotated for the life of a `Host`, so
/// a script's own `events()` can always say "since the script started" (#478).
#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub turn: u32,
    pub kind: EventKind,
    pub text: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Observation {
    pub turn: u32,
    pub clock: String,
    pub season: Option<String>,
    pub tool: String,
    pub notice: String,
    pub people: PeopleView,
    pub research: ResearchView,
    pub stores: Vec<StoreView>,
    /// How full the stockpiles are (#509): `fn_ui::view::stockpile_capacity`, unrelated to any
    /// one item -- it's the other half of "we're low" vs "we're full and the haulers have
    /// stopped" that `stores`' own counts alone can't answer.
    pub stockpile: StockpileView,
    pub endeavor: Option<EndeavorView>,
    pub cursor: CursorView,
    pub alerts: Vec<String>,
    /// Why the turn-run that produced this reading stopped early: `"new alert: ..."` or
    /// `"need flag: ... first shown"` ([`Host::end_turn`]'s own doc comment). `None` from a bare
    /// `observe` (nothing ran), and `None` from `end_turn` too when every requested turn ran
    /// with nothing to report -- never left unset while `alerts` is empty, so an early stop
    /// can't look silent.
    pub stopped: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PeopleView {
    pub total: usize,
    pub activity: BTreeMap<String, usize>,
    pub needs: BTreeMap<String, usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResearchView {
    pub label: String,
    pub pool: String,
    pub rate: String,
    /// The rows under the panel's Research row (`panel::research_notes`, #1098): the front
    /// tech's bill while it is short ("Waiting for 6 Steel", "Tool 3/8 on the way"), then the
    /// condition it waits on ("Waiting: 3 Fire residents (2 live here)"). Left out when the
    /// panel shows none: a research bar stuck at 100% read as "nobody is studying" without it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StoreView {
    pub name: String,
    pub count: u32,
}

impl From<fn_ui::view::StoreRow> for StoreView {
    fn from(row: fn_ui::view::StoreRow) -> Self {
        Self { name: row.name, count: row.count }
    }
}

/// `fn_ui::view::StockpileCapacity`'s own JSON shape (#509): `tiles` designated as a stockpile
/// zone, `used` of them currently holding something, and `cap`, the per-tile limit every one
/// shares (`defs.jobs.stockpile_stack`, the same number a tile's own tooltip divides by).
#[derive(Clone, Copy, Debug, Serialize)]
pub struct StockpileView {
    pub tiles: u32,
    pub used: u32,
    pub cap: u32,
}

impl From<fn_ui::view::StockpileCapacity> for StockpileView {
    fn from(c: fn_ui::view::StockpileCapacity) -> Self {
        Self { tiles: c.tiles, used: c.used, cap: c.cap }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct EndeavorView {
    pub name: String,
    pub count: String,
    pub line: String,
    pub next: Vec<String>,
}

/// [`Host::can_build`]'s own result: whether a building would be designated there, and why not
/// when it wouldn't.
#[derive(Clone, Debug, Serialize)]
pub struct CanBuildView {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CursorView {
    pub x: i32,
    pub y: i32,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MapView {
    pub x: i32,
    pub y: i32,
    pub w: u16,
    pub h: u16,
    pub things: Vec<String>,
    pub ground: Vec<String>,
    pub legend: BTreeMap<String, String>,
    pub marks: Vec<MarkView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MarkView {
    pub x: i32,
    pub y: i32,
    pub kinds: Vec<String>,
}

/// One on-map cell, from [`Host::cells`]: the same `thing` and `ground` text [`Host::look`]'s
/// own legend would decode its glyph to, and the same mark kind names.
#[derive(Clone, Debug, Serialize)]
pub struct CellView {
    pub x: i32,
    pub y: i32,
    pub thing: String,
    pub ground: String,
    pub marks: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "screen", rename_all = "lowercase")]
pub enum ScreenView {
    Nation(NationScreenView),
    Research(ResearchScreenView),
    Endeavor(EndeavorScreenView),
    Log(LogScreenView),
    Help(HelpScreenView),
    Build(BuildScreenView),
    Bend(BendScreenView),
    Good(GoodScreenView),
    Planner(PlannerScreenView),
    Traders(TradersScreenView),
}

/// `screen {"traders"}` (#1115): the Traders screen's own page. `camped` is whether a caravan is
/// camped now; then `name`, `leaves` ("6:10 left", when it goes) and `offers` (its deals, then
/// its request, one per slot) say what it offers, each with how many times it was taken and,
/// while taken and not done, how much is delivered of its cost (`under_way`). With none camped,
/// `away` says when the next is due.
#[derive(Clone, Debug, Serialize)]
pub struct TradersScreenView {
    pub camped: bool,
    pub name: String,
    pub leaves: String,
    pub offers: Vec<TraderOfferView>,
    pub tea: Option<String>,
    pub away: Option<String>,
}

/// One slot of a visit, as the Traders screen words it.
#[derive(Clone, Debug, Serialize)]
pub struct TraderOfferView {
    pub slot: u8,
    pub request: bool,
    pub name: String,
    pub give: String,
    pub get: String,
    pub taken: String,
    pub stores: String,
    pub under_way: Option<String>,
    pub can_take: bool,
    pub can_cancel: bool,
}

impl From<fn_ui::trade::OfferRow> for TraderOfferView {
    fn from(o: fn_ui::trade::OfferRow) -> Self {
        Self {
            slot: o.slot,
            request: o.request,
            name: o.name,
            give: o.give,
            get: o.get,
            taken: o.taken,
            stores: o.stores,
            under_way: o.under_way,
            can_take: o.can_take,
            can_cancel: o.can_cancel,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct NationScreenView {
    pub nation: String,
    pub population: usize,
    pub clock: String,
    pub groups: Vec<(String, Vec<String>)>,
    pub stores: Vec<StoreView>,
    pub traits: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResearchScreenView {
    pub columns: Vec<Vec<TechCardView>>,
    /// The lost teachings (#744): drafts waiting, kept and lost teachings, and how many are
    /// left to find. Left out until the first teaching scroll is read, as the screen's own
    /// TEACHINGS column is (owner #734).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub teachings: Option<TeachingsView>,
    /// The From newcomers page (#938), once the Harmony Gate stands: one column per other
    /// nation that has something to teach, then FUSIONS, as `Tab` shows them. Left out before
    /// the gate, when the screen has no second page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newcomers: Option<Vec<NewcomerColumnView>>,
}

/// One column of `screen {"research"}`'s `newcomers` (#938).
#[derive(Clone, Debug, Serialize)]
pub struct NewcomerColumnView {
    /// The column's header: "FIRE: 2 here" (that nation's residents), or "FUSIONS".
    pub title: String,
    pub cards: Vec<TechCardView>,
}

/// `screen {"research"}`'s `teachings` (#744).
#[derive(Clone, Debug, Serialize)]
pub struct TeachingsView {
    /// Drafts waiting for a pick, oldest first: the LOST TEACHING box shows the first, and
    /// `keep_teaching` answers only from it.
    pub offers: Vec<TeachingOfferView>,
    /// Teachings kept, by name: ordinary techs from then on, in the TEACHINGS column.
    pub kept: Vec<String>,
    /// Teachings lost for the rest of the game, by name.
    pub lost: Vec<String>,
    /// Teachings no draft has offered yet that one still could (`? 2 more to find`).
    pub more_to_find: usize,
}

/// One pending draft: where its scroll was read, and each teaching as the box's `Keep` row.
#[derive(Clone, Debug, Serialize)]
pub struct TeachingOfferView {
    pub hall: String,
    pub teachings: Vec<TeachingChoiceView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TeachingChoiceView {
    pub name: String,
    pub cost: String,
    pub unlock: String,
    /// The sim's reason it might not pay yet ("Needs: Known on the road", "No master yet.").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// [`TeachingsView`] for `session`, or `None` before any teaching scroll is read
/// (`fn_ui::teaching::summary`).
fn teachings_view(session: &Session) -> Option<TeachingsView> {
    let v = fn_ui::teaching::summary(session)?;
    Some(TeachingsView {
        offers: v
            .offers
            .into_iter()
            .map(|o| TeachingOfferView {
                hall: o.hall,
                teachings: o
                    .keeps
                    .into_iter()
                    .map(|k| TeachingChoiceView {
                        name: k.name,
                        cost: k.cost,
                        unlock: k.unlock,
                        reason: k.reason,
                    })
                    .collect(),
            })
            .collect(),
        kept: v.kept,
        lost: v.lost,
        more_to_find: v.more_to_find,
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct TechCardView {
    pub name: String,
    pub cost: u32,
    pub state: String,
    pub unlock: String,
    /// Names of its prereqs not yet known, comma-separated; empty once `state` isn't "Locked"
    /// (`fn_ui::research::TechCard::needs`, #338). Keeps `screen {"research"}` at parity with
    /// what a locked card's own row now says in the frame, instead of a dash that only
    /// confirming -- by researching each candidate and rechecking -- would explain.
    pub needs: String,
    /// `Closed: you chose Metal City` for a school option that can no longer be chosen
    /// (`fn_ui::research::closed_reason`); left out for every other tech.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub closed: String,
    /// The items its bill asks for besides points, "8 Tool" (`TechCard::items`, the card's own
    /// "+ 8 Tool" row); left out for a tech with none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub items: String,
    /// Delivered against needed while the bill is started or the tech is queued, "Tool 3/8"
    /// (`TechCard::bill`); left out otherwise.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bill: String,
    /// For each bill item stores hold none of, the first step still missing before the city
    /// can make it, as the detail strip says it (`TechCard::steps`, #1098): "Steel: needs a
    /// Steelworks, from Steelworks research, which needs 3 Fire residents (0 live here)". Left
    /// out when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EndeavorScreenView {
    pub name: String,
    pub count: String,
    pub stage: String,
    /// What can be done with the gate now (#643), as the screen's own hint line: "Enter: choose a
    /// site for the gate" once Ready (the `gate` step), "X: withdraw the site" until work on it
    /// starts (the `cancel_gate` step). Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// The United City view (#442), once the gate stands: the people by nation and the next
    /// population milestone. Absent before; then `groups` is empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub united: Option<UnitedCityView>,
    pub groups: Vec<EndeavorGroupView>,
    /// The tasks of the gate stage under way (#1012, `fn_ui::endeavor::stage_tasks`): the Four
    /// Pillars, the Arch's beam lift. Absent when no stage with tasks is under way.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<StageTaskView>,
}

/// One task of the gate stage under way (#1012).
#[derive(Clone, Debug, Serialize)]
pub struct StageTaskView {
    pub name: String,
    /// Who may do it: "Earth Kingdom or Aang", "only Aang".
    pub who: String,
    /// Delivered of its cost, per item: "12/20 Stone".
    pub materials: Vec<String>,
    /// The chi its bend needs, and spends.
    pub chi: u32,
    pub done: bool,
    /// "done", "waits for the stage's work", "needs materials", "open: waits for a bender with
    /// 100 chi", "under way".
    pub status: String,
}

/// `screen {"endeavor"}` in the United City (#442).
#[derive(Clone, Debug, Serialize)]
pub struct UnitedCityView {
    pub population: usize,
    /// Each nation with a settler: (name, count).
    pub by_nation: Vec<(String, usize)>,
    /// The next population milestone; absent when the data has no more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_milestone: Option<u32>,
    /// Residents at each standing (#1026), as the City tab's STANDING lists them.
    pub standing: StandingView,
    /// The Goods tab (#1028): each wanted good and those made on the way, with its rates a
    /// minute (as the tab prints them), stores, what makes it here and who wants it.
    pub goods: Vec<GoodsRowView>,
    /// The City tab's SPIRITS (docs/design/spirits.md, #1030).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spirits: Option<SpiritsView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StandingView {
    pub notables: u32,
    pub citizens: u32,
    pub settlers: u32,
}

/// One row of the Goods tab. Rates are text, one decimal, as the tab prints them.
#[derive(Clone, Debug, Serialize)]
pub struct GoodsRowView {
    pub name: String,
    pub made: String,
    pub used: String,
    pub stores: u32,
    /// "Forge x2, Steelworks", or "nothing".
    pub made_at: String,
    /// "14 Fire Nation"; empty for a good made only on the way to a wanted one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub wanted_by: String,
    pub short: bool,
}

/// The balance with the spirits, its trend and what moved it most.
#[derive(Clone, Debug, Serialize)]
pub struct SpiritsView {
    pub balance: u32,
    /// "+1.5 a minute".
    pub trend: String,
    /// The two biggest terms: "Machines -2.5".
    pub terms: Vec<String>,
    /// The Spirit Portal's line once it's open: "The Spirit Portal is open: 3 friendly spirits
    /// wander the city."
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portal: Option<String>,
}

/// `screen {"good"}`: the good screen that's open (the Goods tab's `F` on a good, or the
/// planner's), as it shows it. Rates are text, one decimal.
#[derive(Clone, Debug, Serialize)]
pub struct GoodScreenView {
    pub name: String,
    pub stores: u32,
    pub source: String,
    pub made: String,
    pub used: String,
    /// MAKING NOW: "2 Deep Mines", its rate a minute and a note.
    pub making: Vec<FlowLineView>,
    /// USING.
    pub using: Vec<FlowLineView>,
    /// The ways to get more, in the screen's order; the pointer's is `chosen`.
    pub ways: Vec<WayView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FlowLineView {
    pub label: String,
    pub per_min: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct WayView {
    pub label: String,
    pub adds: String,
    pub costs: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked: Option<String>,
    pub chosen: bool,
}

/// `screen {"planner"}`: the pipeline planner that's open (#1029), as it lays the chain out:
/// raw goods' makers first, the goal last. Rates are text, one decimal.
#[derive(Clone, Debug, Serialize)]
pub struct PlannerScreenView {
    pub goal: String,
    pub per_min: String,
    /// "By machine, in the Lightning Station's yard" or "By hand".
    pub how: String,
    pub steps: Vec<PlanStepView>,
    /// Raw goods hauled from stores: the good, its rate in all, and each machine's part.
    pub from_stores: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlanStepView {
    pub machine: String,
    pub made: String,
    pub per_min: String,
    pub needed: u32,
    /// "80%".
    pub busy: String,
    pub built: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked: Option<String>,
    pub inputs: Vec<PlanInputView>,
    /// Whether the planner's pointer is on it.
    pub chosen: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlanInputView {
    pub name: String,
    pub per_min: String,
    /// The machine it comes from, or "stores".
    pub from: String,
    /// "touching", "haulers" or "from stores".
    pub travel: String,
    /// What keeps a hauled input's machines apart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EndeavorGroupView {
    pub heading: String,
    pub signs: Vec<SignRowView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SignRowView {
    pub name: String,
    pub met: bool,
    pub hint: Option<String>,
    pub value: String,
    /// The masters sign's own line, naming who has mastered and who is closest (#347). `None`
    /// for every other sign.
    pub closest: Option<String>,
    /// The scrolls sign's own list (`fn_ui::endeavor::FoundScroll`, #403): what the Endeavor
    /// screen lists under the sign, in the same order and state. Empty for every other sign, and
    /// for this one until something is marked or charted.
    pub found: Vec<FoundScrollView>,
}

/// One row of the scrolls sign's list, as the screen prints it
/// (`"  {name} - {distance} - {status}"`).
#[derive(Clone, Debug, Serialize)]
pub struct FoundScrollView {
    pub name: String,
    pub distance: String,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct LogScreenView {
    pub lines: Vec<String>,
}

/// `screen {"build"}` (#327): the Build modal's own list (`fn_ui::build::picker_rows`), in the
/// same order it draws them.
#[derive(Clone, Debug, Serialize)]
pub struct BuildScreenView {
    pub rows: Vec<BuildRowView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BuildRowView {
    pub name: String,
    /// "1x1" or "2x2" (`BuildingDef::footprint`): what `build {building, from, to}`'s rectangle
    /// has to cover.
    pub size: String,
    /// What it costs, as the list's cost column says it ("5 Wood"), locked or not.
    pub cost: String,
    pub locked: bool,
    /// The tech that unlocks it, as the list's needs column says it; empty once it can be built.
    pub needs: String,
}

/// `screen {"bend"}` (#586): the Bend tool banner's content (`fn_ui::bend::view`), in `B`'s own
/// order. Only abilities the settlement can use now (the banner never names a locked one), and
/// nothing about targets or where to bend.
#[derive(Clone, Debug, Serialize)]
pub struct BendScreenView {
    pub abilities: Vec<BendRowView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BendRowView {
    /// The name the banner badge shows, and what `designate {tool: "bend", ability}` takes.
    pub name: String,
    /// The Tool row's count beside it: "20 benders", "2 adepts", "no master".
    pub casters: String,
    /// The ability the banner names now.
    pub current: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct HelpScreenView {
    pub rows: Vec<HelpRowView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct HelpRowView {
    pub group: String,
    pub keys: String,
    pub what: String,
}

/// What [`Host::press_keys`] did: how many of the script's keys were pressed and how many were
/// refused ([`Host::refuses`]), in the order they appeared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PressResult {
    pub pressed: usize,
    pub refused: usize,
}

// ------------------------------------------------------------------------------------------
// The run log
// ------------------------------------------------------------------------------------------

/// One thing [`Host`] did, in order (#315's acceptance criteria): a key script (with the
/// `label` and `note` the caller gave it), a `look` or an `inspect` (kept for a watcher's
/// attention ghosts, #319, though they play back as nothing), or a completed turn.
#[derive(Clone, Debug, PartialEq)]
enum LogEntry {
    Keys { keys: Vec<KeyEvent>, label: Option<String>, note: Option<String> },
    Look { x: i32, y: i32, w: u16, h: u16 },
    Inspect { x: i32, y: i32 },
    Turn { index: u32, tick: u64 },
}

/// Every [`LogEntry`] a [`Host`] has made, plus enough of how it started to replay it
/// (`RunLog::to_keys_script`): a seed and a nation are a [`Host::new`] call away from a fresh
/// session, and the keys and ticks since are the rest of the game (docs/design/agent-play.md,
/// "Determinism: a run is a seed plus keys and `<tick N>`s").
#[derive(Clone, Debug, PartialEq)]
pub struct RunLog {
    pub seed: u64,
    pub nation: Nation,
    entries: Vec<LogEntry>,
}

impl RunLog {
    fn new(seed: u64, nation: Nation) -> Self {
        Self { seed, nation, entries: Vec::new() }
    }

    fn push(&mut self, entry: LogEntry) {
        self.entries.push(entry);
    }

    /// How many entries of each kind the log holds, for tests: (keys scripts, looks, inspects,
    /// turns).
    #[cfg(test)]
    fn counts(&self) -> (usize, usize, usize, usize) {
        let mut c = (0, 0, 0, 0);
        for e in &self.entries {
            match e {
                LogEntry::Keys { .. } => c.0 += 1,
                LogEntry::Look { .. } => c.1 += 1,
                LogEntry::Inspect { .. } => c.2 += 1,
                LogEntry::Turn { .. } => c.3 += 1,
            }
        }
        c
    }

    /// The run as a `--keys` script (docs/design/agent-play.md, "Racing", `fn_agent keys`):
    /// every key actually pressed, in order, and `<tick N>` for each turn run
    /// (`turn_seconds × TICKS_PER_SECOND`, the same ticks `end_turn` ran). `look` and `inspect`
    /// leave nothing to replay: `Shell::key` has no equivalent for either.
    pub fn to_keys_script(&self, turn_seconds: u32) -> String {
        let ticks = turn_seconds * TICKS_PER_SECOND;
        let mut tokens = Vec::new();
        for entry in &self.entries {
            match entry {
                LogEntry::Keys { keys, .. } => tokens.extend(keys.iter().map(|&k| key_token(k))),
                LogEntry::Turn { .. } => tokens.push(format!("<tick {ticks}>")),
                LogEntry::Look { .. } | LogEntry::Inspect { .. } => {}
            }
        }
        tokens.join(" ")
    }

    /// Every entry as a [`LogLine`], in the order [`Host`] made them (not including the header,
    /// which is [`Host::header`]): the shape a run log's lines after the first take
    /// (docs/design/agent-play.md, "Racing": "Run log"), that `fn_tui --watch` (#319) reads back
    /// and `fn_agent serve` (#317, #324) writes as it goes (`fn_agent::tools::Tools` diffs
    /// against this on every tool call, so it never has its own copy of what to log).
    pub fn lines(&self) -> Vec<LogLine> {
        self.entries.iter().map(LogLine::from).collect()
    }

    /// The whole run log as JSON Lines: `header`'s own line, then [`Self::lines`], one JSON
    /// object a line. What a watcher reads (`fn_tui --watch`, #319), and the shape `fn_agent
    /// serve` (#317, #324) writes incrementally rather than all at once.
    pub fn to_jsonl(&self, header: &RunLogHeader) -> String {
        let mut out = String::new();
        out.push_str(&serde_json::to_string(&LogLine::Header(header.clone())).unwrap());
        out.push('\n');
        for line in self.lines() {
            out.push_str(&serde_json::to_string(&line).unwrap());
            out.push('\n');
        }
        out
    }
}

impl From<&LogEntry> for LogLine {
    fn from(entry: &LogEntry) -> Self {
        match entry {
            LogEntry::Keys { keys, label, note } => LogLine::Keys {
                keys: keys.iter().map(|&k| key_token(k)).collect::<Vec<_>>().join(" "),
                label: label.clone(),
                note: note.clone(),
            },
            LogEntry::Look { x, y, w, h } => LogLine::Look { x: *x, y: *y, w: *w, h: *h },
            LogEntry::Inspect { x, y } => LogLine::Inspect { x: *x, y: *y },
            LogEntry::Turn { index, tick } => LogLine::Turn { index: *index, tick: *tick },
        }
    }
}

/// The `--keys` token for `key` (the inverse of `keys::named_key`/`char_key`): round-trips every
/// key [`Host::press_keys`] can actually send, since those all came from `keys::parse` in the
/// first place.
pub(crate) fn key_token(key: KeyEvent) -> String {
    let (ctrl, shift) = (
        key.modifiers.contains(KeyModifiers::CONTROL),
        key.modifiers.contains(KeyModifiers::SHIFT),
    );
    match key.code {
        KeyCode::Char(c) if ctrl => format!("<c-{}>", c.to_ascii_lowercase()),
        // A plain character already carries Shift through its case (`keys::char_key`).
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "<enter>".to_owned(),
        KeyCode::Esc => "<esc>".to_owned(),
        KeyCode::BackTab => "<s-tab>".to_owned(),
        KeyCode::Tab if shift => "<s-tab>".to_owned(),
        KeyCode::Tab => "<tab>".to_owned(),
        KeyCode::Up => named_token("up", shift),
        KeyCode::Down => named_token("down", shift),
        KeyCode::Left => named_token("left", shift),
        KeyCode::Right => named_token("right", shift),
        KeyCode::PageUp => "<pgup>".to_owned(),
        KeyCode::PageDown => "<pgdn>".to_owned(),
        KeyCode::Home => "<home>".to_owned(),
        KeyCode::End => "<end>".to_owned(),
        KeyCode::Backspace => "<bs>".to_owned(),
        KeyCode::Delete => "<del>".to_owned(),
        KeyCode::Insert => "<ins>".to_owned(),
        KeyCode::F(n) => format!("<f{n}>"),
        other => format!("<{other:?}>"),
    }
}

fn named_token(name: &str, shift: bool) -> String {
    if shift { format!("<s-{name}>") } else { format!("<{name}>") }
}

// ------------------------------------------------------------------------------------------
// Referee
// ------------------------------------------------------------------------------------------

/// The privileged read agent-play.md planned (#318) and `fn_agent score` uses (#525,
/// docs/design/agent-hillclimb.md, "Where it's computed"): replay a run log to a horizon and
/// score the world it reached with `fn_sim::score::Scorecard::compute`.
///
/// This is the one place outside `end_turn` and `prelude` that reads `World` directly, which the
/// parity lint allows by name (`xtask/src/lint.rs`) -- and the lint refuses the word `referee` in
/// every `crates/agent/src/` file but `scorecard.rs`, the `fn_agent score` command, so no MCP
/// tool handler can reach any of this. A score is for the end of an attempt, not a number the
/// agent plays live (the doc's "Parity: when the agent sees it"), and `observe` carries none of
/// it (`crates/agent/tests/scorecard.rs` checks).
///
/// It never touches a live game: [`score`] builds its own `Host` from a log's header, so it can
/// run beside an attempt, or long after it.
pub mod referee {
    use fn_sim::score::{ScoreDef, Scorecard};
    use fn_sim::world::{Event, SeasonEvent, SeasonEventKind, TICKS_PER_SECOND};
    use fn_ui::view::{Status, need_word, unit_view};

    use super::{Host, LogLine, RunLogHeader};

    /// The score module itself, so a caller can name `Scorecard`, `ScoreDef` and the rest
    /// without a `fn_sim` dependency of its own.
    pub use fn_sim::score;

    /// The People row's Warn words, which `fn_ui::view::need_word` gives a need below its `low`
    /// and above half of it: the mild flags `[Reported::mild]` is indexed by. The severe words
    /// (Starving, Parched, Exhausted, Dying) are what the care half scores.
    pub const MILD_WORDS: [&str; 4] = ["Hungry", "Thirsty", "Tired", "Hurt"];

    /// How wide an idle-share window is, in minutes: the balance harness's own
    /// (`fn_sim::balance`'s `IDLE_WINDOW_MINUTES`), so a run's idle share lines up with par's.
    pub const IDLE_WINDOW_MINUTES: u64 = 15;

    /// What replaying a log to its horizon found.
    #[derive(Debug, Clone, PartialEq)]
    pub struct Replay {
        /// `Scorecard::compute` on the world at the horizon (`past_horizon` is always false).
        pub card: Scorecard,
        /// Game seconds one turn covers (the log header's).
        pub turn_seconds: u32,
        pub ticks_per_turn: u32,
        /// The world's tick before the first turn: 0, or the end of a scenario's prelude.
        pub start_tick: u64,
        /// The horizon in turns: the caller's, or the log's own last turn.
        pub horizon_turns: u32,
        /// Turns replayed: `horizon_turns`, or fewer if the log stopped sooner.
        pub played_turns: u32,
        /// How many `Turn` lines the whole log has, past the horizon too.
        pub log_turns: u32,
        /// How many of the log's lines were replayed (the horizon cuts the rest off), so a
        /// caller reading the same lines (script churn) cuts at the same place.
        pub lines_used: usize,
        /// The `End` line's reason, if the log has one.
        pub end_reason: Option<String>,
        /// Reported-only values, sampled once per `Turn` line while replaying.
        pub reported: Reported,
    }

    impl Replay {
        /// The turn at whose end `tick` was first seen: 0 for the start, else the turn that
        /// ran it.
        pub fn turn_of(&self, tick: u64) -> u32 {
            let ticks = u64::from(self.ticks_per_turn.max(1));
            (tick.saturating_sub(self.start_tick)).div_ceil(ticks) as u32
        }
    }

    /// The values the scorecard reports but doesn't score. Sampled at the end of every replayed
    /// turn (a 20 s slice), so they are as fine as a player looking once a turn.
    #[derive(Debug, Clone, PartialEq)]
    pub struct Reported {
        /// Settler-turns sampled: the denominator of `mild`.
        pub settler_samples: u64,
        /// Settler-turns showing each of [`MILD_WORDS`] (the Avatar is left out, as in care).
        pub mild: [u64; 4],
        /// `World::harm_events` up to the horizon.
        pub harm_events: u32,
        /// Food in stores per head as each winter began (to the nearest turn), in order.
        pub winter_food: Vec<WinterFood>,
        /// Idle units over all units, per [`IDLE_WINDOW_MINUTES`] of game time, from minute 0.
        pub idle_windows: Vec<IdleWindow>,
        /// Research is idle from here to the horizon: nothing queued at the end of the last
        /// sampled turn, and at every turn since. `None` while research is still going.
        pub research_idle: Option<ResearchIdle>,
        /// One reading per replayed turn, in order (#570): what the People row, the stores and
        /// the idle count showed at the end of it, for `test_governor`'s trace.
        pub turns: Vec<TurnSample>,
        /// Every death up to the horizon, in order (#570): the alert a player is shown, with
        /// the turn it landed on.
        pub deaths: Vec<DeathNote>,
    }

    /// The end of one turn, as a player would read it (#570).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct TurnSample {
        /// Everyone alive, the Avatar too.
        pub people: u32,
        /// Food in stores.
        pub food: u32,
        /// Units with no task.
        pub idle: u32,
        /// Settlers whose People row shows trouble with each need, the milder word or the
        /// severe one: Hungry or Starving, Thirsty or Parched, Tired or Exhausted, Hurt or
        /// Dying (the Avatar is left out, as in [`Reported::mild`]).
        pub hungry: u32,
        pub thirsty: u32,
        pub tired: u32,
        pub hurt: u32,
    }

    /// A death, as the alert says it (#570): "Kiluk died of starvation".
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DeathNote {
        /// The turn whose end first showed it.
        pub turn: u32,
        pub name: String,
        /// The alert's own word: "starvation", "dehydration", ...
        pub cause: &'static str,
    }

    impl Reported {
        /// The share (0..=1) of settler-turns showing `MILD_WORDS[i]`.
        pub fn mild_share(&self, i: usize) -> f64 {
            if self.settler_samples == 0 {
                0.0
            } else {
                self.mild[i] as f64 / self.settler_samples as f64
            }
        }
    }

    /// Food in stores as a winter began.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct WinterFood {
        pub year: u64,
        /// The turn whose end first showed the new season.
        pub turn: u32,
        pub food: u32,
        /// Everyone alive, the Avatar too (the balance harness's own divisor).
        pub people: u32,
    }

    impl WinterFood {
        pub fn per_head(&self) -> f64 {
            if self.people == 0 { 0.0 } else { f64::from(self.food) / f64::from(self.people) }
        }
    }

    /// One 15-minute window's idle tally.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct IdleWindow {
        pub idle: u32,
        pub total: u32,
    }

    impl IdleWindow {
        pub fn share(&self) -> f64 {
            if self.total == 0 { 0.0 } else { f64::from(self.idle) / f64::from(self.total) }
        }
    }

    /// Research went idle.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ResearchIdle {
        pub from_turn: u32,
        /// Every tech the nation can learn was known when it went idle.
        pub tree_done: bool,
    }

    /// Replays `lines` (a log made against `header`) into a fresh `Host`, the way
    /// `Host::resume` does, but stops before the first `Turn` line past `horizon` turns
    /// (`None`: the log's own last turn, so everything is replayed), then scores the world with
    /// `score` at that horizon.
    ///
    /// A horizon past the log's end scores the run at the turns it reached, against the full
    /// horizon: the same as running to its end and stopping. Errors are `Host::resume`'s (a
    /// log made against different data, a line that won't replay) or a score file that doesn't
    /// fit the bundled endeavor.
    pub fn score(
        header: &RunLogHeader,
        lines: &[LogLine],
        horizon: Option<u32>,
        score: &ScoreDef,
    ) -> Result<Replay, String> {
        let mut host = Host::rebuild(header)?;
        score.check(host.shell.defs()).map_err(|e| e.to_string())?;
        let log_turns = lines.iter().filter(|l| matches!(l, LogLine::Turn { .. })).count() as u32;
        let horizon_turns = horizon.unwrap_or(log_turns);
        let ticks_per_turn = host.ticks_per_turn();
        let start_tick = host.tick();
        let score_start = host.score_start().clone();

        let mut sampler = Sampler::default();
        let mut played = 0u32;
        let mut used = 0usize;
        for line in lines {
            let is_turn = matches!(line, LogLine::Turn { .. });
            if is_turn && played >= horizon_turns {
                break;
            }
            host.replay_line(line)?;
            used += 1;
            if is_turn {
                played += 1;
                sampler.sample(&host, played, u64::from(ticks_per_turn));
            }
        }

        let horizon_ticks = start_tick + u64::from(horizon_turns) * u64::from(ticks_per_turn);
        let session = &host.app().session;
        let card =
            Scorecard::compute(&session.world, &session.defs, score, &score_start, horizon_ticks);
        if card.past_horizon {
            return Err(format!(
                "replayed to tick {} but the horizon is tick {horizon_ticks}",
                card.world_tick
            ));
        }
        let harm_events = session
            .world
            .events()
            .iter()
            .filter(|e| matches!(e, Event::Harm(_)) && e.tick() <= horizon_ticks)
            .count() as u32;
        let end_reason = super::run_end_reason(lines).map(str::to_owned);
        Ok(Replay {
            card,
            turn_seconds: header.turn_seconds,
            ticks_per_turn,
            start_tick,
            horizon_turns,
            played_turns: played,
            log_turns,
            lines_used: used,
            end_reason,
            reported: Reported {
                settler_samples: sampler.settler_samples,
                mild: sampler.mild,
                harm_events,
                winter_food: sampler.winter_food,
                idle_windows: sampler.idle,
                research_idle: sampler.research_idle,
                turns: sampler.turns,
                deaths: sampler.deaths,
            },
        })
    }

    /// Scores a live `host` as it stands, with its horizon at the tick it has reached: what
    /// [`score`] finds by replaying the log `host` has written (`horizon: None`). For tests that
    /// hold a run's two paths against each other; a live game is scored the same way the
    /// balance harness scores one, by `Scorecard::compute`.
    pub fn live(host: &Host, score: &ScoreDef) -> Scorecard {
        let session = &host.app().session;
        Scorecard::compute(
            &session.world,
            &session.defs,
            score,
            host.score_start(),
            session.world.tick,
        )
    }

    /// The par of a log's start (#572, docs/design/agent-hillclimb.md, "Tracks: what is
    /// comparable"): what `fn_sim::autoplay::Economy` scores from the same start at the same
    /// horizon, as `fn_sim::balance::par` computes it. It is a yardstick of one kind only: a stock
    /// scripted opening that reads `World` directly (it scrolls out to `SCROLL_RADIUS` tiles, for
    /// one, which a player has to discover). It is not a target a fair player should hit, and not
    /// a ceiling.
    #[derive(Debug, Clone, PartialEq)]
    pub struct ParRun {
        /// `Scorecard::compute` on the opening's world at the horizon.
        pub card: Scorecard,
        /// The horizon in turns the opening was played to.
        pub horizon_turns: u32,
        pub ticks_per_turn: u32,
    }

    impl ParRun {
        /// The turn at whose end `tick` was first seen, counted from turn 0 (the same rule as
        /// [`Replay::turn_of`]).
        pub fn turn_of(&self, tick: u64) -> u32 {
            let ticks = u64::from(self.ticks_per_turn.max(1));
            (tick.saturating_sub(self.card.start_tick)).div_ceil(ticks) as u32
        }
    }

    /// The par for the start `header` describes, scored at `horizon_turns` turns past turn 0.
    ///
    /// The start is the one [`Host::rebuild`] builds from the same header: no `site` is
    /// `World::new` on the default map, a `site` is `World::found` on the `map_size` survey, and a
    /// prelude runs first ([`fn_sim::balance::par_start`] and `par`). A test holds this to that
    /// (`par_starts_from_the_world_an_agent_plays`). It plays the opening on a world of its own and
    /// never touches a live game; it takes tens of seconds at a 540-turn horizon, which is why
    /// `fn_agent` caches the result (`fn_agent::par`).
    pub fn par(
        header: &RunLogHeader,
        horizon_turns: u32,
        score: &ScoreDef,
    ) -> Result<ParRun, String> {
        use fn_sim::balance::{ParOpening, ParPrelude, ParTrack};
        let defs = fn_sim::Defs::bundled();
        score.check(&defs).map_err(|e| e.to_string())?;
        let track = ParTrack {
            seed: header.seed,
            nation: header.nation,
            preset: header.difficulty.clone(),
            map_size: header.map_size.clone(),
            site: header.site,
            prelude: header.prelude.map(|p| ParPrelude {
                opening: match p.opening {
                    super::PreludeOpening::Economy => ParOpening::Economy,
                    super::PreludeOpening::EconomyBranchFirst => ParOpening::EconomyBranchFirst,
                    super::PreludeOpening::EconomyUnited => ParOpening::EconomyUnited,
                    super::PreludeOpening::Republic => ParOpening::Republic,
                    super::PreludeOpening::Opening => ParOpening::Opening,
                },
                minutes: p.minutes,
            }),
            horizon_turns: u64::from(horizon_turns),
            turn_seconds: header.turn_seconds,
        };
        let card = fn_sim::balance::par(&track, &defs, score)?;
        Ok(ParRun { card, horizon_turns, ticks_per_turn: header.ticks_per_turn })
    }

    /// The world [`par`] starts from, before any opening plays: for the test that holds it to
    /// the world a [`Host`] built from the same header starts on.
    #[cfg(test)]
    pub(super) fn par_start_world(header: &RunLogHeader) -> Result<fn_sim::World, String> {
        use fn_sim::balance::ParTrack;
        let track = ParTrack {
            seed: header.seed,
            nation: header.nation,
            preset: header.difficulty.clone(),
            map_size: header.map_size.clone(),
            site: header.site,
            prelude: None,
            horizon_turns: 0,
            turn_seconds: header.turn_seconds,
        };
        fn_sim::balance::par_start(&track, &fn_sim::Defs::bundled())
    }

    /// The per-turn samples behind [`Reported`].
    #[derive(Default)]
    struct Sampler {
        settler_samples: u64,
        mild: [u64; 4],
        /// How many of `World::events` earlier turns already looked at (#605: one cursor for
        /// the deaths and the season changes alike).
        events_seen: usize,
        winter_food: Vec<WinterFood>,
        idle: Vec<IdleWindow>,
        research_idle: Option<ResearchIdle>,
        turns: Vec<TurnSample>,
        deaths: Vec<DeathNote>,
    }

    /// The word the death alert uses for `cause` (`fn_ui::alerts`: "Kiluk died of starvation").
    fn death_word(cause: fn_sim::needs::DeathCause) -> &'static str {
        use fn_sim::needs::DeathCause;
        match cause {
            DeathCause::Starvation => "starvation",
            DeathCause::Dehydration => "dehydration",
            DeathCause::Exhaustion => "exhaustion",
            DeathCause::Exposure => "exposure",
            DeathCause::Injury => "injuries",
            DeathCause::Sickness => "sickness",
        }
    }

    impl Sampler {
        /// Looks at the world at the end of turn `turn`; `turn_ticks` is one turn's ticks.
        fn sample(&mut self, host: &Host, turn: u32, turn_ticks: u64) {
            let session = &host.app().session;
            let (world, defs) = (&session.world, &session.defs);

            let mut trouble = [0u32; 4];
            for unit in world.units.iter().filter(|u| u.is_settler()) {
                self.settler_samples += 1;
                let needs = unit_view(session, unit).needs;
                for need in &needs {
                    if need.status != Status::Ok
                        && let Some(i) = ["Hunger", "Thirst", "Energy", "Health"]
                            .iter()
                            .position(|&l| l == need.label)
                    {
                        trouble[i] += 1;
                    }
                }
                for need in needs {
                    if need.status == Status::Warn
                        && let Some(word) = need_word(need.label, need.status)
                        && let Some(i) = MILD_WORDS.iter().position(|&w| w == word)
                    {
                        self.mild[i] += 1;
                    }
                }
            }
            let events = world.events();
            for ev in &events[self.events_seen.min(events.len())..] {
                match ev {
                    Event::Death(d) => self.deaths.push(DeathNote {
                        turn,
                        name: d.name.clone(),
                        cause: death_word(d.cause),
                    }),
                    Event::Season(SeasonEvent {
                        kind: SeasonEventKind::Changed { season },
                        ..
                    }) if defs.seasons.seasons[*season].winter => {
                        self.winter_food.push(WinterFood {
                            year: world.year(defs),
                            turn,
                            food: world.stored_food(defs),
                            people: world.population() as u32,
                        });
                    }
                    _ => {}
                }
            }
            self.events_seen = events.len();

            // The window the turn just run fell in, by the world's own clock (a prelude's ticks
            // count, as they do in the balance harness).
            let started = world.tick.saturating_sub(turn_ticks);
            let minute = started / u64::from(TICKS_PER_SECOND) / 60;
            let window = (minute / IDLE_WINDOW_MINUTES) as usize;
            if self.idle.len() <= window {
                self.idle.resize(window + 1, IdleWindow { idle: 0, total: 0 });
            }
            let idle =
                world.units.iter().filter(|u| !u.is_beast() && u.task().is_none()).count() as u32;
            self.idle[window].idle += idle;
            self.idle[window].total += world.population() as u32;
            self.turns.push(TurnSample {
                people: world.population() as u32,
                food: world.stored_food(defs),
                idle,
                hungry: trouble[0],
                thirsty: trouble[1],
                tired: trouble[2],
                hurt: trouble[3],
            });

            let research = world.research();
            if research.queue().is_empty() {
                if self.research_idle.is_none() {
                    let tree_done = world.tree_techs(defs).all(|(id, _)| research.is_known(id));
                    self.research_idle = Some(ResearchIdle { from_turn: turn, tree_done });
                }
            } else {
                self.research_idle = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use fn_sim::world::Command;
    use fn_sim::{Nation, Terrain};
    use fn_ui::tools::ability_for_nation;

    use super::*;
    use crate::state::BANNER_HEIGHT;

    fn host(nation: Nation) -> Host {
        Host::new(7, nation, None, None, None, false).unwrap()
    }

    /// #751: an `economy_united` prelude ends with the gate standing, and the cache keeps it so.
    #[test]
    fn an_economy_united_prelude_starts_in_a_united_city() {
        let dir = std::env::temp_dir().join(format!("fn_tui_united_{}", std::process::id()));
        let prelude = Prelude { opening: PreludeOpening::EconomyUnited, minutes: 2.0 };
        let start = || host(Nation::Earth);
        assert!(!start().app().session.world.united());
        let played = start().with_prelude_cached_in(prelude, None, "test");
        assert!(played.app().session.world.united());
        let _ = start().with_prelude_cached_in(prelude, Some(&dir), "test");
        let cached = start().with_prelude_cached_in(prelude, Some(&dir), "test");
        assert!(cached.app().session.world.united(), "the cached world is a United City");
        let save = |h: &Host| h.app().session.world.save(&h.app().session.defs).unwrap();
        assert!(save(&played) == save(&cached));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The prelude cache (`prelude::run_with`): a start loaded from the cache is the same game
    /// as one played from scratch -- the same world, the same first screen and observation, and
    /// the same game a few turns on. A short prelude stands in for an hour: the cache keeps
    /// whatever world the prelude ends on, so the length doesn't change what is checked.
    #[test]
    fn a_cached_prelude_starts_the_same_game_as_a_played_one() {
        let dir = std::env::temp_dir().join(format!("fn_tui_prelude_{}", std::process::id()));
        let prelude = Prelude { opening: PreludeOpening::Economy, minutes: 2.0 };
        let start = || {
            Host::new(7, Nation::Water, Some("small".into()), Some("normal".into()), None, false)
                .unwrap()
        };
        let mut played = start().with_prelude_cached_in(prelude, None, "test");
        let mut kept = start().with_prelude_cached_in(prelude, Some(&dir), "test");
        let files: Vec<_> = std::fs::read_dir(dir.join("preludes").join("test")).unwrap().collect();
        assert_eq!(files.len(), 1, "the played prelude is kept, and only that");
        let mut cached = start().with_prelude_cached_in(prelude, Some(&dir), "test");

        let save = |h: &Host| h.app().session.world.save(&h.app().session.defs).unwrap();
        let json = |o: &Observation| serde_json::to_string(o).unwrap();
        assert!(save(&played) == save(&cached), "the cached world is the played one");
        assert_eq!(cached.tick(), played.tick());
        assert_eq!(cached.score_start(), played.score_start());
        for host in [&mut kept, &mut cached] {
            assert_eq!(json(&host.observe()), json(&played.observe()));
            assert_eq!(host.frame(120, 40), played.frame(120, 40));
        }
        let later = json(&played.end_turn(6));
        assert_eq!(json(&cached.end_turn(6)), later, "and plays on the same");
        assert!(save(&played) == save(&cached));

        // An unknown build (no git) can't vouch for its code, so it keeps nothing.
        let _ = start().with_prelude_cached_in(prelude, Some(&dir), "unknown");
        assert!(!dir.join("preludes").join("unknown").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A plain `Shell::for_args` game, the same shape `Host::new` builds, for round-trip tests
    /// to replay a key script against.
    fn fresh_shell(nation: Nation) -> Shell {
        let args = Args {
            seed: Some(7),
            nation: Some(nation),
            frame: false,
            size: cli::DEFAULT_SIZE,
            ticks: 0,
            keys: Vec::new(),
            ascii: false,
            ansi: false,
            color: None,
            embark: false,
            start: None,
            map_size: None,
            rough: false,
            difficulty: None,
            fast: false,
            scenario: None,
            watch: None,
            pace: None,
            at: None,
            record: None,
            fps: None,
        };
        Shell::for_args(&args, cli::DEFAULT_SIZE, None, 0).unwrap()
    }

    /// Asserts `replay` (a [`fresh_shell`] that has played `script`, #316's acceptance
    /// criteria) ends up with the same frame and the same command log as `h`: the proof that
    /// `h`'s named action really is nothing but the keys in `script`.
    fn assert_same_as_key_script(h: &mut Host, nation: Nation, script: &str) {
        let mut replay = fresh_shell(nation);
        replay.play(&keys::parse(script).unwrap());
        let size = (100, 40);
        let want = to_text(&render_shell(&mut replay, &h.palette, size));
        let got = h.frame(size.0, size.1);
        assert_eq!(got, want, "{script}");
        let (Mode::Game(replay_app), Mode::Game(host_app)) = (&replay.mode, &h.shell.mode) else {
            panic!("both are games");
        };
        assert_eq!(
            replay_app.session.world.command_log(),
            host_app.session.world.command_log(),
            "{script}"
        );
    }

    #[test]
    fn a_new_host_starts_a_game_not_embark_or_the_title_screen() {
        let h = host(Nation::Earth);
        assert!(matches!(h.shell.mode, Mode::Game(_)));
        assert_eq!(h.observe().turn, 0);
    }

    /// `frame` clamps a size below the renderer's own minimum up to it (#334) instead of
    /// rendering `draw::too_small_text`'s one-line notice: an `h: 2` request still draws the
    /// whole game, at 80x24 (`layout::MIN_WIDTH`/`MIN_HEIGHT`).
    #[test]
    fn frame_clamps_a_too_small_size_up_to_the_renderers_minimum_instead_of_rendering_a_notice() {
        let mut h = host(Nation::Earth);
        assert_eq!(Host::clamp_frame_size(80, 2), (layout::MIN_WIDTH, layout::MIN_HEIGHT));
        assert_eq!(Host::clamp_frame_size(1, 1), (layout::MIN_WIDTH, layout::MIN_HEIGHT));
        assert_eq!(Host::clamp_frame_size(120, 40), (120, 40), "big enough: untouched");
        let text = h.frame(80, 2);
        assert!(!text.contains("Terminal too small"), "{text}");
        assert_eq!(text, h.frame(layout::MIN_WIDTH, layout::MIN_HEIGHT));
    }

    #[test]
    fn observe_reports_the_people_and_the_tool() {
        let h = host(Nation::Earth);
        let obs = h.observe();
        assert_eq!(obs.people.total, 6, "a new game's starting settlers");
        assert_eq!(obs.tool, "Select");
        assert!(obs.alerts.is_empty());
    }

    /// #572: par is the score of a stock opening on the world an agent plays, not on another kind
    /// of start. The world `referee::par` begins from is, tick for tick and field for field, the
    /// one a `Host` made from the same header begins on, with no site (`World::new`, the default
    /// start #582 fixed) and with one (`World::found`).
    #[test]
    fn par_starts_from_the_world_an_agent_plays() {
        let defs = fn_sim::Defs::bundled();
        let size = defs.embark.map_size("small").unwrap();
        let survey = fn_sim::embark::Survey::new(&fn_sim::embark::Survey::config(42, size), &defs);
        let site = survey.default_site(&defs);
        for (seed, site) in [(7, None), (42, None), (42, Some((site.x, site.y)))] {
            let h = Host::new(
                seed,
                Nation::Water,
                Some("small".into()),
                Some("normal".into()),
                site,
                false,
            )
            .unwrap();
            // The save text is the whole world: map, units, stores, streams.
            let played = h.app().session.world.save(&defs).unwrap();
            let par = referee::par_start_world(&h.header()).unwrap().save(&defs).unwrap();
            assert!(played == par, "seed {seed}, site {site:?}: the two worlds differ");
        }
    }

    /// `observe().stockpile` (#509) is `fn_ui::view::stockpile_capacity`'s own numbers, straight
    /// through: zero tiles designated on a fresh game, and `cap` matches the data regardless.
    #[test]
    fn observe_reports_stockpile_capacity_with_no_zone_designated_yet() {
        let h = host(Nation::Earth);
        let obs = h.observe();
        assert_eq!((obs.stockpile.tiles, obs.stockpile.used), (0, 0));
        assert_eq!(obs.stockpile.cap, h.app().session.defs.jobs.stockpile_stack);
    }

    /// Designating a stockpile tile through `act` (the same path a player's `p` key takes) is
    /// reflected in the very next `observe().stockpile.tiles` -- an agent doesn't have to count
    /// `cells()` marks itself to know how much room it just made.
    #[test]
    fn observe_reports_stockpile_capacity_after_designating_a_zone() {
        let mut h = host(Nation::Water);
        let at = Pos::new(30, 30);
        let tile = h.app_mut().session.world.map.get_mut(at).unwrap();
        tile.terrain = fn_sim::Terrain::Land;
        tile.resource = None;
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Stockpile,
            from: Coord { x: at.x, y: at.y },
            to: Coord { x: at.x, y: at.y },
            standing: false,
            ability: None,
            caster: None,
        }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert!(
            result.notices[0].notice.starts_with("designate stockpile: 1 done"),
            "{:?}",
            result.notices
        );
        let obs = h.observe();
        assert_eq!(obs.stockpile.tiles, 1);
        assert_eq!(obs.stockpile.used, 0, "nothing stored on it yet");
    }

    #[test]
    fn pressing_a_tool_key_changes_the_tool_and_is_logged() {
        let mut h = host(Nation::Earth);
        let result =
            h.press_keys("h", Some("harvest".into()), Some("switch to Harvest".into())).unwrap();
        assert_eq!(result, PressResult { pressed: 1, refused: 0 });
        assert_eq!(h.observe().tool, "Harvest");
        assert_eq!(h.log.counts(), (1, 0, 0, 0));
    }

    #[test]
    fn press_keys_refuses_a_tick_token_outright() {
        let mut h = host(Nation::Earth);
        let err = h.press_keys("h <tick 5>", None, None).unwrap_err();
        assert!(err.contains("end_turn"), "{err}");
        // Nothing ran: not even the `h` before the refused token.
        assert_eq!(h.observe().tool, "Select");
    }

    /// Space, +, -, ., Ctrl+C and F5/F6/F9 are refused, and refusing changes nothing (#315's
    /// acceptance criteria). R, 1-4 and q no longer mean anything (#655): they are pressed and
    /// do nothing, with no prompt opened.
    #[test]
    fn the_listed_keys_are_refused_and_change_nothing() {
        let mut h = host(Nation::Earth);
        let before = h.frame(40, 20);
        let script = "<space> + - . R 1 2 3 4 q <c-c> <f5> <f6> <f9>";
        let result = h.press_keys(script, None, None).unwrap();
        assert_eq!(result.pressed, 6, "{result:?}");
        assert_eq!(result.refused, 8, "{result:?}");
        assert_eq!(h.frame(40, 20), before);
        assert!(!h.shell.quit);
        assert_eq!(h.app().ui.prompt, None);
    }

    /// The Esc menu's Save…, Load…, New map…, Switch nation… and Quit… rows are refused too
    /// (`Enter` on any of them), while Resume and Key help still work. An agent can never open
    /// the menu itself (#327), so this drives `App::key` directly, as if the menu were already
    /// open (a loaded save can start mid-menu), to check the rows alone.
    #[test]
    fn the_esc_menus_save_load_and_quit_rows_are_refused() {
        let mut h = host(Nation::Earth);
        h.app_mut().key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(h.app().ui.modal, Some(Modal::Menu));
        for _ in 0..crate::menu::MenuRow::ALL.len() {
            let row = crate::menu::MenuRow::ALL[h.app().ui.menu_cursor];
            let result = h.press_keys("<enter>", None, None).unwrap();
            let refused = matches!(
                row,
                MenuRow::Save
                    | MenuRow::Load
                    | MenuRow::NewMap
                    | MenuRow::SwitchNation
                    | MenuRow::Quit
            );
            assert_eq!(result.refused, usize::from(refused), "{row:?}");
            if refused {
                assert_eq!(h.app().ui.modal, Some(Modal::Menu), "{row:?}: still open");
            }
            h.press_keys("<down>", None, None).unwrap();
        }
    }

    /// A bare `Esc` with nothing else open would, for a human, open the game menu and pause
    /// the clock; for an agent it's refused outright instead (#327), a no-op that changes
    /// nothing -- the menu is only a trap for an agent (every row but Resume and Key help is
    /// already refused above).
    #[test]
    fn a_bare_esc_with_nothing_open_is_refused_and_does_not_open_the_menu() {
        let mut h = host(Nation::Earth);
        let paused_before = h.app().session.clock.paused;
        let before = h.frame(40, 20);
        let result = h.press_keys("<esc>", None, None).unwrap();
        assert_eq!(result, PressResult { pressed: 0, refused: 1 });
        assert_eq!(h.app().ui.modal, None);
        assert_eq!(h.app().session.clock.paused, paused_before);
        assert_eq!(h.frame(40, 20), before);
    }

    /// `act`'s `keys` step refuses the same bare `Esc` `press_keys` does (#327): planned through
    /// `plan_keys` but then skipped by the same `refuses` check `act` already runs every
    /// pressed key through.
    #[test]
    fn act_keys_also_refuses_a_bare_esc_that_would_open_the_menu() {
        let mut h = host(Nation::Earth);
        let steps = vec![ActionStep::Keys { script: "<esc>".into() }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.keys, Vec::<String>::new());
        assert_eq!(h.app().ui.modal, None);
    }

    /// Once a tool has a corner set, or the Select bar has something selected, `Esc` still does
    /// its ordinary job instead of being refused: only the no-op case (nothing left to close)
    /// is special.
    #[test]
    fn esc_still_works_when_there_is_something_to_close() {
        let mut h = host(Nation::Earth);
        h.press_keys("h", None, None).unwrap(); // Harvest tool, no corner yet
        let result = h.press_keys("<esc>", None, None).unwrap();
        assert_eq!(result, PressResult { pressed: 1, refused: 0 });
        assert_eq!(h.observe().tool, "Select", "Esc with no corner leaves the tool");
        assert_eq!(h.app().ui.modal, None);
    }

    #[test]
    fn end_turn_runs_turn_seconds_of_ticks_and_counts_the_turn() {
        let mut h = host(Nation::Earth).with_turn_seconds(5);
        let obs = h.end_turn(1);
        assert_eq!(obs.turn, 1);
        assert_eq!(h.app().session.world.tick, 5 * u64::from(TICKS_PER_SECOND));
        assert_eq!(h.log.counts(), (0, 0, 0, 1));
    }

    #[test]
    fn end_turn_stops_early_once_a_need_flag_first_shows() {
        let mut h = host(Nation::Earth).with_turn_seconds(60);
        // Long enough for hunger to show, short enough it hasn't on the first turn either.
        let obs = h.end_turn(200);
        assert!(obs.turn >= 1 && obs.turn < 200, "{}", obs.turn);
        assert!(!obs.people.needs.is_empty(), "a need flag should have stopped it");
        let stopped = obs.stopped.expect("an early stop always says why");
        assert!(stopped.contains("need flag:"), "{stopped}");
    }

    /// A need flag that was already up when the call started, and that flickers off and back
    /// on inside the call's own window, never stops `end_turn` -- only something genuinely
    /// unseen in that window does (#331). Drives `run_one_turn` directly (needs set by hand
    /// between turns) rather than `end_turn` itself, so the flicker is exact and doesn't depend
    /// on the AI's own timing for when a need actually clears.
    #[test]
    fn first_new_flag_ignores_a_flag_that_already_showed_and_flickers() {
        // A colony where Thirsty is already up when the call starts (so it's in `seen` before
        // turn 1 runs at all, exactly as `end_turn` seeds it).
        let mut seen: BTreeSet<String> = ["Thirsty".to_owned()].into_iter().collect();

        // Turn 1: the flag clears (the colonist found water).
        assert_eq!(first_new_flag(&mut seen, vec![]), None);

        // Turn 2: it flickers back -- still not new, since it showed at the call's start.
        assert_eq!(
            first_new_flag(&mut seen, vec![("Thirsty".to_owned(), 1)]),
            None,
            "a flag that flickers back isn't new"
        );

        // Turn 3: a different need crossing its own threshold for the first time still stops.
        assert_eq!(
            first_new_flag(&mut seen, vec![("Hungry".to_owned(), 1)]),
            Some("Hungry".to_owned())
        );

        // Turn 4: and now that Hungry has shown once, it flickering too isn't new either.
        assert_eq!(first_new_flag(&mut seen, vec![]), None);
        assert_eq!(first_new_flag(&mut seen, vec![("Hungry".to_owned(), 1)]), None);
    }

    /// A need flag already up at the call's start doesn't stop `end_turn` even once, through
    /// the public API end to end (#331): the companion to the test above, which drives the
    /// flicker turn by turn.
    #[test]
    fn end_turn_runs_the_full_count_when_the_only_flag_already_showed() {
        let mut h = host(Nation::Earth).with_turn_seconds(1);
        let hungry = h.app().session.defs.needs.hunger.low - 1.0;
        h.app_mut().session.world.units[0].needs.hunger = hungry;
        let obs = h.end_turn(3);
        assert_eq!(obs.turn, 3, "a flag already showing at the start never stops it");
        assert_eq!(obs.stopped, None);
    }

    /// A truly new alert -- not a need flag -- still stops `end_turn` early, and
    /// `Observation::stopped` names it instead of leaving `alerts: []` to look silent (#331).
    #[test]
    fn end_turn_stops_on_a_new_alert_and_names_it() {
        let mut h = host(Nation::Earth).with_turn_seconds(1);
        // Already flagged (Starving, Dying) before the call starts, so those don't stop it;
        // the death that follows almost at once is a new alert instead.
        h.app_mut().session.world.units[1].needs.hunger = 0.0;
        h.app_mut().session.world.units[1].needs.health = 0.01;
        let obs = h.end_turn(5);
        assert!(obs.turn >= 1 && obs.turn < 5, "{}", obs.turn);
        let stopped = obs.stopped.expect("a death is a new alert, never silent");
        assert!(stopped.starts_with("new alert:") && stopped.contains("died of"), "{stopped}");
    }

    /// A settlement that bends a lot (Fire's Hearthflame, say) finishes several bends over a
    /// run and none of them stop it (#377): routine `Bend` alerts never counted toward
    /// `Observation::stopped`, only a death, an arrival, an endeavor event, a finished tech, a
    /// season event or a *failed* bend do.
    /// #511: only an `End` with nothing but a `Score` after it is the run's end.
    #[test]
    fn run_end_reason_is_the_last_end_unless_the_log_went_on() {
        let end = |reason: &str| LogLine::End { tick: 0, reason: reason.to_owned() };
        let turn = LogLine::Turn { index: 1, tick: 200 };
        let score = LogLine::Score {
            score: 1.0,
            progress: 1.0,
            care: 1.0,
            horizon: 1,
            attempt: None,
            champion: None,
            build: None,
        };
        assert_eq!(run_end_reason(&[]), None);
        assert_eq!(run_end_reason(&[turn.clone(), end("a")]), Some("a"));
        assert_eq!(run_end_reason(&[turn.clone(), end("a"), score.clone()]), Some("a"));
        assert_eq!(run_end_reason(&[end("a"), turn.clone()]), None, "a resumed session went on");
        assert_eq!(run_end_reason(&[end("a"), turn, end("b"), score]), Some("b"));
    }

    #[test]
    fn end_turn_runs_every_turn_despite_several_finished_bends() {
        let mut h = host(Nation::Fire).with_turn_seconds(5);
        let ability = ability_for_nation(&h.app().session.defs, Nation::Fire).unwrap();
        // Every unit kindles its own flame: several finished bends well inside the window below.
        let positions: Vec<_> = h.app().session.world.units.iter().map(|u| u.pos).collect();
        for pos in positions {
            h.app_mut().session.apply(Command::Bend { ability, pos }).unwrap();
        }
        let obs = h.end_turn(30);
        assert_eq!(obs.turn, 30, "finished bends alone should never cut a call short");
        assert_eq!(obs.stopped, None);
        let events: Vec<_> = h.app().session.world.bend_events().collect();
        assert!(events.len() > 1, "expected several finished bends, got {}", events.len());
        assert!(events.iter().all(|e| e.outcome == fn_sim::world::BendOutcome::Done));
    }

    /// Unlike a finished bend, a *failed* one still stops `end_turn` and names it (#377): the
    /// ground it targeted turns to rock before the channel completes.
    #[test]
    fn end_turn_stops_on_a_failed_bend_and_names_it() {
        let mut h = host(Nation::Fire).with_turn_seconds(1);
        let ability = ability_for_nation(&h.app().session.defs, Nation::Fire).unwrap();
        let pos = h.app().session.world.units[0].pos;
        h.app_mut().session.apply(Command::Bend { ability, pos }).unwrap();
        h.app_mut().session.world.map[pos].terrain = Terrain::Mountain;
        h.app_mut().session.world.map_changed();
        let obs = h.end_turn(20);
        assert!(obs.turn >= 1 && obs.turn < 20, "{}", obs.turn);
        let stopped = obs.stopped.expect("a failed bend is worth an agent's attention");
        assert!(stopped.starts_with("new alert:") && stopped.contains("failed"), "{stopped}");
    }

    /// The persistent event log (#478, `Host::events_since`) carries a failed bend as
    /// [`EventKind::BendFailed`], but never a merely finished one: the same "worth stopping"
    /// line `end_turn`'s own doc comment draws, reused by [`event_kind_for_alert`].
    #[test]
    fn events_since_carries_a_failed_bend_but_not_a_finished_one() {
        let mut h = host(Nation::Fire).with_turn_seconds(5);
        let ability = ability_for_nation(&h.app().session.defs, Nation::Fire).unwrap();
        let positions: Vec<_> = h.app().session.world.units.iter().map(|u| u.pos).collect();
        for pos in positions {
            h.app_mut().session.apply(Command::Bend { ability, pos }).unwrap();
        }
        let mark = h.event_mark();
        h.end_turn(30);
        let finished_events = h.events_since(mark);
        assert!(finished_events.is_empty(), "a finished bend is routine: {finished_events:?}");

        let pos = h.app().session.world.units[0].pos;
        h.app_mut().session.apply(Command::Bend { ability, pos }).unwrap();
        h.app_mut().session.world.map[pos].terrain = Terrain::Mountain;
        h.app_mut().session.world.map_changed();
        let mark = h.event_mark();
        h.end_turn(20);
        let events = h.events_since(mark);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, EventKind::BendFailed);
        assert!(events[0].text.contains("failed"), "{}", events[0].text);
    }

    /// A need flag shown for the first time this session becomes an [`EventKind::Need`] event,
    /// once -- not every turn it stays up, and not again later once it's cleared and flickers
    /// back (#478's own persistent tracking, `Host::needs_ever_seen`).
    #[test]
    fn events_since_carries_a_need_flag_first_shown_but_not_its_repeats() {
        let mut h = host(Nation::Earth).with_turn_seconds(1);
        let hungry = h.app().session.defs.needs.hunger.low - 1.0;
        h.app_mut().session.world.units[0].needs.hunger = hungry;
        let mark = h.event_mark();
        h.end_turn(5);
        let events = h.events_since(mark);
        let needs: Vec<_> = events.iter().filter(|e| e.kind == EventKind::Need).collect();
        assert_eq!(needs.len(), 1, "{events:?}");
        assert!(needs[0].text.contains("first shown"), "{}", needs[0].text);

        // Feeding the unit clears the flag, then it flickers back: still only counted once,
        // ever, for the life of this `Host`.
        h.app_mut().session.world.units[0].needs.hunger = 1.0;
        h.app_mut().session.world.units[0].needs.hunger = hungry;
        let mark = h.event_mark();
        h.end_turn(5);
        let repeats: Vec<_> =
            h.events_since(mark).into_iter().filter(|e| e.kind == EventKind::Need).collect();
        assert!(repeats.is_empty(), "a flag shown before never counts as new again: {repeats:?}");
    }

    /// `event_mark` lets a later caller read only what's new since it was taken, the same way a
    /// script's own `events()` only ever sees what happened since it started (#478).
    #[test]
    fn event_mark_only_sees_events_from_after_it_was_taken() {
        let mut h = host(Nation::Earth).with_turn_seconds(1);
        let hungry = h.app().session.defs.needs.hunger.low - 1.0;
        let before_mark = h.event_mark();
        h.app_mut().session.world.units[0].needs.hunger = hungry;
        h.end_turn(5);
        assert!(!h.events_since(before_mark).is_empty(), "the need flag shows from this mark");

        let after_mark = h.event_mark();
        assert!(h.events_since(after_mark).is_empty(), "nothing new yet from this later mark");
    }

    /// `Host::look`'s "blank tile" entry ("-", [`describe_thing`]'s `Thing::Ground` case) names
    /// whatever bare ground its call happens to see first, so the *named* ground that preferred
    /// glyph actually belongs to collides with it and falls back to a pool character (#332) --
    /// this is the real-world shape of the bug: at seed 7 Earth, a `look` from the map's corner
    /// sees water first, so "-" claims water's own glyph (`~`) and "water" itself is bumped to a
    /// fallback. Two overlapping regions with different contents -- one whose own corner is
    /// water, one whose corner is Plains instead, but which still has water somewhere in view --
    /// must still agree on "water"'s character: `CharPool` persisted on `Host` (not rebuilt each
    /// call) means the fallback "water" was given the first time is the one it keeps, rather
    /// than reverting to `~` just because this particular region's blank tile claimed something
    /// else.
    #[test]
    fn look_gives_a_shared_description_the_same_character_across_overlapping_regions() {
        let mut h = host(Nation::Earth);
        // The map's corner is water with nothing on it (confirmed for this seed): "-" claims
        // water's own glyph here, so "water" itself falls back to a pool character.
        let first = h.look(0, 0, 64, 40);
        assert_eq!(first.legend.get("~"), Some(&"-".to_owned()));
        let (water_char, _) = first
            .legend
            .iter()
            .find(|(_, d)| d.as_str() == "water")
            .expect("water is on screen and bumped off its own glyph");
        assert_ne!(water_char, "~", "water lost its own glyph to the blank-tile entry");

        // A different, overlapping region whose own corner is Plains, not water, so a fresh
        // `CharPool` would let "-" claim Plains's glyph here instead and hand "water" its real
        // glyph back. With `CharPool` kept on `Host`, "water" already has a character and keeps
        // it.
        let second = h.look(80, 18, 64, 40);
        let (water_char_2, _) = second
            .legend
            .iter()
            .find(|(_, d)| d.as_str() == "water")
            .expect("water is still somewhere in this region too");
        assert_eq!(
            water_char, water_char_2,
            "\"water\" got a different character in an overlapping region: {:?} vs {:?}",
            first.legend, second.legend
        );
    }

    #[test]
    fn look_stays_within_max_look_and_the_legend_has_no_collisions() {
        let mut h = host(Nation::Earth);
        let view = h.look(0, 0, 200, 200);
        assert_eq!((view.w, view.h), MAX_LOOK);
        assert_eq!(view.things.len(), MAX_LOOK.1 as usize);
        assert!(view.things.iter().all(|row| row.chars().count() == MAX_LOOK.0 as usize));
        let chars: Vec<char> = view.legend.keys().map(|k| k.chars().next().unwrap()).collect();
        assert_eq!(chars.len(), chars.iter().collect::<std::collections::BTreeSet<_>>().len());
        assert_eq!(h.log.counts(), (0, 1, 0, 0));
    }

    #[test]
    fn looks_things_glyph_matches_what_cell_look_decided() {
        let mut h = host(Nation::Earth);
        let from = h.app().session.world.units[0].pos;
        let view = h.look(from.x - 1, from.y - 1, 3, 3);
        // The settler is somewhere in this 3x3: its description names "settler" and isn't "-".
        let has_settler = view.legend.values().any(|d| d.contains("settler"));
        assert!(has_settler, "{:?}", view.legend);
    }

    #[test]
    fn inspect_reads_an_arbitrary_tile_without_moving_the_cursor() {
        let mut h = host(Nation::Earth);
        let cursor_before = h.app().ui.cursor;
        let elsewhere = Pos::new(cursor_before.x + 5, cursor_before.y + 5);
        let view = h.inspect(elsewhere.x, elsewhere.y);
        assert_eq!((view.x, view.y), (elsewhere.x, elsewhere.y));
        assert_eq!(h.app().ui.cursor, cursor_before, "inspect doesn't move the real cursor");
        assert_eq!(h.log.counts(), (0, 0, 1, 0));
    }

    /// `can_build` (#509) says a free land tile is fine, reuses the same `World::check_build`
    /// a `build` step's own confirm does to refuse a blocked one with the player's own words,
    /// names an unknown building and a locked one, and -- the acceptance criteria's own test --
    /// changes nothing at all: no key pressed, no `keys` line, the same `observe` before and
    /// after.
    #[test]
    fn can_build_judges_a_spot_the_same_way_a_build_step_would_and_touches_nothing() {
        let mut h = host(Nation::Earth);
        let at = Pos::new(30, 30);
        let tile = h.app_mut().session.world.map.get_mut(at).unwrap();
        tile.terrain = fn_sim::Terrain::Land;
        tile.resource = None;

        let before_obs = serde_json::to_value(h.observe()).unwrap();
        let before_lines = h.log().lines().len();

        let free = h.can_build("Bed", at.x, at.y);
        assert!(free.ok, "{free:?}");
        assert!(free.reason.is_none(), "{free:?}");

        let unknown = h.can_build("Not A Real Building", at.x, at.y);
        assert!(!unknown.ok);
        assert!(unknown.reason.unwrap().contains("Not A Real Building"));

        let rows = fn_ui::build::picker_rows(&h.app().session);
        let locked = rows.iter().find(|r| r.locked()).expect("a new game has a locked building");
        let locked_view = h.can_build(&locked.name, at.x, at.y);
        assert!(!locked_view.ok);
        assert_eq!(locked_view.reason, locked.requires.clone());

        // On a stockpile zone, the same way `World::check_build` refuses it for a real `build`
        // step (`fn_ui::build::describe_blocker`'s own words).
        let water = water_tile(&h);
        let on_water = h.can_build("Bed", water.x, water.y);
        assert!(!on_water.ok);
        assert_eq!(on_water.reason.as_deref(), Some("on water"));

        assert_eq!(serde_json::to_value(h.observe()).unwrap(), before_obs, "nothing changed");
        assert_eq!(h.log().lines().len(), before_lines, "no line was written");
    }

    #[test]
    fn can_build_off_the_map_is_refused_with_a_reason() {
        let h = host(Nation::Earth);
        let (w, hh) = h.app().session.map_size();
        let view = h.can_build("Bed", w, hh);
        assert!(!view.ok);
        assert!(view.reason.unwrap().contains("isn't on the map"));
    }

    /// The scrolls sign's list reaches an agent the way it reaches a player (#403): the
    /// `screen("endeavor")` rows are the view model's own, in the same state, and the `frame`
    /// tool (which draws the screen) prints exactly those rows. Both follow the one gate: closed
    /// (a Glide's ruin only) until `cartography` is known and a chart has finished, open after.
    #[test]
    fn the_scrolls_list_reaches_screen_and_frame_in_the_same_state_as_the_screen() {
        let mut h = host(Nation::Earth);
        let scroll = h.app().session.defs.resource_id("ancient_scroll").unwrap();
        let ruins = h.app().session.defs.resource_id("lost_ruins").unwrap();
        let anchor = h.app().session.world.settlement_anchor();
        let mut spots: Vec<Pos> = h
            .app()
            .session
            .world
            .map
            .iter()
            .filter(|(p, t)| {
                t.terrain == Terrain::Land
                    && t.resource.is_none()
                    && t.building.is_none()
                    && (3..=9).contains(&anchor.chebyshev(*p))
            })
            .map(|(p, _)| p)
            .collect();
        spots.sort_by_key(|p| (anchor.chebyshev(*p), p.y, p.x));
        let (marked, glide_ruin) = (spots[0], spots[1]);
        {
            let s = &mut h.app_mut().session;
            s.world.map[marked].resource = Some(scroll);
            s.world.map[glide_ruin].resource = Some(ruins);
            s.apply(Command::DesignateHarvest { pos: marked }).unwrap();
        }

        let scrolls = |h: &Host| match h.screen("endeavor").unwrap() {
            ScreenView::Endeavor(v) => v
                .groups
                .into_iter()
                .flat_map(|g| g.signs)
                .find(|s| s.name == "Ancient scrolls read")
                .unwrap(),
            other => unreachable!("{other:?}"),
        };
        let printed = |h: &mut Host| -> Vec<String> {
            h.press_keys("g", None, None).unwrap();
            let frame = h.frame(160, 50);
            h.press_keys("<esc>", None, None).unwrap();
            frame
                .lines()
                .filter(|l| l.contains(" tiles ") || l.contains(" here - "))
                .filter(|l| l.contains("Ancient Scroll -") || l.contains("Lost Ruins"))
                .map(|l| {
                    // The row's own text, between the screen's borders (`|`, or `│` in a
                    // non-ASCII frame).
                    let from = l.find("Lost Ruins").or_else(|| l.find("Ancient Scroll")).unwrap();
                    let row = &l[from..];
                    let end = row.find(['|', '│']).unwrap_or(row.len());
                    row[..end].trim().to_owned()
                })
                .collect()
        };
        let rows = |sign: &SignRowView| -> Vec<String> {
            sign.found
                .iter()
                .map(|f| format!("{} - {} - {}", f.name, f.distance, f.status))
                .collect()
        };

        // Closed: the Glide's ruin only, though a scroll is marked. Screen and frame agree, and
        // so does the hint.
        let sign = scrolls(&h);
        assert_eq!(rows(&sign).len(), 1, "{:?}", sign.found);
        assert!(sign.found[0].name.starts_with("Lost Ruins"));
        assert_eq!(printed(&mut h), rows(&sign));
        assert_eq!(
            sign.hint.as_deref(),
            Some("Bring scrolls to a study hall. Cartography charts ruins.")
        );

        // Open (cartography made cheap to learn, a finished chart written into the save): the
        // marked scroll joins the list, in the view model's order, in both. The mark comes off
        // while the world ticks for the research, or a settler would go and fetch the scroll.
        {
            let s = &mut h.app_mut().session;
            s.apply(Command::CancelHarvest { pos: marked }).unwrap();
            let cart = s.defs.tech_id("cartography").unwrap();
            s.defs.techs[cart.0 as usize].cost = 1;
            s.defs.techs[cart.0 as usize].prereqs.clear();
            s.apply(Command::SetResearch { tech: cart }).unwrap();
            for _ in 0..20_000 {
                if s.world.research().is_known(cart) {
                    break;
                }
                s.tick();
            }
            assert!(s.world.research().is_known(cart));
            let text = s.world.save(&s.defs).unwrap();
            let (header, world) = text.rsplit_once('\n').unwrap();
            // First in the event log (#605), on tick 0, so its ticks still never go down.
            let event = format!(
                "events:[Chart((tick:0,room:(x:3,y:1),kind:Found(pos:(x:{},y:{}),\
                 reachable:true))),",
                glide_ruin.x, glide_ruin.y
            );
            let world = world.replacen("events:[", &event, 1);
            s.world = fn_sim::World::load(&format!("{header}\n{world}"), &s.defs).unwrap();
            s.apply(Command::DesignateHarvest { pos: marked }).unwrap();
        }
        let sign = scrolls(&h);
        assert_eq!(sign.found.len(), 2, "{:?}", sign.found);
        assert!(sign.found.iter().any(|f| f.name == "Ancient Scroll" && f.status != "not marked"));
        assert_eq!(printed(&mut h), rows(&sign));
        assert_eq!(sign.hint.as_deref(), Some("Bring scrolls to a study hall"));
    }

    #[test]
    fn every_screen_name_resolves_and_an_unknown_one_errors() {
        let h = host(Nation::Earth);
        for name in ["nation", "research", "endeavor", "log", "help", "build", "bend"] {
            h.screen(name).unwrap();
        }
        assert!(h.screen("bogus").is_err());
    }

    /// `screen {"build"}` is the Build modal's own list (#327): every row's name, footprint
    /// size, cost and the tech a locked one needs, buildable rows first (#658).
    #[test]
    fn screen_build_matches_the_build_modals_own_rows() {
        let h = host(Nation::Earth);
        let ScreenView::Build(view) = h.screen("build").unwrap() else { panic!("not Build") };
        let rows = fn_ui::build::picker_rows(&h.app().session);
        assert_eq!(view.rows.len(), rows.len());
        for (got, row) in view.rows.iter().zip(&rows) {
            assert_eq!(got.name, row.name);
            assert_eq!(got.locked, row.locked());
            let (w, hh) = h.app().session.defs.building(row.id).footprint;
            assert_eq!(got.size, format!("{w}x{hh}"));
            assert_eq!(got.cost, row.price);
            assert_eq!(got.needs, row.tech.clone().unwrap_or_default());
        }
        // A new game always has at least one buildable thing (a bed).
        assert!(view.rows.iter().any(|r| r.name == "Bed" && !r.locked));
    }

    /// Replaying a run log's `to_keys_script` through a fresh `Shell::play` gives the same frame
    /// and command log (#315's acceptance criteria).
    #[test]
    fn replaying_the_run_log_gives_the_same_frame_and_command_log() {
        let mut h = host(Nation::Fire).with_turn_seconds(10);
        h.press_keys("h <right*3> <enter> <down*2> <enter>", None, None).unwrap();
        h.end_turn(2);
        h.look(0, 0, 10, 10);
        h.inspect(5, 5);
        h.press_keys("x", None, None).unwrap();

        let script = h.log().to_keys_script(h.turn_seconds);
        let steps = keys::parse(&script).unwrap();
        let args = Args {
            seed: Some(7),
            nation: Some(Nation::Fire),
            frame: false,
            size: cli::DEFAULT_SIZE,
            ticks: 0,
            keys: Vec::new(),
            ascii: false,
            ansi: false,
            color: None,
            embark: false,
            start: None,
            map_size: None,
            rough: false,
            difficulty: None,
            fast: false,
            scenario: None,
            watch: None,
            pace: None,
            at: None,
            record: None,
            fps: None,
        };
        let mut replay = Shell::for_args(&args, cli::DEFAULT_SIZE, None, 0).unwrap();
        replay.play(&steps);

        let size = (100, 40);
        let want = to_text(&render_shell(&mut replay, &h.palette, size));
        let got = h.frame(size.0, size.1);
        assert_eq!(got, want);

        let (Mode::Game(replay_app), Mode::Game(host_app)) = (&replay.mode, &h.shell.mode) else {
            panic!("both are games");
        };
        assert_eq!(replay_app.session.world.command_log(), host_app.session.world.command_log());
    }

    /// Two hosts given the same calls produce identical logs and frames (#315's acceptance
    /// criteria): determinism, since nothing here reads a clock.
    #[test]
    fn two_hosts_given_the_same_calls_agree() {
        let mut a = host(Nation::Water).with_turn_seconds(15);
        let mut b = host(Nation::Water).with_turn_seconds(15);
        for h in [&mut a, &mut b] {
            h.press_keys("p <right*4> <enter> <down*2> <enter>", Some("stockpile".into()), None)
                .unwrap();
            h.end_turn(3);
            h.look(2, 2, 8, 8);
            h.inspect(3, 3);
        }
        assert_eq!(a.log, b.log);
        assert_eq!(a.frame(80, 30), b.frame(80, 30));
    }

    // ----------------------------------------------------------------------------------------
    // Resuming a run log (#341)
    // ----------------------------------------------------------------------------------------

    /// Play a few turns, stop, then `Host::resume` from the header and lines so far: the
    /// resumed session's `observe` and frame match the one it left off at (#341's acceptance
    /// criteria), and it keeps playing from the same point rather than restarting.
    #[test]
    fn resuming_a_log_continues_from_the_same_observation_and_frame() {
        let mut h = host(Nation::Water).with_turn_seconds(10);
        h.press_keys("h <right*3> <enter> <down*2> <enter>", Some("harvest".into()), None).unwrap();
        h.end_turn(2);
        h.look(0, 0, 10, 10);
        h.inspect(5, 5);

        let header = h.header();
        let lines = h.log().lines();
        let mut resumed = Host::resume(&header, &lines).unwrap();

        let size = (100, 40);
        assert_eq!(
            serde_json::to_value(resumed.observe()).unwrap(),
            serde_json::to_value(h.observe()).unwrap(),
        );
        assert_eq!(resumed.frame(size.0, size.1), h.frame(size.0, size.1));
        assert_eq!(resumed.turn, h.turn);

        // Resuming isn't a snapshot: the resumed `Host` keeps playing from here, exactly as the
        // original would have.
        resumed.press_keys("x", None, None).unwrap();
        h.press_keys("x", None, None).unwrap();
        assert_eq!(resumed.frame(size.0, size.1), h.frame(size.0, size.1));
    }

    /// `Host::resume` refuses a log made against different data, the same message
    /// `watch::Watcher::new` gives (#324's rule applied here too).
    #[test]
    fn resume_refuses_a_mismatched_data_digest() {
        let h = host(Nation::Earth);
        let mut header = h.header();
        header.data_digest = header.data_digest.wrapping_add(1);
        let err = match Host::resume(&header, &h.log().lines()) {
            Ok(_) => panic!("a mismatched digest should be refused"),
            Err(e) => e,
        };
        assert!(err.contains("different data"), "{err}");
    }

    // ----------------------------------------------------------------------------------------
    // Action (#316)
    // ----------------------------------------------------------------------------------------

    #[test]
    fn act_designate_round_trips_with_its_key_script_and_designates_the_rectangle() {
        let mut h = host(Nation::Earth);
        let cursor = h.app().ui.cursor;
        let from = Pos::new(cursor.x + 2, cursor.y + 1);
        let to = Pos::new(from.x + 1, from.y + 1);
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Harvest,
            from: Coord { x: from.x, y: from.y },
            to: Coord { x: to.x, y: to.y },
            standing: false,
            ability: None,
            caster: None,
        }];
        let result = h.act(&steps, Some("wood for a bed".into()));
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.observe().tool, "Harvest");
        assert_eq!(h.log.counts(), (1, 0, 0, 0));

        let script = result.keys.join(" ");
        assert_eq!(script, "h <right> <right> <down> <enter> <right> <down> <enter>");
        assert_same_as_key_script(&mut h, Nation::Earth, &script);
    }

    /// `designate {tool: clear}` (docs/design/clearing.md, #411/#426) lowers to `e` plus the
    /// rectangle, exactly as `designate {tool: harvest}` lowers to `h`.
    #[test]
    fn act_designate_clear_round_trips_with_its_key_script_and_clears_the_rectangle() {
        let mut h = host(Nation::Earth);
        let cursor = h.app().ui.cursor;
        let from = Pos::new(cursor.x + 2, cursor.y + 1);
        let to = Pos::new(from.x + 1, from.y + 1);
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Clear,
            from: Coord { x: from.x, y: from.y },
            to: Coord { x: to.x, y: to.y },
            standing: false,
            ability: None,
            caster: None,
        }];
        let result = h.act(&steps, Some("make room for a bed".into()));
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.observe().tool, "Clear");
        assert_eq!(h.log.counts(), (1, 0, 0, 0));

        let script = result.keys.join(" ");
        assert_eq!(script, "e <right> <right> <down> <enter> <right> <down> <enter>");
        assert_same_as_key_script(&mut h, Nation::Earth, &script);
    }

    /// `designate {tool: remove}` (#953) lowers to `x` plus the rectangle, whatever tool is
    /// active; a rectangle with nothing in it presses its keys and says so, and a building in
    /// it is marked once. `clear` stays `e`, however many times it is sent.
    #[test]
    fn act_designate_remove_lowers_to_x_and_takes_the_building() {
        let mut h = host(Nation::Earth);
        let cursor = h.app().ui.cursor;
        let from = Pos::new(cursor.x + 2, cursor.y + 1);
        let to = Pos::new(from.x + 1, from.y + 1);
        let step = |tool| ActionStep::Designate {
            tool,
            from: Coord { x: from.x, y: from.y },
            to: Coord { x: to.x, y: to.y },
            standing: false,
            ability: None,
            caster: None,
        };
        let world = &h.app().session.world;
        assert!(fn_ui::tools::tiles_between(from, to).all(|p| world.building_record(p).is_none()));
        let result = h.act(&[step(DesignateTool::Remove)], None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.app().ui.tool, Tool::Remove);
        let script = result.keys.join(" ");
        assert_eq!(script, "x <right> <right> <down> <enter> <right> <down> <enter>");
        assert_eq!(result.notices[0].notice, "remove: nothing to remove", "{result:?}");
        assert_same_as_key_script(&mut h, Nation::Earth, &script);

        // Clear is one `e`, from Remove or from Clear itself.
        for _ in 0..2 {
            let result = h.act(&[step(DesignateTool::Clear)], None);
            assert_eq!(result.keys[0], "e", "{result:?}");
            assert_ne!(result.keys[1], "e", "{result:?}");
            assert_eq!(h.app().ui.tool, Tool::Clear);
        }
        let bed = h.app().session.defs.building_id("bed").unwrap();
        let defs = h.app().session.defs.clone();
        h.app_mut().session.world.put_building(fn_sim::geom::Footprint::single(to), bed, &defs);
        let result = h.act(&[step(DesignateTool::Remove)], None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.keys[0], "x", "{result:?}");
        assert_eq!(result.notices[0].notice, "remove: 1 building, 0 skipped");
        let marked: Vec<Pos> = h.app().session.world.deconstruct_designations().collect();
        assert_eq!(marked, [to]);
    }

    /// #327: the real bug a first agent run hit -- a stockpile placed on water stored nothing,
    /// and the agent didn't notice for turns because a second designate in the same `act` call
    /// overwrote `observe().notice` with its own. `act`'s own `notices` keeps every step's own
    /// notice, so the water stockpile's "0 done" is still there even once the harvest step after
    /// it has replaced the UI's one live notice.
    #[test]
    fn act_keeps_each_designates_own_notice_even_once_a_later_step_overwrites_the_uis_one() {
        let mut h = host(Nation::Earth);
        let water = water_tile(&h);
        let cursor = h.app().ui.cursor;
        let land_from = Pos::new(cursor.x + 2, cursor.y + 1);
        let land_to = Pos::new(land_from.x + 1, land_from.y + 1);
        let steps = vec![
            ActionStep::Designate {
                tool: DesignateTool::Stockpile,
                from: Coord { x: water.x, y: water.y },
                to: Coord { x: water.x, y: water.y },
                standing: false,
                ability: None,
                caster: None,
            },
            ActionStep::Designate {
                tool: DesignateTool::Harvest,
                from: Coord { x: land_from.x, y: land_from.y },
                to: Coord { x: land_to.x, y: land_to.y },
                standing: false,
                ability: None,
                caster: None,
            },
        ];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.notices.len(), 2, "{:?}", result.notices);
        assert_eq!(result.notices[0].step, 0);
        assert!(
            result.notices[0].notice.starts_with("designate stockpile: 0 done, 1 skipped"),
            "{}",
            result.notices[0].notice
        );
        assert_eq!(result.notices[1].step, 1);
        assert!(
            result.notices[1].notice.starts_with("designate harvest"),
            "{}",
            result.notices[1].notice
        );
        // The live UI notice (what a bare `observe` would have shown) is only the second step's
        // own -- the first step's failure would otherwise have gone unseen, #327's own bug.
        assert_eq!(h.observe().notice, result.notices[1].notice);
        assert_ne!(h.observe().notice, result.notices[0].notice);
    }

    /// A step that sets no notice of its own (`cursor`, here) right after a `designate` doesn't
    /// inherit that designate's own text (#334's own bug: a step that isn't `designate` or
    /// `build` never touches `UiState::notice`, so reading it blindly just replays whatever an
    /// earlier step -- in this `act` call or an entirely separate one -- left there).
    #[test]
    fn act_never_reports_a_later_steps_notice_as_a_stale_carryover_from_an_earlier_one() {
        let mut h = host(Nation::Earth);
        let water = water_tile(&h);
        let steps = vec![
            ActionStep::Designate {
                tool: DesignateTool::Stockpile,
                from: Coord { x: water.x, y: water.y },
                to: Coord { x: water.x, y: water.y },
                standing: false,
                ability: None,
                caster: None,
            },
            ActionStep::Cursor { x: water.x, y: water.y },
        ];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        // Only the designate step (index 0) left a notice; the cursor step (index 1) set none
        // and must not show up at all, not even with the designate's own stale text.
        assert_eq!(result.notices.len(), 1, "{:?}", result.notices);
        assert_eq!(result.notices[0].step, 0);
        assert!(
            result.notices[0].notice.starts_with("designate stockpile: 0 done, 1 skipped"),
            "{}",
            result.notices[0].notice
        );
    }

    /// The same, across two separate `act` calls: a `research` step in a call of its own must
    /// not surface an unrelated designate's notice left over from an earlier call (the exact
    /// shape #334 was filed from: a `research Fishing` step reporting a stockpile designate's
    /// "N done, M skipped" text).
    #[test]
    fn act_does_not_carry_a_stale_notice_across_separate_act_calls() {
        let mut h = host(Nation::Fire);
        let water = water_tile(&h);
        let designate = vec![ActionStep::Designate {
            tool: DesignateTool::Stockpile,
            from: Coord { x: water.x, y: water.y },
            to: Coord { x: water.x, y: water.y },
            standing: false,
            ability: None,
            caster: None,
        }];
        let first = h.act(&designate, None);
        assert!(first.error.is_none(), "{first:?}");
        assert_eq!(first.notices.len(), 1, "{:?}", first.notices);

        let view = fn_ui::research::screen_view(&h.app().session);
        let tech = view
            .columns
            .iter()
            .flatten()
            .find(|c| c.state == fn_ui::research::TechState::Available)
            .expect("a new game always has something researchable")
            .name
            .clone();
        let research = h.act(&[ActionStep::Research { tech }], None);
        assert!(research.error.is_none(), "{research:?}");
        assert!(research.notices.is_empty(), "{:?}", research.notices);
    }

    /// A water tile, for a designate that the sim refuses (#327's own stockpile-on-water bug).
    fn water_tile(h: &Host) -> Pos {
        h.app()
            .session
            .world
            .map
            .iter()
            .find(|(_, t)| t.terrain == fn_sim::Terrain::Water)
            .map(|(p, _)| p)
            .expect("a new map always has water")
    }

    #[test]
    fn act_designate_standing_order_presses_o_after_the_tool_letter() {
        let mut h = host(Nation::Fire);
        let cursor = h.app().ui.cursor;
        let from = Pos::new(cursor.x + 1, cursor.y);
        let to = from;
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Harvest,
            from: Coord { x: from.x, y: from.y },
            to: Coord { x: to.x, y: to.y },
            standing: true,
            ability: None,
            caster: None,
        }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.keys.join(" "), "h o <right> <enter> <enter>");
        assert!(h.app().ui.repeating);
        assert_same_as_key_script(&mut h, Nation::Fire, &result.keys.join(" "));
    }

    #[test]
    fn act_designate_refuses_standing_orders_outside_the_harvest_tool_and_presses_nothing() {
        let mut h = host(Nation::Earth);
        let cursor = h.app().ui.cursor;
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Stockpile,
            from: Coord { x: cursor.x, y: cursor.y },
            to: Coord { x: cursor.x, y: cursor.y },
            standing: true,
            ability: None,
            caster: None,
        }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert_eq!(err.step, 0);
        assert!(err.reason.contains("harvest"), "{}", err.reason);
        assert!(result.keys.is_empty());
        assert_eq!(h.observe().tool, "Select", "nothing was pressed");
    }

    /// The old `cancel` tool name and its `teardown` flag are gone (#953): one `remove` tool.
    #[test]
    fn the_cancel_tool_name_and_teardown_flag_are_gone() {
        let old = r#"{"step":"designate","tool":"cancel","from":{"x":1,"y":1},"to":{"x":1,"y":1}}"#;
        assert!(serde_json::from_str::<ActionStep>(old).is_err());
        let new = r#"{"step":"designate","tool":"remove","from":{"x":1,"y":1},"to":{"x":1,"y":1}}"#;
        assert!(serde_json::from_str::<ActionStep>(new).is_ok());
    }

    #[test]
    fn act_designate_an_off_map_tile_fails_and_presses_nothing() {
        let mut h = host(Nation::Earth);
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Harvest,
            from: Coord { x: -1, y: 0 },
            to: Coord { x: 0, y: 0 },
            standing: false,
            ability: None,
            caster: None,
        }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert!(err.reason.contains("isn't on the map"), "{}", err.reason);
        assert!(result.keys.is_empty());
        assert_eq!(h.observe().tool, "Select");
    }

    /// Plants a bare, empty farm plot (#333) right on `h`'s cursor tile, bypassing the build
    /// queue (`World::put_building`, which gives it an empty plot):
    /// a farm plot's tests in `world/farm/tests.rs` do the same, for the same reason -- `act`'s
    /// own `designate {tool: sow}` doesn't need a finished build site, just a plot to sow.
    fn farm_plot_tile(h: &mut Host) -> Pos {
        let pos = h.app().ui.cursor;
        let farm = h.app().session.defs.building_id("farm_plot").expect("bundled data has one");
        let tile = h.app_mut().session.world.map.get_mut(pos).expect("the cursor is on the map");
        tile.resource = None;
        let defs = h.app().session.defs.clone();
        h.app_mut().session.world.put_building(fn_sim::geom::Footprint::single(pos), farm, &defs);
        pos
    }

    /// `designate {tool: sow}` (#333, issue #198) lowers to `c` plus the rectangle, exactly as
    /// every other designate tool, and the sim opens a Sow job for the plot. No
    /// `assert_same_as_key_script` here: the plot is planted straight onto `h`'s own world
    /// (`farm_plot_tile`), not through any key a fresh game's own replay could reach, so the two
    /// can't be compared frame for frame the way every other designate test here is.
    #[test]
    fn act_designate_sow_round_trips_with_its_key_script_and_sows_the_plot() {
        let mut h = host(Nation::Earth);
        let pos = farm_plot_tile(&mut h);
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Sow,
            from: Coord { x: pos.x, y: pos.y },
            to: Coord { x: pos.x, y: pos.y },
            standing: false,
            ability: None,
            caster: None,
        }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.observe().tool, "Sow");
        assert_eq!(result.keys.join(" "), "c <enter> <enter>");
        assert!(h.app().session.world.sow_designations().any(|p| p == pos));
    }

    /// #333's own bug report: re-designating a plot that's already marked for sowing, or
    /// already sown and growing, used to be indistinguishable from one that's "not a farm plot"
    /// at all. The notice now names which it actually is.
    #[test]
    fn act_designate_sow_names_an_already_marked_or_sown_plot_instead_of_not_a_farm_plot() {
        let mut h = host(Nation::Earth);
        let pos = farm_plot_tile(&mut h);
        let step = |pos: Pos| {
            vec![ActionStep::Designate {
                tool: DesignateTool::Sow,
                from: Coord { x: pos.x, y: pos.y },
                to: Coord { x: pos.x, y: pos.y },
                standing: false,
                ability: None,
                caster: None,
            }]
        };
        let first = h.act(&step(pos), None);
        assert!(first.error.is_none(), "{first:?}");
        assert_eq!(first.notices[0].notice, "sow an empty farm plot: 1 done, 0 skipped");

        // Already marked: a Sow job is pending, but the plot itself is still empty.
        let marked = h.act(&step(pos), None);
        assert_eq!(
            marked.notices[0].notice,
            "sow an empty farm plot: 0 done, 1 skipped (already designated)"
        );
        assert!(!marked.notices[0].notice.contains("not a farm plot"), "{marked:?}");

        // Run until the plot is actually sown and growing.
        for _ in 0..5_000 {
            if h.app().session.world.plot_stage(pos) == Some(fn_sim::world::PlotStage::Growing) {
                break;
            }
            h.end_turn(1);
        }
        assert_eq!(
            h.app().session.world.plot_stage(pos),
            Some(fn_sim::world::PlotStage::Growing),
            "the plot should have been sown by now"
        );

        // Already sown: growing, not empty.
        let sown = h.act(&step(pos), None);
        assert_eq!(
            sown.notices[0].notice,
            "sow an empty farm plot: 0 done, 1 skipped (already sown)"
        );
        assert!(!sown.notices[0].notice.contains("not a farm plot"), "{sown:?}");
    }

    /// `designate {tool: bend, ability}` (#333, #952) lowers to `B` (which opens the abilities
    /// list on the ability the Bend tool channels now), as many arrow presses as it takes to
    /// reach the named one's row, and `Enter` -- including a different one than the last
    /// `designate {tool: bend}` call picked, and no arrow at all when it's already the active
    /// one. A Fire settlement with an Earth newcomer (`Unit::nation`, #248's own trick) can use
    /// two abilities with no research at all, so this doesn't need to wait on one.
    /// `caster` (#367) selects the settler first, so the bend is asked of them; without one, a
    /// settler left selected is let go first and the bend stays open.
    #[test]
    fn act_designate_bend_with_a_caster_asks_it_of_them() {
        let mut h = host(Nation::Fire);
        let pos = h.app().ui.cursor;
        let (id, name) = {
            let u = &h.app().session.world.units[1];
            (u.id, u.name.clone())
        };
        let step = |caster: Option<&str>, at: Pos| {
            vec![ActionStep::Designate {
                tool: DesignateTool::Bend,
                from: Coord { x: at.x, y: at.y },
                to: Coord { x: at.x, y: at.y },
                standing: false,
                ability: None,
                caster: caster.map(str::to_owned),
            }]
        };
        let asked = h.act(&step(Some(&name), pos), None);
        assert!(asked.error.is_none(), "{asked:?}");
        assert_eq!(h.app().session.world.bend_caster_at(pos), Some(id));
        assert_eq!(h.app().ui.selected, Some(id), "the caster is selected");
        let line =
            fn_ui::inspect::bending_status_line(&h.app().session.world, &h.app().session.defs, pos);
        assert_eq!(line.as_deref(), Some(format!("Hearthflame for {name}").as_str()));

        // With the caster still selected, a bend with none given is open to anyone.
        let next = {
            let map = &h.app().session.world.map;
            (1..8)
                .flat_map(|d| [Pos::new(pos.x + d, pos.y), Pos::new(pos.x - d, pos.y)])
                .find(|&q| {
                    map.get(q).is_some_and(|t| {
                        matches!(t.terrain, Terrain::Land | Terrain::Coast)
                            && t.resource.is_none()
                            && t.building.is_none()
                    })
                })
                .expect("open ground near the start")
        };
        let open = h.act(&step(None, next), None);
        assert!(open.error.is_none(), "{open:?}");
        assert!(h.app().session.world.bend_designations().any(|(_, p)| p == next));
        assert_eq!(h.app().session.world.bend_caster_at(next), None);
        assert_eq!(h.app().ui.selected, None);

        // A caster only goes with the bend tool, and must be a settler here.
        let harvest = vec![ActionStep::Designate {
            tool: DesignateTool::Harvest,
            from: Coord { x: pos.x, y: pos.y },
            to: Coord { x: pos.x, y: pos.y },
            standing: false,
            ability: None,
            caster: Some(name.clone()),
        }];
        assert!(h.act(&harvest, None).error.is_some());
        assert!(h.act(&step(Some("Nobody At All"), next), None).error.is_some());
    }

    #[test]
    fn act_designate_bend_ability_opens_the_list_and_walks_to_the_named_row() {
        let mut h = host(Nation::Fire);
        h.app_mut().session.world.units[1].nation = Some(Nation::Earth);
        let hearth = ability_for_nation(&h.app().session.defs, Nation::Fire).unwrap();
        let raise_earth = ability_for_nation(&h.app().session.defs, Nation::Earth).unwrap();
        assert_eq!(
            fn_ui::tools::usable_abilities(&h.app().session),
            [raise_earth, hearth],
            "data order, not which nation founded it"
        );
        assert_eq!(
            fn_ui::tools::bend_ability(&h.app().session),
            Some(raise_earth),
            "the first usable, with no choice yet"
        );
        let pos = h.app().ui.cursor;
        let step = |ability: Option<&str>| {
            vec![ActionStep::Designate {
                tool: DesignateTool::Bend,
                from: Coord { x: pos.x, y: pos.y },
                to: Coord { x: pos.x, y: pos.y },
                standing: false,
                ability: ability.map(str::to_owned),
                caster: None,
            }]
        };

        // The pointer opens on Raise Earth, the ability channelled now: one row down is
        // Hearthflame.
        let to_hearth =
            h.act(&step(Some(&h.app().session.defs.ability(hearth).name.clone())), None);
        assert!(to_hearth.error.is_none(), "{to_hearth:?}");
        assert_eq!(to_hearth.keys, ["b", "<down>", "<enter>", "<enter>", "<enter>"]);
        assert_eq!(fn_ui::tools::bend_ability(&h.app().session), Some(hearth));

        // The list now opens on Hearthflame: Raise Earth is one row up.
        let to_raise =
            h.act(&step(Some(&h.app().session.defs.ability(raise_earth).name.clone())), None);
        assert!(to_raise.error.is_none(), "{to_raise:?}");
        assert_eq!(to_raise.keys, ["b", "<up>", "<enter>", "<enter>", "<enter>"]);
        assert_eq!(fn_ui::tools::bend_ability(&h.app().session), Some(raise_earth));

        // Asking for the ability that's already active presses no arrow, and none at all
        // re-arms it.
        let repeat =
            h.act(&step(Some(&h.app().session.defs.ability(raise_earth).name.clone())), None);
        assert!(repeat.error.is_none(), "{repeat:?}");
        assert_eq!(repeat.keys, ["b", "<enter>", "<enter>", "<enter>"]);
        let rearm = h.act(&step(None), None);
        assert!(rearm.error.is_none(), "{rearm:?}");
        assert_eq!(rearm.keys, ["b", "<enter>", "<enter>", "<enter>"]);
        assert_eq!(fn_ui::tools::bend_ability(&h.app().session), Some(raise_earth));
    }

    #[test]
    fn act_designate_bend_refuses_an_unknown_or_locked_ability_and_presses_nothing() {
        let mut h = host(Nation::Fire);
        let cursor = h.app().ui.cursor;
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Bend,
            from: Coord { x: cursor.x, y: cursor.y },
            to: Coord { x: cursor.x, y: cursor.y },
            standing: false,
            ability: Some("Not A Real Ability".into()),
            caster: None,
        }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert!(err.reason.contains("no such ability"), "{}", err.reason);
        assert!(result.keys.is_empty());
        assert_eq!(h.observe().tool, "Select");

        // Inner Fire is a real ability, but Fire alone hasn't researched it yet.
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Bend,
            from: Coord { x: cursor.x, y: cursor.y },
            to: Coord { x: cursor.x, y: cursor.y },
            standing: false,
            ability: Some("Inner Fire".into()),
            caster: None,
        }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert!(err.reason.contains("isn't usable yet"), "{}", err.reason);
        assert!(result.keys.is_empty());
        assert_eq!(h.observe().tool, "Select");
    }

    #[test]
    fn act_designate_refuses_an_ability_outside_the_bend_tool_and_presses_nothing() {
        let mut h = host(Nation::Earth);
        let cursor = h.app().ui.cursor;
        let steps = vec![ActionStep::Designate {
            tool: DesignateTool::Harvest,
            from: Coord { x: cursor.x, y: cursor.y },
            to: Coord { x: cursor.x, y: cursor.y },
            standing: false,
            ability: Some("Hearthflame".into()),
            caster: None,
        }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert_eq!(err.step, 0);
        assert!(err.reason.contains("ability"), "{}", err.reason);
        assert!(result.keys.is_empty());
        assert_eq!(h.observe().tool, "Select");
    }

    #[test]
    fn act_build_round_trips_with_its_key_script_and_picks_the_building() {
        let mut h = host(Nation::Earth);
        let rows = fn_ui::build::picker_rows(&h.app().session);
        let unlocked: Vec<_> = rows.iter().filter(|r| !r.locked()).collect();
        assert!(unlocked.len() >= 2, "need two unlocked buildings to exercise the navigation");
        let building = unlocked[1].name.clone();
        let cursor = h.app().ui.cursor;
        let from = Pos::new(cursor.x + 3, cursor.y + 2);
        let to = from;
        let steps = vec![ActionStep::Build {
            building: building.clone(),
            from: Coord { x: from.x, y: from.y },
            to: Coord { x: to.x, y: to.y },
        }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.observe().tool, "Build");
        let want_id = unlocked[1].id;
        assert_eq!(h.app().ui.choice, Some(want_id));
        assert_same_as_key_script(&mut h, Nation::Earth, &result.keys.join(" "));
    }

    /// `h`'s world with the endeavor latched Ready (#643), as if every sign had been met: a save
    /// round trip with the state spliced in, since meeting every sign takes a whole settlement.
    fn make_ready(h: &mut Host) {
        let s = &mut h.app_mut().session;
        let text = s.world.save(&s.defs).unwrap().replacen("Dormant", "Ready(tick:0)", 1);
        s.world = fn_sim::World::load(&text, &s.defs).unwrap();
    }

    /// Puts a building down on the free 2x2 spot nearest the first settler.
    fn put_building(h: &mut Host, id: &str) -> Pos {
        let s = &mut h.app_mut().session;
        let id = s.defs.building_id(id).unwrap();
        let home = s.world.units[0].pos;
        let bed = s.defs.building_id("bed").unwrap();
        let at = s
            .world
            .map
            .iter()
            .map(|(p, _)| p)
            .filter(|&p| {
                [(0, 0), (1, 0), (0, 1), (1, 1)].iter().all(|&(dx, dy)| {
                    let q = Pos::new(p.x + dx, p.y + dy);
                    q != home && s.world.check_build(q, bed, &s.defs).is_ok()
                })
            })
            .min_by_key(|p| ((p.x - home.x).pow(2) + (p.y - home.y).pow(2), p.x, p.y))
            .expect("room near home");
        s.world.put_building(fn_sim::geom::Footprint::new(at, 2, 2), id, &s.defs);
        at
    }

    /// #1115: `recipe {x, y, recipe}` sets a Workshop by the good's name, any tile of it, and
    /// refuses an unknown name, a locked recipe and a building with nothing to set, pressing
    /// nothing.
    #[test]
    fn act_recipe_sets_a_workshop_by_name_and_refuses_what_cannot_be_set() {
        let mut h = host(Nation::Earth);
        let at = put_building(&mut h, "workshop");
        let recipe = |h: &mut Host, x: i32, y: i32, name: &str| {
            h.act(&[ActionStep::Recipe { x, y, recipe: name.to_owned() }], None)
        };
        let choice = |h: &Host| {
            let s = &h.app().session;
            s.world.recipe_choice_at(at, &s.defs)
        };

        let r = recipe(&mut h, at.x, at.y, "Teapots");
        let err = r.error.expect("a Workshop has no Teapots").reason;
        assert!(err.starts_with("recipe: the Workshop has no recipe \"Teapots\""), "{err}");
        assert!(r.keys.is_empty());

        let r = recipe(&mut h, at.x, at.y, "wares");
        assert_eq!(r.error.expect("locked").reason, "recipe: wares needs Trade Wares");
        assert!(r.keys.is_empty());
        assert_eq!(choice(&h), None);

        let id = h.app().session.defs.building_id("workshop").unwrap();
        h.app_mut().session.defs.buildings[id.0 as usize].alt_recipes[0].unlocked_by = None;
        let r = recipe(&mut h, at.x + 1, at.y + 1, "Wares");
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!(choice(&h), Some(0));
        assert_eq!(r.notices[0].notice, "Workshop now makes Wares");
        assert!(h.app().ui.screen.is_none(), "the panel is closed again");

        let r = recipe(&mut h, at.x, at.y, "tools");
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!(choice(&h), None);

        let home = h.app().session.world.units[0].pos;
        let r = recipe(&mut h, home.x, home.y, "tools");
        assert!(r.error.unwrap().reason.starts_with("recipe: "));
        assert!(r.keys.is_empty());
    }

    /// #1115: a `gate` the game refuses after its keys (a site that is blocked) is the step's
    /// error, with the notice the player reads, and the Gate tool is put away again.
    #[test]
    fn act_gate_reports_an_error_when_placement_is_refused() {
        let mut h = host(Nation::Earth);
        make_ready(&mut h);
        let anchor = free_gate_anchor(&h);
        // Wall the site in: every tile of it becomes mountain, which nothing can be built on.
        let s = &mut h.app_mut().session;
        let cursor = fn_ui::gate::cursor_for(s, anchor).unwrap();
        let fp = fn_ui::gate::placement(s, cursor).unwrap().footprint;
        for p in fp.tiles() {
            s.world.map[p].terrain = Terrain::Mountain;
        }
        s.world.map_changed();
        let result = h.act(&[ActionStep::Gate { x: anchor.x, y: anchor.y }], None);
        let err = result.error.expect("a blocked gate is an error");
        assert!(err.reason.starts_with("gate: Can't place The Harmony Gate"), "{}", err.reason);
        assert_eq!(h.observe().tool, "Select", "the tool is put away");
        assert!(matches!(
            h.app().session.world.endeavor(),
            fn_sim::world::EndeavorState::Ready { .. }
        ));
    }

    /// #1115: the alert history is bounded, and `end_turn` used to find what was new by its
    /// length, so once it was full (about T2131 in `fable-water-full`) nothing counted as new:
    /// no events, no alerts. Fresh lines are found by id now.
    #[test]
    fn events_and_alerts_keep_coming_once_the_alert_history_is_full() {
        let mut h = host(Nation::Fire).with_turn_seconds(5);
        let tick = h.app().session.world.tick;
        for i in 0..fn_ui::alerts::MAX_HISTORY + 50 {
            h.app_mut().ui.alerts.push_agent(tick, format!("filler {i}"));
        }
        assert_eq!(h.app().ui.alerts.history().len(), fn_ui::alerts::MAX_HISTORY);
        h.end_turn(1);
        let ability = ability_for_nation(&h.app().session.defs, Nation::Fire).unwrap();
        let pos = h.app().session.world.units[0].pos;
        h.app_mut().session.apply(Command::Bend { ability, pos }).unwrap();
        h.app_mut().session.world.map[pos].terrain = Terrain::Mountain;
        h.app_mut().session.world.map_changed();
        let mark = h.event_mark();
        let obs = h.end_turn(20);
        let events = h.events_since(mark);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, EventKind::BendFailed);
        assert!(obs.stopped.is_some(), "the turn stops on a failed bend: {obs:?}");
    }

    /// #1115: `screen {"traders"}` says when the next caravan is due, then, once one is camped,
    /// its offers and when it leaves; and `events()` hears it make camp and leave.
    #[test]
    fn the_traders_screen_and_caravan_events() {
        let mut h = Host::from_scenario("earth-year-two").unwrap().with_turn_seconds(20);
        let ScreenView::Traders(away) = h.screen("traders").unwrap() else { panic!() };
        assert!(!away.camped && away.offers.is_empty());
        assert!(away.away.as_deref().is_some_and(|t| t.contains("are due in")), "{away:?}");

        let mark = h.event_mark();
        for _ in 0..40 {
            if matches!(h.screen("traders"), Ok(ScreenView::Traders(t)) if t.camped) {
                break;
            }
            h.end_turn(1);
        }
        let ScreenView::Traders(camp) = h.screen("traders").unwrap() else { panic!() };
        assert!(camp.camped, "{camp:?}");
        assert!(camp.name.contains("traders") && camp.leaves.ends_with("left"), "{camp:?}");
        assert!(camp.offers.iter().any(|o| o.request) && camp.offers.len() > 1, "{camp:?}");
        let caravan: Vec<_> =
            h.events_since(mark).into_iter().filter(|e| e.kind == EventKind::Caravan).collect();
        assert!(caravan.len() == 1 && caravan[0].text.contains("made camp"), "{caravan:?}");

        // Take the first deal: what is owed shows as delivered-of-cost.
        h.app_mut().session.apply(Command::TakeDeal { slot: 0 }).unwrap();
        let ScreenView::Traders(camp) = h.screen("traders").unwrap() else { panic!() };
        assert!(camp.offers[0].under_way.as_deref().is_some_and(|t| t.contains("delivered")));

        for _ in 0..200 {
            if matches!(h.screen("traders"), Ok(ScreenView::Traders(t)) if !t.camped) {
                break;
            }
            h.end_turn(1);
        }
        let left: Vec<_> = h
            .events_since(mark)
            .into_iter()
            .filter(|e| e.kind == EventKind::Caravan && e.text.ends_with("left"))
            .collect();
        assert_eq!(left.len(), 1, "{:?}", h.events_since(mark));
    }

    /// A top-left tile near the first settler where the gate fits.
    fn free_gate_anchor(h: &Host) -> Pos {
        let s = &h.app().session;
        let home = s.world.units[0].pos;
        (1..30)
            .flat_map(|r| (-r..=r).flat_map(move |dy| (-r..=r).map(move |dx| (dx, dy))))
            .map(|(dx, dy)| Pos::new(home.x + dx, home.y + dy))
            .find(|&a| {
                let cursor = fn_ui::gate::cursor_for(s, a).unwrap();
                fn_ui::gate::placement(s, cursor).is_some_and(|p| p.ok())
            })
            .unwrap()
    }

    /// #643: a `gate` step on a Ready settlement opens the Endeavor screen, arms the Gate tool,
    /// walks the cursor and places the site, leaving the endeavor Building on its first stage,
    /// the map back in Select mode, and the placement as the step's notice.
    #[test]
    fn act_gate_places_the_gate_once_ready() {
        let mut h = host(Nation::Earth);
        make_ready(&mut h);
        assert_eq!(
            h.screen("endeavor").map(|v| match v {
                ScreenView::Endeavor(e) => e.action,
                _ => None,
            }),
            Ok(Some("Enter: choose a site for the gate".to_owned()))
        );
        let anchor = free_gate_anchor(&h);
        let result = h.act(&[ActionStep::Gate { x: anchor.x, y: anchor.y }], None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.keys[..2], ["g".to_owned(), "<enter>".to_owned()]);
        let s = &h.app().session;
        let fn_sim::world::EndeavorState::Building(g) = s.world.endeavor() else {
            panic!("{:?}", s.world.endeavor())
        };
        assert_eq!(g.anchor, anchor);
        assert_eq!(
            s.world.gate_stage(&s.defs).map(|(n, st)| (n, st.id.as_str())),
            Some((0, "foundation"))
        );
        assert_eq!(h.observe().tool, "Select");
        assert_eq!(result.notices.len(), 1, "{result:?}");
        assert_eq!(result.notices[0].notice, "The Harmony Gate: site placed");
        assert_eq!(
            result.label.as_deref(),
            Some(&*format!("place gate at ({},{})", anchor.x, anchor.y))
        );

        // And withdrawn again, before anyone has worked on it.
        let result = h.act(&[ActionStep::CancelGate], None);
        assert!(result.error.is_none(), "{result:?}");
        assert!(matches!(
            h.app().session.world.endeavor(),
            fn_sim::world::EndeavorState::Ready { .. }
        ));
        assert_eq!(result.notices[0].notice, "The Harmony Gate: site withdrawn");
        assert!(h.app().ui.screen.is_none(), "back on the map");
    }

    /// #643: before Ready, `gate` is refused with the reason and presses nothing; so is
    /// `cancel_gate` with no site.
    #[test]
    fn act_gate_before_ready_is_refused_and_presses_nothing() {
        let mut h = host(Nation::Earth);
        let total = h.app().session.defs.endeavor.signs.len();
        let result = h.act(&[ActionStep::Gate { x: 10, y: 10 }], None);
        let err = result.error.unwrap();
        assert!(err.reason.starts_with("gate: Can't place The Harmony Gate: "), "{}", err.reason);
        assert!(err.reason.ends_with(&format!(" of {total} signs met")), "{}", err.reason);
        assert!(result.keys.is_empty());
        let result = h.act(&[ActionStep::CancelGate], None);
        assert_eq!(
            result.error.unwrap().reason,
            "cancel_gate: Can't withdraw the site: no site to withdraw"
        );
        assert!(result.keys.is_empty());
    }

    /// #643: the player's own way in -- `G`, `Enter`, the cursor, `Enter` -- with the ghost on
    /// the map while the Gate tool is armed, and the stage's own look on the map after.
    #[test]
    fn the_endeavor_screen_arms_the_gate_tool_and_enter_places_it() {
        let mut h = host(Nation::Earth);
        // Before Ready, Enter on the screen only says why.
        h.press_keys("g <enter>", None, None).unwrap();
        assert_eq!(h.app().ui.tool, Tool::Select);
        assert!(h.app().ui.status.contains("signs met"), "{}", h.app().ui.status);
        h.press_keys("<esc>", None, None).unwrap();

        make_ready(&mut h);
        h.press_keys("g <enter>", None, None).unwrap();
        assert!(h.app().ui.screen.is_none());
        assert_eq!(h.app().ui.tool, Tool::Gate);
        let anchor = free_gate_anchor(&h);
        let cursor = fn_ui::gate::cursor_for(&h.app().session, anchor).unwrap();
        h.app_mut().ui.cursor = cursor;
        let ghosts = h.app().ui.ghosts(&h.app().session);
        assert_eq!(ghosts.len(), 1);
        assert!(ghosts[0].ok());
        assert_eq!(ghosts[0].footprint.anchor, anchor);
        h.press_keys("<enter>", None, None).unwrap();
        assert!(matches!(
            h.app().session.world.endeavor(),
            fn_sim::world::EndeavorState::Building(_)
        ));
        assert_eq!(h.app().ui.tool, Tool::Select);
    }

    #[test]
    fn act_build_an_unknown_building_fails_and_presses_nothing() {
        let mut h = host(Nation::Earth);
        let cursor = h.app().ui.cursor;
        let steps = vec![ActionStep::Build {
            building: "Not A Real Building".into(),
            from: Coord { x: cursor.x, y: cursor.y },
            to: Coord { x: cursor.x, y: cursor.y },
        }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert!(err.reason.contains("Not A Real Building"), "{}", err.reason);
        assert!(result.keys.is_empty());
        assert_eq!(h.observe().tool, "Select");
    }

    #[test]
    fn act_select_at_round_trips_and_selects_the_unit_there() {
        let mut h = host(Nation::Water);
        let target = h.app().session.world.units[0].pos;
        let want_id = h.app().session.world.units[0].id;
        let steps = vec![ActionStep::Select { x: Some(target.x), y: Some(target.y), name: None }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.app().ui.selected, Some(want_id));
        assert_same_as_key_script(&mut h, Nation::Water, &result.keys.join(" "));
    }

    /// Leaving a tool with an anchor already set takes two Esc (`App::cancel`'s own rule: one
    /// drops the corner, a second actually leaves the tool), and `select` plans both before the
    /// walk and the final Enter.
    #[test]
    fn act_select_at_leaves_a_tool_with_an_anchor_set_first() {
        let mut h = host(Nation::Water);
        let prep = "h <right> <enter>";
        h.press_keys(prep, None, None).unwrap();
        assert!(h.app().ui.anchor.is_some());
        let target = h.app().session.world.units[1].pos;
        let want_id = h.app().session.world.units[1].id;
        let steps = vec![ActionStep::Select { x: Some(target.x), y: Some(target.y), name: None }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.observe().tool, "Select");
        assert_eq!(h.app().ui.selected, Some(want_id));
        assert!(result.keys.starts_with(&["<esc>".to_owned(), "<esc>".to_owned()]), "{result:?}");
        let script = format!("{prep} {}", result.keys.join(" "));
        assert_same_as_key_script(&mut h, Nation::Water, &script);
    }

    #[test]
    fn act_select_named_round_trips_and_selects_that_settler() {
        let mut h = host(Nation::Air);
        let want_id = h.app().session.world.units[2].id;
        let name = h.app().session.world.units[2].name.clone();
        let steps = vec![ActionStep::Select { x: None, y: None, name: Some(name) }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.app().ui.selected, Some(want_id));
        assert_eq!(h.observe().tool, "Select", "the Nation screen closes once more (#308)");
        assert_same_as_key_script(&mut h, Nation::Air, &result.keys.join(" "));
    }

    #[test]
    fn act_select_an_unknown_name_fails_and_presses_nothing() {
        let mut h = host(Nation::Air);
        let steps = vec![ActionStep::Select { x: None, y: None, name: Some("Nobody".into()) }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert!(err.reason.contains("Nobody"), "{}", err.reason);
        assert!(result.keys.is_empty());
    }

    #[test]
    fn act_select_wants_either_coordinates_or_a_name_not_both_or_neither() {
        let mut h = host(Nation::Air);
        for steps in [
            vec![ActionStep::Select { x: None, y: None, name: None }],
            vec![ActionStep::Select { x: Some(0), y: Some(0), name: Some("Anyone".into()) }],
            vec![ActionStep::Select { x: Some(0), y: None, name: None }],
        ] {
            let result = h.act(&steps, None);
            assert!(result.error.is_some(), "{steps:?}");
            assert!(result.keys.is_empty());
        }
    }

    /// #1098: a tech whose bill is short says so in `observe`, as the panel's rows under the
    /// Research row do, not only in the rendered frame.
    #[test]
    fn observe_research_has_the_panel_s_bill_notes() {
        let mut h = host(Nation::Water);
        assert!(h.observe().research.notes.is_empty(), "nothing queued");
        let session = &mut h.app_mut().session;
        assert!(session.world.complete_endeavor(&session.defs));
        let tech = session.defs.tech_id("mechanisms").unwrap();
        session.apply(Command::SetResearch { tech }).unwrap();
        let notes = h.observe().research.notes;
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("Tool"), "{notes:?}");
        let research = h.screen("research").unwrap();
        let ScreenView::Research(v) = research else { panic!("research") };
        let card = v.columns.iter().flatten().find(|c| c.name == "Mechanisms").unwrap();
        assert_eq!(card.items, "8 Tool");
        assert!(card.bill.starts_with("Tool 0/8"), "{}", card.bill);
    }

    #[test]
    fn act_research_round_trips_and_sets_the_target() {
        let mut h = host(Nation::Fire);
        let view = fn_ui::research::screen_view(&h.app().session);
        let tech = view
            .columns
            .iter()
            .flatten()
            .find(|c| c.state == fn_ui::research::TechState::Available)
            .expect("a new game always has something researchable")
            .name
            .clone();
        let steps = vec![ActionStep::Research { tech: tech.clone() }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.observe().research.label, tech);
        assert_eq!(h.observe().tool, "Select", "the Esc at the end closes the screen again");
        assert!(result.keys.last().is_some_and(|k| k == "<esc>"));
        assert_same_as_key_script(&mut h, Nation::Fire, &result.keys.join(" "));
    }

    /// A Host whose Harmony Gate stands (the dev hook the `economy_united` prelude uses), so the
    /// Research screen has its From newcomers page.
    /// #1012: `screen {"endeavor"}` lists the stage's tasks while one with tasks is under way,
    /// and nothing before.
    #[test]
    fn screen_endeavor_lists_the_pillars_tasks() {
        let mut h = host(Nation::Earth);
        let json = serde_json::to_value(h.screen("endeavor").unwrap()).unwrap();
        assert!(json.get("tasks").is_none(), "{json}");
        make_ready(&mut h);
        let anchor = free_gate_anchor(&h);
        let s = &mut h.app_mut().session;
        s.world.apply(fn_sim::world::Command::BeginEndeavor { anchor }, &s.defs).unwrap();
        assert!(s.world.skip_to_gate_stage("pillars", &s.defs));
        let ScreenView::Endeavor(v) = h.screen("endeavor").unwrap() else { panic!("endeavor") };
        let names: Vec<&str> = v.tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Air pillar", "Water pillar", "Earth pillar", "Fire pillar"]);
        let earth = &v.tasks[2];
        assert!(earth.who.starts_with("Earth"), "{}", earth.who);
        assert_eq!((earth.chi, earth.done), (100, false));
        assert_eq!(earth.materials, ["0/40 Stone"]);
        assert!(!earth.status.is_empty());
    }

    fn united_host(nation: Nation) -> Host {
        let mut h = host(nation);
        let session = &mut h.app_mut().session;
        assert!(session.world.complete_endeavor(&session.defs));
        h
    }

    /// #938: `screen {"research"}` reports the From newcomers page once the gate stands, with
    /// the page's own column headers and cards, and nothing before.
    #[test]
    fn screen_research_reports_the_newcomers_page_only_once_the_gate_stands() {
        let before = host(Nation::Water).screen("research").unwrap();
        assert!(matches!(before, ScreenView::Research(ref v) if v.newcomers.is_none()));
        let json = serde_json::to_value(&before).unwrap();
        assert!(json.get("newcomers").is_none(), "{json}");

        let h = united_host(Nation::Water);
        let ScreenView::Research(v) = h.screen("research").unwrap() else { panic!("research") };
        let columns = v.newcomers.expect("the gate stands");
        let page = fn_ui::research::newcomers_view(&h.app().session);
        assert_eq!(columns.iter().map(|c| c.title.clone()).collect::<Vec<_>>(), page.titles);
        assert_eq!(columns.last().map(|c| c.title.as_str()), Some("FUSIONS"));
        assert!(columns[0].title.ends_with(" here"), "{}", columns[0].title);
        for (col, cards) in columns.iter().zip(&page.columns) {
            assert_eq!(col.cards.len(), cards.len());
            for (view, card) in col.cards.iter().zip(cards) {
                assert_eq!(view.name, card.name);
                assert_eq!(view.state, crate::research::card_word(card));
                assert_eq!(view.needs, card.needs);
            }
        }
        // The tree's own columns don't list the page's techs (fusions left the tree, #762).
        let on_page: Vec<&str> =
            columns.iter().flat_map(|c| c.cards.iter().map(|t| t.name.as_str())).collect();
        assert!(v.columns.iter().flatten().all(|t| !on_page.contains(&t.name.as_str())));
    }

    /// #938: the `research` step finds a tech on the From newcomers page and turns to it with
    /// `Tab`; the keys it presses do the same to a game played by hand.
    #[test]
    fn act_research_reaches_a_newcomer_tech_through_tab() {
        let nation = Nation::Water;
        let mut h = united_host(nation);
        let page = fn_ui::research::newcomers_view(&h.app().session);
        let fusion = page.columns.last().and_then(|c| c.first()).expect("a fusion").name.clone();
        let result = h.act(&[ActionStep::Research { tech: fusion.clone() }], None);
        assert!(result.keys.contains(&"<tab>".to_owned()), "{:?}", result.keys);
        assert!(result.keys.last().is_some_and(|k| k == "<esc>"));

        let mut replay = fresh_shell(nation);
        let Mode::Game(app) = &mut replay.mode else { panic!("a game") };
        assert!(app.session.world.complete_endeavor(&app.session.defs));
        replay.play(&keys::parse(&result.keys.join(" ")).unwrap());
        let Mode::Game(replay_app) = &replay.mode else { panic!("a game") };
        assert_eq!(
            replay_app.session.world.command_log(),
            h.app().session.world.command_log(),
            "{:?}",
            result.keys
        );
        // On the tree the same step presses no Tab.
        let mut h = united_host(nation);
        let view = fn_ui::research::screen_view(&h.app().session);
        let tree = view
            .columns
            .iter()
            .flatten()
            .find(|c| c.is_tech() && c.state == fn_ui::research::TechState::Available)
            .expect("something researchable")
            .name
            .clone();
        let result = h.act(&[ActionStep::Research { tech: tree }], None);
        assert!(!result.keys.contains(&"<tab>".to_owned()), "{:?}", result.keys);
    }

    /// A school option opens CHOOSE A SCHOOL; the `research` step answers it with a second Enter,
    /// so the target is set (the Esc used to cancel the box, and nothing was chosen).
    #[test]
    fn act_research_confirms_a_school_option() {
        let nation = Nation::Water;
        let mut h = host(nation);
        let view = fn_ui::research::screen_view(&h.app().session);
        let card = view
            .columns
            .iter()
            .flatten()
            .find(|c| c.school.is_some())
            .expect("every nation has a school fork");
        let (tech, id) = (card.name.clone(), card.id);
        let result = h.act(&[ActionStep::Research { tech: tech.clone() }], None);
        assert!(result.error.is_none(), "{result:?}");
        let tail: Vec<&str> = result.keys.iter().rev().take(3).map(String::as_str).collect();
        assert_eq!(tail, ["<esc>", "<enter>", "<enter>"], "{:?}", result.keys);
        let research = h.app().session.world.research();
        assert_eq!(research.queue().last(), Some(&id), "{tech} is the target");
        assert_same_as_key_script(&mut h, nation, &result.keys.join(" "));
    }

    #[test]
    fn act_research_an_unknown_tech_fails_and_presses_nothing() {
        let mut h = host(Nation::Fire);
        let steps = vec![ActionStep::Research { tech: "Not A Real Tech".into() }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert!(err.reason.contains("Not A Real Tech"), "{}", err.reason);
        assert!(result.keys.is_empty());
    }

    #[test]
    fn act_cursor_round_trips_and_moves_the_cursor_with_no_enter() {
        let mut h = host(Nation::Earth);
        let cursor = h.app().ui.cursor;
        let to = Pos::new(cursor.x + 23, cursor.y - 4);
        let steps = vec![ActionStep::Cursor { x: to.x, y: to.y }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(h.app().ui.cursor, to);
        assert_eq!(h.observe().cursor.x, to.x);
        assert_eq!(h.observe().cursor.y, to.y);
        // A run of 23 is two Shift-steps (20) and three single ones, on x alone; y is within 10.
        assert_eq!(
            result.keys.join(" "),
            "<s-right> <s-right> <right> <right> <right> <up> <up> <up> <up>"
        );
        assert_same_as_key_script(&mut h, Nation::Earth, &result.keys.join(" "));
    }

    #[test]
    fn act_cursor_an_off_map_tile_fails_and_presses_nothing() {
        let mut h = host(Nation::Earth);
        let steps = vec![ActionStep::Cursor { x: -5, y: 0 }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert!(err.reason.contains("isn't on the map"), "{}", err.reason);
        assert!(result.keys.is_empty());
    }

    #[test]
    fn act_keys_round_trips_and_refuses_the_same_keys_press_keys_does() {
        let mut h = host(Nation::Earth);
        let steps = vec![ActionStep::Keys { script: "h <right*2> <enter> <c-c>".into() }];
        let result = h.act(&steps, None);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.keys, vec!["h", "<right>", "<right>", "<enter>"]);
        assert!(!h.shell.quit, "Ctrl+C is refused");
        assert_same_as_key_script(&mut h, Nation::Earth, "h <right*2> <enter>");
    }

    #[test]
    fn act_keys_refuses_a_tick_token_and_presses_nothing() {
        let mut h = host(Nation::Earth);
        let steps = vec![ActionStep::Keys { script: "h <tick 5>".into() }];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert!(err.reason.contains("end_turn"), "{}", err.reason);
        assert!(result.keys.is_empty());
        assert_eq!(h.observe().tool, "Select");
    }

    /// A step that can't be planned fails with its own reason, and the steps after it never
    /// run, but the ones before it already happened (#316's acceptance criteria).
    #[test]
    fn a_failing_step_stops_the_rest_but_not_what_already_ran() {
        let mut h = host(Nation::Earth);
        let cursor = h.app().ui.cursor;
        let to = Pos::new(cursor.x + 1, cursor.y);
        let steps = vec![
            ActionStep::Cursor { x: to.x, y: to.y },
            ActionStep::Research { tech: "Not A Real Tech".into() },
            ActionStep::Cursor { x: cursor.x, y: cursor.y },
        ];
        let result = h.act(&steps, None);
        let err = result.error.unwrap();
        assert_eq!(err.step, 1);
        // Only the first step's one key: the third step never ran.
        assert_eq!(result.keys, vec!["<right>"]);
        assert_eq!(h.app().ui.cursor, to, "the first step's own effect stands");
    }

    /// The log keeps the action's label and the agent's note, the note capped at 80 characters
    /// (#316's acceptance criteria).
    #[test]
    fn act_logs_a_label_and_truncates_a_long_note() {
        let mut h = host(Nation::Earth);
        let cursor = h.app().ui.cursor;
        let note: String = std::iter::repeat_n('x', 200).collect();
        let to = Pos::new(cursor.x + 1, cursor.y);
        let steps = vec![ActionStep::Cursor { x: to.x, y: to.y }];
        h.act(&steps, Some(note));
        let LogEntry::Keys { label, note, .. } = h.log.entries.last().unwrap() else {
            panic!("act logs a Keys entry");
        };
        let want_label = format!("cursor ({},{})", to.x, to.y);
        assert_eq!(label.as_deref(), Some(want_label.as_str()));
        assert_eq!(note.as_ref().unwrap().chars().count(), 80);
    }

    /// The run log's JSON Lines shape (#319's acceptance criteria rely on this): a header line,
    /// then one line an entry, each round-tripping through `serde_json`, with `keys` back as a
    /// `--keys` script `crate::keys::parse` accepts.
    #[test]
    fn to_jsonl_round_trips_through_serde_json() {
        let mut h = host(Nation::Earth).with_turn_seconds(12);
        h.press_keys("h <right*3> <enter>", Some("harvest".into()), Some("wood".into())).unwrap();
        h.end_turn(1);
        h.look(1, 1, 4, 4);
        h.inspect(2, 2);

        let header = h.header();
        assert_eq!(
            header,
            RunLogHeader {
                seed: 7,
                nation: Nation::Earth,
                turn_seconds: 12,
                ticks_per_turn: 12 * TICKS_PER_SECOND,
                map_size: None,
                difficulty: None,
                site: None,
                rough: false,
                data_digest: h.data_digest(),
                crate_version: env!("CARGO_PKG_VERSION").to_owned(),
                build: Some(crate::buildid::CURRENT.to_owned()),
                prelude: None,
                playtest: false,
            }
        );

        let text = h.log().to_jsonl(&header);
        let mut lines = text.lines();
        let first: LogLine = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(first, LogLine::Header(header));

        let rest: Vec<LogLine> =
            lines.map(|l| serde_json::from_str(l).unwrap()).collect::<Vec<_>>();
        assert_eq!(rest, h.log().lines());
        assert_eq!(rest.len(), 4, "keys, turn, look, inspect");
        let LogLine::Keys { keys, label, note } = &rest[0] else { panic!("{:?}", rest[0]) };
        assert_eq!(keys::parse(keys).unwrap().len(), 5, "h <right*3> <enter>");
        assert_eq!(label.as_deref(), Some("harvest"));
        assert_eq!(note.as_deref(), Some("wood"));
        assert!(matches!(rest[1], LogLine::Turn { index: 1, .. }));
        assert_eq!(rest[2], LogLine::Look { x: 1, y: 1, w: 4, h: 4 });
        assert_eq!(rest[3], LogLine::Inspect { x: 2, y: 2 });
    }

    // ----------------------------------------------------------------------------------------
    // Parity: map-cell equality (#320's acceptance criteria)
    // ----------------------------------------------------------------------------------------

    /// A seed-7 game past its opening moments, a settler selected and the Build tool active
    /// with a building already chosen (its ghost on the map, not just its banner) -- one golden
    /// scenario per nation, the richest ordinary state `observe`, `screen` and `look` all have
    /// something to say about (docs/design/agent-play.md, "Enforcing and testing parity").
    /// Bounded to a few dozen turns, cheap enough for `ci --fast` (#291).
    fn mid_game(nation: Nation) -> Host {
        let mut h = host(nation);
        for _ in 0..20 {
            h.end_turn(50);
        }
        let name = h.app().session.world.units[0].name.clone();
        let select = h.act(&[ActionStep::Select { x: None, y: None, name: Some(name) }], None);
        assert!(select.error.is_none(), "{select:?}");
        let build = h.press_keys("u <enter>", None, None).unwrap();
        assert_eq!(build.refused, 0, "u and <enter> are never refused");
        assert_eq!(h.app().ui.tool, Tool::Build, "the Build tool is active");
        h
    }

    /// `Host::look`'s `things` glyph at every cell is the very glyph `--ascii` draws there: a
    /// mark never changes a cell's glyph, only its colour and modifier (`map`'s own doc
    /// comment), so this holds everywhere in the visible view, not just the plain tiles.
    #[test]
    fn looks_things_glyph_equals_the_ascii_frames_glyph_for_every_nation() {
        // 80x24: within `MAX_LOOK`, so the whole map region in one `look` lines up with the
        // whole map region of one `frame`.
        const SIZE: (u16, u16) = (80, 24);
        for nation in Nation::ALL {
            let mut h = mid_game(nation);
            let frame = h.frame(SIZE.0, SIZE.1);
            let frame_lines: Vec<&str> = frame.lines().collect();
            let ui = &h.app().ui;
            let (view, (vw, vh)) = (ui.view, ui.viewport());
            // The tool banner (top) covers its own row of the map area with its own text, not
            // a tile glyph (`UiState::visible`'s own doc comment).
            let top = if ui.banner() { BANNER_HEIGHT } else { 0 };
            let rows = (vh - top).max(1);
            let look = h.look(view.x, view.y + top, vw as u16, rows as u16);
            for (row, thing_line) in look.things.iter().enumerate() {
                let frame_row = top as usize + row;
                let frame_line = frame_lines.get(frame_row).copied().unwrap_or("");
                for (col, ch) in thing_line.chars().enumerate() {
                    let frame_ch = frame_line.chars().nth(col).unwrap_or(' ');
                    if ch == frame_ch {
                        continue;
                    }
                    // A real ascii collision (docs/design/agent-play.md, "Frames and keys":
                    // "ASCII glyphs collide"): this cell's own thing drew in a character this
                    // response's legend had already given to a different thing, so `CharPool`
                    // fell back to another one. Not a parity problem -- the legend still names
                    // this cell correctly -- as long as the frame's own character really is
                    // somebody else's in this legend, not an unrelated mismatch.
                    assert!(
                        look.legend.contains_key(&frame_ch.to_string()),
                        "{nation:?}: world ({},{}) (frame row {frame_row}, col {col}): look \
                         says {ch:?} but the frame says {frame_ch:?}, which isn't any \
                         description in this response's own legend {:?}",
                        view.x + col as i32,
                        view.y + top + row as i32,
                        look.legend,
                    );
                }
            }
        }
    }

    /// Every mark `Host::look` reports changes the look a mono palette (no colour, #320's
    /// "mono-palette modifier") would give its cell: the agent is never told about a mark a
    /// colourless human wouldn't also see some sign of, through bold, underline, reverse video
    /// or dim (`map::marks_effect`).
    #[test]
    fn looks_marks_change_the_mono_palette_look_of_their_cell_for_every_nation() {
        for nation in Nation::ALL {
            let mut h = mid_game(nation);
            // Settles the view at a known size first (`Host::frame`'s own `shell.resize`), so
            // the cursor -- always kept in view -- is inside this `look` region too.
            h.frame(80, 24);
            let (origin, (vw, vh)) = (h.app().ui.view, h.app().ui.viewport());
            let view = h.look(origin.x, origin.y, vw as u16, vh as u16);
            assert!(!view.marks.is_empty(), "{nation:?}: the cursor's own mark always shows");

            let app = h.app();
            let (session, ui) = (&app.session, &app.ui);
            let over = Overlays::gather(session, ui);
            let defs = &session.defs;
            let mono = Palette::new(defs, nation, ColorDepth::Never, true);
            for mark in &view.marks {
                let pos = Pos::new(mark.x, mark.y);
                let cell = cell_look(session, ui, &h.palette, &over, pos)
                    .expect("a mark is only ever reported on a tile that's on the map");
                // The Avatar, and a selected unit, already draw reversed in mono on their own
                // (`thing_look`'s own `mono || *selected` and `*selected` checks), with no mark
                // involved at all. A cursor or ghost mark landing on either can't add anything
                // a mono human would see apart from that -- not a parity problem, just this
                // thing's own look already covering what the mark would say.
                let self_reverses = matches!(cell.thing, Thing::Avatar { .. })
                    || matches!(cell.thing, Thing::Unit { selected: true, .. })
                    || matches!(cell.thing, Thing::Beast { selected: true, .. });
                if self_reverses {
                    continue;
                }
                let plain =
                    CellLook { thing: cell.thing.clone(), ground: cell.ground, marks: Vec::new() };
                let with_marks = style_cell(&cell, defs, &mono);
                let without = style_cell(&plain, defs, &mono);
                assert_ne!(
                    with_marks, without,
                    "{nation:?}: {:?} at ({},{}) should change the mono-palette look",
                    mark.kinds, pos.x, pos.y,
                );
            }
        }
    }

    /// `Host::cells` (#480) reports, for every on-map cell in a region, exactly the `thing` and
    /// `ground` text `Host::look`'s own legend would decode its glyph to, and the same marks:
    /// one more "says the same thing" check alongside this section's existing two, so a script
    /// reading `cells()` never learns anything `look()` wouldn't also say.
    #[test]
    fn cells_reports_exactly_what_looks_legend_would_decode_to() {
        for nation in Nation::ALL {
            let mut h = mid_game(nation);
            h.frame(80, 24);
            let (origin, (vw, vh)) = (h.app().ui.view, h.app().ui.viewport());
            let look = h.look(origin.x, origin.y, vw as u16, vh as u16);
            let cells = h.cells(origin.x, origin.y, vw as u16, vh as u16);
            assert_eq!(cells.len(), (vw as usize) * (vh as usize), "{nation:?}");
            for cell in &cells {
                let row = (cell.y - origin.y) as usize;
                let col = (cell.x - origin.x) as usize;
                let thing_ch = look.things[row].chars().nth(col).unwrap();
                let ground_ch = look.ground[row].chars().nth(col).unwrap();
                assert_eq!(
                    look.legend[&thing_ch.to_string()],
                    cell.thing,
                    "{nation:?} thing at ({},{})",
                    cell.x,
                    cell.y
                );
                assert_eq!(
                    look.legend[&ground_ch.to_string()],
                    cell.ground,
                    "{nation:?} ground at ({},{})",
                    cell.x,
                    cell.y
                );
                let want_marks: Vec<String> = look
                    .marks
                    .iter()
                    .find(|m| m.x == cell.x && m.y == cell.y)
                    .map(|m| m.kinds.clone())
                    .unwrap_or_default();
                assert_eq!(cell.marks, want_marks, "{nation:?} marks at ({},{})", cell.x, cell.y);
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // referee (#525)
    // ---------------------------------------------------------------------------------------

    /// A host on the "normal" preset (seasons on) playing 60-second turns, and its log after
    /// `turns` of them.
    fn played_with_seasons(turns: u32) -> (Host, RunLogHeader, Vec<LogLine>) {
        let mut h = Host::new(7, Nation::Water, None, Some("normal".into()), None, false)
            .unwrap()
            .with_turn_seconds(60);
        for _ in 0..turns {
            h.end_turn(1);
        }
        let (header, lines) = (h.header(), h.log().lines());
        (h, header, lines)
    }

    /// Replaying a log to its end scores exactly the live world (`Scorecard::compute` on the
    /// host that wrote it) and samples the winter's food as it begins. (The horizon's cut has its
    /// own, cheaper test in `crates/agent/tests/scorecard.rs`: this one pays for 48 game
    /// minutes twice.)
    #[test]
    fn referee_scores_a_replay_like_the_live_world_and_samples_winter_food() {
        use referee::score::ScoreDef;

        let def = ScoreDef::bundled();
        // Spring, summer and autumn are 15 minutes each: winter starts at turn 45.
        let (live, header, lines) = played_with_seasons(48);
        let want = referee::live(&live, &def);

        let all = referee::score(&header, &lines, None, &def).unwrap();
        assert_eq!(all.card, want);
        assert_eq!((all.played_turns, all.horizon_turns, all.log_turns), (48, 48, 48));
        assert_eq!(all.lines_used, lines.len());
        assert_eq!(all.reported.winter_food.len(), 1, "{:?}", all.reported.winter_food);
        let winter = all.reported.winter_food[0];
        assert!((45..=46).contains(&winter.turn), "winter began at turn {}", winter.turn);
        assert!(winter.people > 0 && winter.per_head() >= 0.0);
        assert_eq!(all.reported.idle_windows.len(), 4, "48 minutes is four 15-minute windows");
        assert!(all.reported.settler_samples > 0);
    }

    /// `Score` lines (and the other commentary) never change what a replay builds: a host
    /// resumed from a log with one is the same as one without.
    #[test]
    fn a_score_line_is_ignored_by_resume() {
        let mut h = host(Nation::Earth);
        h.end_turn(3);
        let (header, mut lines) = (h.header(), h.log().lines());
        let plain = Host::resume(&header, &lines).unwrap();
        lines.push(LogLine::Score {
            score: 1.0,
            progress: 0.5,
            care: 1.0,
            horizon: 3,
            attempt: Some(2),
            champion: None,
            build: None,
        });
        let scored = Host::resume(&header, &lines).unwrap();
        assert_eq!(scored.log(), plain.log());
        assert_eq!(scored.tick(), plain.tick());
        // And the line round-trips, with its optional fields left off when empty.
        let text = serde_json::to_string(lines.last().unwrap()).unwrap();
        assert!(text.contains("\"type\":\"score\"") && text.contains("\"attempt\":2"));
        assert!(!text.contains("champion"));
        assert_eq!(serde_json::from_str::<LogLine>(&text).unwrap(), *lines.last().unwrap());
    }

    /// Stands a study hall on open land near the settlers and turns `n` open tiles near it into
    /// great ruins, each designated for a search; then runs the game until `n` drafts wait.
    fn read_teaching_scrolls(h: &mut Host, n: usize) {
        use fn_sim::geom::Footprint;
        let app = h.app_mut();
        let home = app.session.world.units[0].pos;
        let open = |app: &App, p: Pos| {
            app.session.world.map.get(p).is_some_and(|t| {
                t.terrain == Terrain::Land && t.building.is_none() && t.resource.is_none()
            })
        };
        let foot = (2..20)
            .flat_map(|r: i32| (-r..=r).flat_map(move |d| [(d, -r), (d, r), (-r, d), (r, d)]))
            .map(|(dx, dy)| Footprint::new(Pos::new(home.x + dx, home.y + dy), 2, 2))
            .find(|f| f.tiles().chain(f.ring()).all(|p| open(app, p)))
            .expect("room for a study hall");
        app.session.world.units.retain(|u| !foot.contains(u.pos));
        let hall = app.session.defs.building_id("study_hall").unwrap();
        app.session.world.put_building(foot, hall, &app.session.defs);
        let great = app.session.defs.resource_id("great_ruins").unwrap();
        let spots: Vec<Pos> = (3..14)
            .flat_map(|r| {
                [
                    Pos::new(foot.anchor.x - r, foot.anchor.y),
                    Pos::new(foot.anchor.x, foot.anchor.y - r),
                ]
            })
            .filter(|&p| open(app, p))
            .take(n)
            .collect();
        for &pos in &spots {
            app.session.world.map[pos].resource = Some(great);
        }
        app.session.world.map_changed();
        for &pos in &spots {
            app.session.apply(Command::DesignateHarvest { pos }).unwrap();
        }
        for _ in 0..120 {
            if app.session.world.teaching_offers().len() >= n {
                return;
            }
            app.run_ticks(500);
        }
        panic!("the scrolls were never read");
    }

    fn teachings(h: &Host) -> TeachingsView {
        match h.screen("research").unwrap() {
            ScreenView::Research(v) => v.teachings.expect("a teaching scroll was read"),
            _ => unreachable!(),
        }
    }

    /// `keep_teaching` (#744) plays drafts through the LOST TEACHING box: from the box when it
    /// is open, through the research screen's TEACHINGS column when it isn't, and refuses a
    /// teaching no draft offers or one in a later draft. `screen {"research"}` lists the
    /// drafts, then the kept and lost teachings.
    #[test]
    fn act_keep_teaching_plays_a_draft_through_the_box() {
        let mut h = host(Nation::Air);
        let before = h.screen("research").unwrap();
        assert!(matches!(before, ScreenView::Research(ref v) if v.teachings.is_none()));
        read_teaching_scrolls(&mut h, 2);
        assert_eq!(h.app().ui.modal, Some(Modal::Teaching), "the first draft opened the box");
        let view = teachings(&h);
        assert_eq!(view.offers.len(), 2);
        assert_eq!(view.offers[0].hall, "Meditation Pavilion");
        assert!(view.offers.iter().all(|o| o.teachings.len() == 2));
        assert!(view.offers[0].teachings.iter().all(|t| t.cost == "250 pts + scroll"));
        let first: Vec<String> = view.offers[0].teachings.iter().map(|t| t.name.clone()).collect();
        let second: Vec<String> = view.offers[1].teachings.iter().map(|t| t.name.clone()).collect();

        // Not on offer, or in the later draft: refused, nothing pressed.
        let r = h.act(&[ActionStep::KeepTeaching { tech: "Not A Teaching".into() }], None);
        assert!(r.error.unwrap().reason.contains("no draft offers"));
        assert!(r.keys.is_empty());
        let r = h.act(&[ActionStep::KeepTeaching { tech: second[0].clone() }], None);
        assert!(r.error.unwrap().reason.contains("later draft"));
        assert!(r.keys.is_empty());

        // The box closed: through the TEACHINGS column.
        h.act(&[ActionStep::Keys { script: "<esc>".into() }], None);
        assert_eq!(h.app().ui.modal, None);
        let r = h.act(&[ActionStep::KeepTeaching { tech: first[1].clone() }], None);
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!(r.keys.first().map(String::as_str), Some("t"));
        assert_eq!(r.notices[0].notice, format!("Kept {}", first[1]));
        // The next draft follows in the box: kept from there with the arrows alone.
        assert_eq!(h.app().ui.modal, Some(Modal::Teaching));
        let r = h.act(&[ActionStep::KeepTeaching { tech: second[0].clone() }], None);
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!(r.keys, ["<down>", "<enter>"]);
        assert_eq!(h.app().ui.modal, None);

        let view = teachings(&h);
        assert!(view.offers.is_empty());
        let mut kept = view.kept.clone();
        kept.sort();
        let mut want = vec![first[1].clone(), second[0].clone()];
        want.sort();
        assert_eq!(kept, want);
        assert_eq!(view.lost.len(), 2);
        assert!(view.lost.contains(&first[0]) && view.lost.contains(&second[1]));
    }
}

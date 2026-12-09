//! The MCP tools `fn_agent serve` exposes (docs/design/agent-play.md, "Observation", "Action"):
//! `briefing`, `observe`, `look`, `inspect`, `screen`, `frame`, `act` and `end_turn`, each with a
//! JSON Schema for `tools/list` and a handler that reads or presses keys through a
//! [`fn_tui::surface::Host`] and never anything else.
//!
//! The note on #317 (and #313's "What racers may know"): **this module's tool list is the whole
//! surface a sandboxed racer should have.** A harness that wants an agent limited to the game's
//! own knowledge has to grant only these tools (no shell, no file reads of `docs/` or `data/`,
//! no web) -- that is a setting of whatever runs the agent (an MCP client's tool allow-list, for
//! instance), and nothing in this crate or in a test can enforce it. See the crate's own doc
//! comment for the harness recipe.
//!
//! `run_script` ([`Tools::with_scripts`], `--scripts`) is the one addition
//! docs/design/agent-scripting.md makes: it still only reaches `Host` through
//! [`crate::script::run`], which is itself built from the same `act`/`keys`/`end_turn` this
//! module's other tools call, so granting it adds no capability a sandboxed racer wouldn't
//! already have.

use fn_tui::surface::{ActionStep, Host, LogLine};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::runlog::Writer;
use crate::script::{self, Library, Limits as ScriptLimits};
use crate::trial::{self, Trial};

/// Every tool's name, description and input schema, in the order `tools/list` returns them.
pub fn list() -> Vec<Value> {
    let empty = json!({"type": "object", "properties": {}});
    let coord = json!({
        "type": "object",
        "properties": {"x": {"type": "integer"}, "y": {"type": "integer"}},
        "required": ["x", "y"],
    });
    vec![
        json!({
            "name": "briefing",
            "description": "The nation, seed, turn length and the key help: in-game knowledge \
                             only, no rules text from docs/ or data/.",
            "inputSchema": empty,
        }),
        json!({
            "name": "observe",
            "description": "Turn, clock, season, tool, notice, people, research (with \
                             notes: what a tech held at 100% waits for, such as an item bill), \
                             stores, stockpile capacity (tiles designated, how many hold something, and \
                             the per-tile cap), endeavor, the cursor's own tile and alerts since \
                             the last turn. Free: changes nothing and takes no game time.",
            "inputSchema": empty,
        }),
        json!({
            "name": "look",
            "description": "A map region (things, ground and marks, with a legend), at most \
                             64x40. A legend character always means the same thing for the \
                             whole session, even across different regions, so there's no need \
                             to re-check it once learned.",
            "inputSchema": json!({
                "type": "object",
                "properties": {
                    "x": {"type": "integer"}, "y": {"type": "integer"},
                    "w": {"type": "integer"}, "h": {"type": "integer"},
                },
                "required": ["x", "y", "w", "h"],
            }),
        }),
        json!({
            "name": "inspect",
            "description": "That tile's Cursor-section lines, as if the cursor sat there.",
            "inputSchema": coord,
        }),
        json!({
            "name": "screen",
            "description": "nation, research, endeavor, log, help, build or bend, as data. \
                             `build` is the Build modal's own list (name, size, cost, locked \
                             or unlocked), the same text the modal shows, without opening it. \
                             `bend` is the Bend tool banner's own content, readable whichever \
                             tool is active: the abilities this settlement can use now, in the \
                             order the abilities list shows them (name, caster count, and which \
                             one the banner names now). An ability it can't use yet isn't \
                             listed, as the banner never shows one. `research` also has \
                             `teachings` once a teaching scroll has been read: the drafts \
                             waiting (oldest first, each teaching's name, cost, unlock and \
                             reason), the teachings kept and lost, and how many are left to \
                             find. Once the Harmony Gate stands it also has `newcomers`, the From \
                             newcomers page: a column per other nation (title with its residents \
                             here) of techs to borrow, then FUSIONS, each card as on the tree. \
                             The `research` step sets them by name. `endeavor` has `tasks` \
                             while a gate stage with tasks is under way (the Four Pillars, the \
                             Arch's beam lift): each task's name, who may do it, materials \
                             delivered of its cost, the chi it needs, and where it stands \
                             (waits for the stage's work, needs materials, open and waiting \
                             for a bender with the chi, under way, done). In the United \
                             City, `endeavor`'s `united` adds standing, the Goods tab's rows and \
                             the spirits. `good` and `planner` read the good screen or the \
                             pipeline planner while it's open (G, Tab to the Goods tab, the \
                             arrows to a good, then O for its screen or Enter for the planner; \
                             Up and Down change the planner's rate, Left and \
                             Right move its pointer). `traders` is the Traders screen, always \
                             readable: `camped`, the caravan's `name`, when it `leaves`, and its \
                             `offers` (deals, then the request, each with `give`, `get`, how \
                             many times `taken` and, while owed, `under_way`: what is delivered \
                             of the cost), or `away` with when the next is due.",
            "inputSchema": json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "enum": ["nation", "research", "endeavor", "log", "help", "build", "bend", "good", "planner", "traders"],
                    },
                },
                "required": ["name"],
            }),
        }),
        json!({
            "name": "frame",
            "description": "The rendered frame as ASCII text: the parity escape hatch. w/h \
                             (default 120x40) are clamped up to the smallest the renderer \
                             supports (80x24) instead of rendering that too-small notice; \
                             `clamped` names the size actually used when either was raised.",
            "inputSchema": json!({
                "type": "object",
                "properties": {"w": {"type": "integer"}, "h": {"type": "integer"}},
            }),
        }),
        json!({
            "name": "act",
            "description": "Runs named steps in order, each lowered to the keys a player would \
                             press: designate {tool: harvest|remove|clear|stockpile|bend|sow, \
                             from, to, standing?, ability?}, build {building, from, \
                             to}, select {x,y} or {name}, research {tech}, cursor {x,y}, keys \
                             {script}, gate {x,y}, cancel_gate, keep_teaching {tech}, recipe {x,y,recipe}. \
                             `recipe` sets the building at (x,y) to the recipe making the \
                             named good (\"Lanterns\"); an unknown name, a building with \
                             no recipe to set or a locked recipe is an error and presses \
                             nothing. `gate` and `recipe` also report an error when the game \
                             refuses them (a tree in the way). \
                             `keep_teaching` keeps a teaching from the oldest pending draft \
                             (screen research's `teachings.offers`) and loses the rest of it. \
                             `gate` places the endeavor's \
                             gate with its top-left tile on (x,y) once the endeavor is Ready \
                             (screen endeavor's `action` says so); `cancel_gate` withdraws its \
                             site before work on it starts. `standing` (harvest only) re-queues the designation when \
                             the resource ripens again, and over farm plots and herb gardens it \
                             makes each plot re-sow itself after every harvest (needs Calendar). \
                             A `sow` mark is spent on one sowing, and a reaped plot is Empty \
                             again until it is marked once more. `remove` takes away everything the \
                             player made in the rectangle: harvest, bend, sow and clear marks, \
                             unfinished build sites, stockpile tiles (their goods drop to be \
                             hauled) and finished buildings (marked to be taken down), skipping \
                             landmarks; it has no flags, and an empty rectangle removes \
                             nothing. A building marked to be taken down says so in `inspect` \
                             (\"Press K to keep it\"): `cursor` onto it and `keys` \"k\" takes \
                             the mark back. `clear` is the ground only (trees, rock, plants). \
                             `ability` (bend only) is the ability's own \
                             name as the Bend tool's own banner shows it, taken from \
                             screen bend's list (each nation's abilities are its own, so \
                             never a name from memory); it's lowered to the bend key (which \
                             opens the abilities list on the ability active now), as many \
                             arrow presses as reach its row, and Enter; with none given, the \
                             bend key and Enter re-arm the ability active now. `caster` (bend \
                             only) asks the bend of one settler, by name from screen nation's \
                             roster: only they claim it, once their chi covers it, and their \
                             needs still come first; it is lowered to selecting them first. \
                             Without one, a settler left selected is let go first, so the bend \
                             stays open to anyone. A step that can't be \
                             planned (an unknown tech, a building the Build modal doesn't \
                             offer, a tile off the map, standing on the wrong \
                             tool, an ability that's unknown, locked or not for the bend tool, \
                             ...) presses nothing and the steps after it don't run. The \
                             result's `notices` carries each designate or build step's own \
                             'N done, M skipped: reason' text (remove's own breaks the done \
                             count out by kind instead, and a sow names a plot that's already \
                             sown or marked instead of the misleading 'not a farm plot'), so a \
                             mostly-skipped rectangle (an impassable tile, say) is obvious \
                             right away instead of only in a later `observe`.",
            "inputSchema": json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "step": {
                                    "type": "string",
                                    "enum": [
                                        "designate", "build", "select", "research", "cursor",
                                        "keys", "gate", "cancel_gate", "keep_teaching",
                                        "recipe",
                                    ],
                                },
                                "tool": {
                                    "type": "string",
                                    "enum": [
                                        "harvest", "remove", "clear", "stockpile", "bend", "sow",
                                    ],
                                },
                                "building": {"type": "string"},
                                "from": coord,
                                "to": coord,
                                "standing": {"type": "boolean"},
                                "ability": {"type": "string"},
                                "caster": {"type": "string"},
                                "x": {"type": "integer"},
                                "y": {"type": "integer"},
                                "name": {"type": "string"},
                                "tech": {"type": "string"},
                                "script": {"type": "string"},
                            },
                            "required": ["step"],
                        },
                    },
                    "note": {
                        "type": "string",
                        "description": "A one-line reason, at most 80 characters, shown to \
                                        watchers and logged; never affects the game.",
                    },
                },
                "required": ["steps"],
            }),
        }),
        json!({
            "name": "end_turn",
            "description": "Runs turns of turn_seconds game seconds each (the host owns the \
                             clock); stops early at the end of the first turn with an alert \
                             worth stopping for -- a death, an arrival, an endeavor event \
                             (including a settler becoming a bending master), a finished tech, \
                             a season event, or a bend that failed; a bend that merely finished \
                             is routine and never stops it on its own -- or a need flag that \
                             wasn't already up when this call started and hasn't shown yet in \
                             this same call (a flag that flickers on and off only counts once). \
                             The result's `stopped` names why it stopped early, or is null when \
                             every requested turn ran. Every alert is still in the result's own \
                             `alerts` list either way.",
            "inputSchema": json!({
                "type": "object",
                "properties": {"turns": {"type": "integer", "default": 1}},
            }),
        }),
    ]
}

/// `run_script`'s own entry, added to [`Tools::list`] only once [`Tools::with_scripts`] has
/// turned it on (`fn_agent serve --scripts`, docs/design/agent-scripting.md's own "`run_script`"):
/// not in [`list`] itself, since a sandboxed racer with no `--scripts` flag should never even
/// see it offered.
fn run_script_tool() -> Value {
    json!({
        "name": "run_script",
        "description": "Runs code (embedded Rhai: no import, no clock, no RNG) against the \
                         same Host this server's other tools read and act through -- observe, \
                         look, inspect, screen, act(steps, note), keys(script, note), \
                         wait(turns) (at least 1, Host::end_turn(1) per turn), events() \
                         (#{turn, kind, text} since this run started) and wake(msg). Give \
                         either `name` (a `save_script`d script's own latest version) or \
                         `code` (an ad hoc, unsaved one), not both or neither. `memory` is a \
                         map that persists across run_script calls in this session (#{...}, \
                         read and written as a normal variable); a write over data/agent.toml's \
                         own memory_bytes fails the whole run with a clear error and keeps the \
                         memory from before. Stops and returns once the script returns \
                         (`done`, with its own value), errors (`error`, with message and \
                         line:col), calls `wake(msg)` (`asked`), a `wake_on` event lands \
                         during a `wait` (`event`), uses up `turns` (`budget`), reaches the \
                         live game's horizon where it has one (`horizon`: not a fault, the \
                         game just ends there), or does more \
                         than the operation budget between two `wait`s (`runaway`; every \
                         `wait` starts the count again, and its `why` names the line it \
                         stopped on). The result is the wake \
                         report: reason, why, script name and version (if run by name), the \
                         turns actually run, the clock span, a since_start diff (people, store \
                         deltas, event counts, deduplicated texts), act counts with the last \
                         failure, the script's own log tail, the resulting memory, and the \
                         final `observe`. Inline `code` is a read-only probe: it may call \
                         observe, look, inspect, cells, can_build, screen, events, plan, log \
                         and read memory, but act, keys, wait and the helpers that act or \
                         wait (designate_near, build_near, wait_until) fail with \"probes \
                         can't act: put this in the governor, or in the plan\" and press \
                         nothing. Every action comes from a save_script'd script run by name.",
        "inputSchema": json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Runs this saved script's own latest version instead of \
                                    inline code; give name or code, not both.",
                },
                "code": {"type": "string"},
                "turns": {"type": "integer"},
                "note": {
                    "type": "string",
                    "description": "An ad hoc (`code`) run's own tag for every act/keys step \
                                    this run makes in the log, e.g. \"[keep-fed]\"; defaults \
                                    to \"script\" with none given. Ignored for a `name` run, \
                                    which is always tagged by its own name and version.",
                },
                "wake_on": {
                    "type": "array",
                    "items": {
                        "type": "string",
                        "enum": ["death", "arrival", "tech", "endeavor", "season", "stockpile",
                                  "bend_failed", "need", "caravan"],
                    },
                    "description": "Which events a `wait` stops the whole script for \
                                    (`\"event\"`); defaults to data/agent.toml's own \
                                    `default_wake` (death, need, endeavor). Every other kind \
                                    still shows in `events()` for the script to handle itself.",
                },
            },
        }),
    })
}

/// `save_script`'s own entry (#479, docs/design/agent-scripting.md's own "`save_script`"):
/// stores `code` under `name` in this session's own library, bumping its version.
fn save_script_tool() -> Value {
    json!({
        "name": "save_script",
        "description": format!(
            "Stores code under name in this session's own script library, bumping its \
             version (1 for a new name, one more otherwise, even if code is unchanged). \
             run_script {{name}} then runs this, and scripts {{}} lists it. Logged right \
             away (#480), so a script that's saved but never run in this session is still \
             restored by --resume. Layout (#557): {} A save never fails over layout; the \
             result carries a \"hint\" when lines pass {} characters.",
            script::style::LAYOUT_RULES,
            script::style::LONG_LINE_HINT_THRESHOLD,
        ),
        "inputSchema": json!({
            "type": "object",
            "properties": {"name": {"type": "string"}, "code": {"type": "string"}},
            "required": ["name", "code"],
        }),
    })
}

/// `sdk_reference`'s own entry (#480, docs/design/agent-scripting.md's own "The SDK"): the
/// plumbing's own signatures and the porcelain layer's own `///` doc comments, both read back
/// from the registered functions and the compiled `prelude.rhai` rather than kept by hand, so
/// this can't say anything the code doesn't actually do. `action_steps` (#508) names every
/// shape `act`'s own `steps` argument accepts.
fn sdk_reference_tool() -> Value {
    json!({
        "name": "sdk_reference",
        "description": "The run_script SDK, in two layers: plumbing (observe, look, cells, \
                         inspect, screen, can_build, act, keys, wait, events, wake, log -- the \
                         same calls every run_script uses) and porcelain (prelude.rhai's own find, \
                         designate_near, build_near, wait_until, stalled, store, idle and need, \
                         loaded before every script). Each plumbing entry is #{signature, doc}; \
                         each porcelain entry is #{name, params, doc}, doc straight from the \
                         function's own /// comment. action_steps names every shape act's own \
                         steps argument accepts (designate, build, select, research, cursor, \
                         keys, gate, cancel_gate, keep_teaching, recipe), each a #{step, fields, example}. Probes (inline run_script code) \
                         may call only the reads -- observe, look, inspect, cells, can_build, \
                         screen, events, plan, log, find, store, idle, need -- and never act, \
                         keys, wait or the helpers built on them; those need a saved script.",
        "inputSchema": json!({"type": "object", "properties": {}}),
    })
}

/// `scripts`'s own entry (#479): every saved script this session knows, with its version and
/// its last `run_script` call's own outcome and turns run.
fn scripts_tool() -> Value {
    json!({
        "name": "scripts",
        "description": "Every script save_script has stored this session (or --carry-in \
                         preloaded): name, version, line count, and its last run_script call's \
                         own outcome (null, reason \"done\"/\"error\"/... until it's been run \
                         at least once) and turns run. Sources are left out of the list: \
                         scripts {name} returns that one script's current source too, so you \
                         can read the governor you were handed and revise it with save_script \
                         instead of rewriting it. An unknown name is an error that lists the \
                         saved ones.",
        "inputSchema": json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "One saved script to read, with its source.",
                },
            },
        }),
    })
}

/// `notes`'s own entry (#479): the agent's own lab notes, read or appended one line at a time.
fn notes_tool() -> Value {
    json!({
        "name": "notes",
        "description": "Reads this session's own lab notes (one line per past finding -- a \
                         script's own root cause, a fix, an SDK gap), or appends one more with \
                         append. Always returns the full list, oldest first.",
        "inputSchema": json!({
            "type": "object",
            "properties": {
                "append": {"type": "string", "description": "One more line to add."},
            },
        }),
    })
}

/// `plan`'s own entry (#524, docs/design/agent-hillclimb.md, "Within a run: a governor and a
/// plan"): the model's intent as data, which scripts read with `plan()`.
fn plan_tool() -> Value {
    json!({
        "name": "plan",
        "description": "The plan: your intent held as data (a JSON map), read by scripts with \
                         plan() so a standing governor script can act on it. With neither \
                         argument, returns the current plan. `set` (an object) replaces it; \
                         `merge` (an object) shallow-merges top-level keys, a null value \
                         removing a key. Capped at data/agent.toml's own plan_bytes: a bigger \
                         plan is an error and leaves the plan as it was. Logged on every \
                         change and restored by --resume. Keys are yours; the conventional \
                         ones (goal, order, research, build, targets) are in sdk_reference. A \
                         running script sees the plan as of when it started, so re-run the \
                         governor after an edit that matters now.",
        "inputSchema": json!({
            "type": "object",
            "properties": {
                "set": {"type": "object", "description": "Replaces the whole plan."},
                "merge": {
                    "type": "object",
                    "description": "Top-level keys to replace or add; null removes a key.",
                },
            },
        }),
    })
}

/// Deserializes `arguments` into `T`, naming the tool in any error so a bad call says which
/// field it got wrong.
fn args<T: for<'de> Deserialize<'de>>(tool: &str, arguments: Value) -> Result<T, String> {
    serde_json::from_value(arguments).map_err(|e| format!("{tool}: {e}"))
}

fn ok<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("every tool result serializes")
}

/// The longest a [`LogLine::Call`]'s own `summary` is ever allowed to run (#497,
/// docs/design/agent-studio.md, "A new log line: `call`").
const CALL_SUMMARY_MAX: usize = 60;

/// `Tools::call`'s own `summary`, built from `tool`'s raw `arguments` alone (docs/design/
/// agent-studio.md, "A new log line: `call`"): never a result (nothing is known yet -- this
/// runs before `Tools::dispatch`), never wall-clock time, and never a `run_script`'s own code.
/// Most tools have nothing worth summarizing and get `""` (`observe`, `briefing`, `inspect`,
/// `save_script`, `scripts`, `sdk_reference`, and anything unrecognised). A malformed or missing
/// argument just falls back to this same empty shape rather than erroring -- `Tools::dispatch`
/// still reports the real error right after this line is written.
fn call_summary(tool: &str, arguments: &Value) -> String {
    let get_str = |key: &str| arguments.get(key).and_then(Value::as_str);
    let get_i64 = |key: &str| arguments.get(key).and_then(Value::as_i64);
    let get_u64 = |key: &str| arguments.get(key).and_then(Value::as_u64);
    let summary = match tool {
        "look" => format!(
            "({},{}) {}x{}",
            get_i64("x").unwrap_or_default(),
            get_i64("y").unwrap_or_default(),
            get_u64("w").unwrap_or_default(),
            get_u64("h").unwrap_or_default(),
        ),
        "act" => {
            let steps = arguments.get("steps").and_then(Value::as_array).map_or(0, Vec::len);
            match get_str("note").filter(|n| !n.is_empty()) {
                Some(note) => format!("{steps} steps {note:?}"),
                None => format!("{steps} steps"),
            }
        }
        "run_script" => {
            let label = get_str("name").map_or_else(|| "ad hoc".to_owned(), str::to_owned);
            match get_u64("turns") {
                Some(turns) => format!("{label} {turns}t"),
                None => label,
            }
        }
        "end_turn" => get_u64("turns").unwrap_or(1).max(1).to_string(),
        "test_governor" => match (get_u64("seed"), get_u64("turns")) {
            (Some(seed), Some(turns)) => format!("seed {seed} {turns}t"),
            (Some(seed), None) => format!("seed {seed}"),
            (None, Some(turns)) => format!("{turns}t"),
            (None, None) => String::new(),
        },
        "screen" => get_str("name").unwrap_or_default().to_owned(),
        "frame" => {
            let (default_w, default_h) = fn_tui::cli::DEFAULT_SIZE;
            format!(
                "{}x{}",
                get_u64("w").map_or(default_w, |w| w as u16),
                get_u64("h").map_or(default_h, |h| h as u16),
            )
        }
        // Only which half of the tool was used, never the plan itself.
        "plan" => {
            if arguments.get("set").is_some() {
                "set".to_owned()
            } else if arguments.get("merge").is_some() {
                "merge".to_owned()
            } else {
                String::new()
            }
        }
        // The name read, never the source (that's in the result, not the one-line summary).
        "scripts" => get_str("name").unwrap_or_default().to_owned(),
        "notes" => match get_str("append").filter(|a| !a.is_empty()) {
            Some(_) => "append".to_owned(),
            None => String::new(),
        },
        _ => String::new(),
    };
    summary.chars().take(CALL_SUMMARY_MAX).collect()
}

#[derive(Deserialize)]
struct LookArgs {
    x: i32,
    y: i32,
    w: u16,
    h: u16,
}

#[derive(Deserialize)]
struct InspectArgs {
    x: i32,
    y: i32,
}

#[derive(Deserialize)]
struct ScreenArgs {
    name: String,
}

#[derive(Deserialize, Default)]
struct FrameArgs {
    w: Option<u16>,
    h: Option<u16>,
}

#[derive(Deserialize)]
struct ActArgs {
    steps: Vec<ActionStep>,
    note: Option<String>,
}

#[derive(Deserialize, Default)]
struct EndTurnArgs {
    turns: Option<u32>,
}

#[derive(Deserialize, Default)]
struct RunScriptArgs {
    name: Option<String>,
    code: Option<String>,
    turns: Option<u32>,
    note: Option<String>,
    wake_on: Option<Vec<fn_tui::surface::EventKind>>,
}

#[derive(Deserialize)]
struct SaveScriptArgs {
    name: String,
    code: String,
}

#[derive(Deserialize, Default)]
struct PlanArgs {
    set: Option<Value>,
    merge: Option<Value>,
}

#[derive(Deserialize, Default)]
struct ScriptsArgs {
    name: Option<String>,
}

#[derive(Deserialize, Default)]
struct TestGovernorArgs {
    seed: Option<u64>,
    turns: Option<u32>,
    detail: Option<bool>,
}

/// What a `test_governor` call tests (#639): the saved governor's code, the plan, the map and the
/// turns, and whether the long trace was asked for. Two calls with the same key give the same
/// verdict, so the second is a repeat.
#[derive(Debug, Clone, PartialEq)]
struct TestKey {
    code: String,
    plan: Value,
    seed: u64,
    turns: u32,
    detail: bool,
}

impl TestKey {
    /// The call's log summary: the resolved map and turns (so a log shows what a bare call
    /// tested, and a resumed session can rebuild the keys from it), led by the repeat prefix
    /// when it repeated an earlier test.
    fn summary(&self, repeat: bool) -> String {
        format!(
            "{}seed {} {}t{}",
            if repeat { fn_runfmt::REPEAT_TEST_PREFIX } else { "" },
            self.seed,
            self.turns,
            if self.detail { " detail" } else { "" },
        )
    }

    /// The inverse of [`Self::summary`] for a call that ran a test, given the governor and plan
    /// it ran with. `None` for a summary of any other shape (a refused call's).
    fn from_summary(summary: &str, code: &str, plan: &Value) -> Option<Self> {
        let rest = summary.strip_prefix("seed ")?;
        let (seed, rest) = rest.split_once(' ')?;
        let (turns, rest) = rest.split_once('t')?;
        let detail = match rest {
            "" => false,
            " detail" => true,
            _ => return None,
        };
        Some(Self {
            code: code.to_owned(),
            plan: plan.clone(),
            seed: seed.parse().ok()?,
            turns: turns.parse().ok()?,
            detail,
        })
    }
}

/// The tests a log holds (#639), in order: for each fresh `test_governor` call, the governor and
/// plan the log's `Script` and `Plan` lines had set by then. A call with no governor saved
/// before it was refused and has none.
fn tested_in(lines: &[LogLine]) -> Vec<TestKey> {
    let mut governor: Option<&str> = None;
    let mut plan = json!({});
    let mut keys = Vec::new();
    for line in lines {
        match line {
            LogLine::Script { name, version, code, .. }
                if name == crate::scorecard::GOVERNOR && *version >= 1 =>
            {
                governor = Some(code);
            }
            LogLine::Plan { plan: p } => plan = p.clone(),
            LogLine::Call { summary, .. } if line.is_fresh_test() => {
                if let Some(code) = governor
                    && let Some(key) = TestKey::from_summary(summary, code, &plan)
                {
                    keys.push(key);
                }
            }
            _ => {}
        }
    }
    keys
}

#[derive(Deserialize, Default)]
struct NotesArgs {
    append: Option<String>,
}

/// Wraps a [`Host`] and the run log [`Writer`]: the one place `tools/call` dispatches to.
///
/// Logging doesn't duplicate [`Host`]'s own bookkeeping: `Host` already keeps a `RunLog` of
/// every `Keys`, `Look`, `Inspect` and `Turn` entry a call makes (`press_keys`, `act`, `look`,
/// `inspect`, `end_turn`), in the one schema `fn_tui::surface::LogLine` defines (#324). After
/// every call, [`Self::flush_new_lines`] writes whatever of `host.log().lines()` wasn't on disk
/// yet, so the file is exactly what a live `fn_tui --watch` or a later `fn_agent keys` reads
/// back -- the same lines [`Host`]'s own tests already check.
pub struct Tools<W: std::io::Write> {
    host: Host,
    log: Writer<W>,
    /// How many of `host.log().lines()` are already flushed to `log`.
    written: usize,
    /// `Some` once [`Self::with_scripts`] has turned `run_script` on (`fn_agent serve
    /// --scripts`); `None` keeps this session's tool list exactly what it was before #477, the
    /// sandboxed racer's whole surface (the crate's own doc comment).
    scripts: Option<ScriptLimits>,
    /// `save_script`'s own library, `run_script {name}`'s own source (#479): empty for a fresh
    /// session, rebuilt from the log by [`Self::resume`] otherwise.
    library: Library,
    /// `run_script`'s own `memory`, persisted across calls in this session (#479): always a
    /// JSON object, `{}` for a fresh session.
    memory: Value,
    /// `notes`'s own lab notes, oldest first (#479): empty for a fresh session.
    notes: Vec<String>,
    /// The `plan` tool's map (#524): always a JSON object, `{}` for a fresh session, the latest
    /// `Plan` log line's for a resumed one.
    plan: Value,
    /// `Some` once [`Self::with_trial`] has turned `test_governor` on (#561): the train seeds and
    /// horizon a test may use.
    trial: Option<Trial>,
    /// How many `test_governor` calls this attempt has made, rejected ones included: the log's
    /// own `call` lines when resumed, so a chunked attempt shares one count.
    trial_calls: u32,
    /// The tests this attempt has run (#639), each with the verdict it returned if this session
    /// ran it (a resumed one only knows the key, from the log). A `test_governor` call that
    /// matches one is a repeat: it gets the earlier verdict and spends no test.
    tested: Vec<(TestKey, Option<Value>)>,
    /// `Some(N)` once [`Self::with_horizon`] has stopped live play at turn N (a campaign attempt,
    /// #569): no tool advances the game past it.
    horizon: Option<u32>,
    /// Tool calls made while the game stood at its horizon, this one included. Past
    /// [`HORIZON_GRACE_CALLS`] a call is refused: the session is over.
    horizon_calls: u32,
    /// The `call` lines after the log's last `turn` line when resumed (0 for a fresh session):
    /// what [`Self::with_horizon`] starts [`Self::horizon_calls`] from if the game is already at
    /// its horizon, so a resumed session doesn't get the grace over again.
    tail_calls: u32,
}

/// How many tool calls a session gets once the game has reached its horizon (#569). Live play
/// can't go on, so what is left is finishing up: `test_governor` (at most
/// `data/agent.toml`'s `[attempt] max_tests` of them, #570), the `save_script` that fixes what a
/// test showed, the plan and notes, and a look at the result. Calls past it are refused with a
/// plain "stop now". It bounds what an attempt can spend after the horizon whatever
/// `--chunk-calls` (which only asks the model to stop) says.
///
/// Chosen with the test limit (30): a test and the edit it asks for are a pair of calls, so an
/// attempt that saves every test for the end needs 60, and the rest (the plan, the notes, a
/// `scripts` read, the last save) fits in 20 more. `the_grace_fits_every_test_as_a_pair` pins
/// the relation. The price of the headroom is bounded: a model that stops when it is done spends
/// nothing of it, and one that doesn't is stopped after 80 calls of a context that has already
/// been paid for (cache reads), not 80 fresh games.
pub const HORIZON_GRACE_CALLS: u32 = 80;

impl<W: std::io::Write> Tools<W> {
    /// Wraps `host` and `log`, writing the header at once (`Host::header`): what the run was
    /// made against, so a later `fn_tui --watch` or `fn_agent keys` can tell.
    pub fn new(host: Host, mut log: Writer<W>) -> Result<Self, String> {
        log.write_header(&host.header()).map_err(|e| e.to_string())?;
        Ok(Self {
            host,
            log,
            written: 0,
            scripts: None,
            library: Library::new(),
            memory: json!({}),
            notes: Vec::new(),
            plan: json!({}),
            trial: None,
            trial_calls: 0,
            tested: Vec::new(),
            horizon: None,
            horizon_calls: 0,
            tail_calls: 0,
        })
    }

    /// Wraps a [`Host`] built with [`fn_tui::surface::Host::resume`] and a `log` that's already
    /// had its header and every replayed line written (`fn_agent serve --resume`, #341):
    /// `written` starts at `host.log().lines().len()`, not 0, so [`Self::call`]'s first flush
    /// appends only what's new instead of writing the replayed lines a second time. `lines` are
    /// that same log's own lines (`fn_tui::watch::read_file`, minus any `End`), replayed by
    /// [`rebuild_session`] into this session's own script library, `memory`, lab notes and plan
    /// (#479, docs/design/agent-scripting.md, "Memory across sessions") -- the same state a
    /// live session reached, not a fresh one.
    pub fn resume(host: Host, log: Writer<W>, lines: &[LogLine]) -> Self {
        let written = host.log().lines().len();
        let (library, memory, notes, plan) = rebuild_session(lines);
        // A repeat spent no test (#639).
        let trial_calls = lines.iter().filter(|l| l.is_fresh_test()).count() as u32;
        let tested = tested_in(lines).into_iter().map(|k| (k, None)).collect();
        let tail_calls = lines
            .iter()
            .rev()
            .take_while(|l| !matches!(l, LogLine::Turn { .. }))
            .filter(|l| matches!(l, LogLine::Call { .. }))
            .count() as u32;
        Self {
            host,
            log,
            written,
            scripts: None,
            library,
            memory,
            notes,
            plan,
            trial: None,
            trial_calls,
            tested,
            horizon: None,
            horizon_calls: 0,
            tail_calls,
        }
    }

    /// Preloads a fresh session with the handoff JSON `handoff` (`fn_agent serve --carry-in`,
    /// #530, [`crate::carry::lines`]): writes its `script`, `note` and `plan` lines to the log
    /// and puts the scripts, notes and plan they describe into this session's library, lab notes
    /// and plan, as if the model had made those calls. Call it before the first tool call;
    /// needs `--scripts`.
    pub fn carry_in(&mut self, handoff: &str) -> Result<(), String> {
        let cap = self.require_scripts("--carry-in")?.plan_bytes;
        let lines = crate::carry::lines(handoff, cap)?;
        for line in &lines {
            self.log.write_line(line).map_err(|e| e.to_string())?;
        }
        let (library, _memory, notes, plan) = rebuild_session(&lines);
        self.library = library;
        self.notes = notes;
        self.plan = plan;
        Ok(())
    }

    /// Turns `run_script` on for this session (`fn_agent serve --scripts`), with `limits` as
    /// `data/agent.toml`'s `[scripts]` table.
    pub fn with_scripts(mut self, limits: ScriptLimits) -> Self {
        self.scripts = Some(limits);
        self
    }

    /// Turns `test_governor` on (`fn_agent serve --trial-seeds`, #561): a clean test of the
    /// current governor and plan on one of `trial`'s train seeds. Needs [`Self::with_scripts`].
    pub fn with_trial(mut self, trial: Trial) -> Self {
        self.trial = Some(trial);
        self
    }

    /// Stops live play at turn `horizon` (`fn_agent serve --horizon`, #569): `end_turn` and
    /// `run_script` play no turn past it, say so plainly in their result (a `run_script` that
    /// runs into it ends with reason `horizon`, not an error, a runaway or a budget), and the
    /// session gets [`HORIZON_GRACE_CALLS`] more calls once it is there. Everything else keeps
    /// working: `test_governor` plays worlds of its own, and `save_script`, `plan` and `notes`
    /// write what the clean evaluation reads. Nothing is logged past the horizon that a replay
    /// would play, so the log scores as it would have without the stop.
    pub fn with_horizon(mut self, horizon: u32) -> Self {
        self.horizon = Some(horizon);
        if self.host.observe().turn >= horizon {
            self.horizon_calls = self.tail_calls;
        }
        self
    }

    /// Whether the live game is at its horizon right now.
    fn at_horizon(&self) -> bool {
        self.horizon.is_some_and(|h| self.host.observe().turn >= h)
    }

    /// What a result says once the game is at its horizon `horizon` (#569): plain, and the same
    /// wherever it shows (`end_turn`, `run_script`).
    fn horizon_note(&self, horizon: u32) -> String {
        let calls_left = HORIZON_GRACE_CALLS.saturating_sub(self.horizon_calls);
        let test = if self.trial.is_some() {
            "check it with test_governor if you have tests left (each test and the fix it asks \
             for are two calls), "
        } else {
            ""
        };
        format!(
            "This game has reached its horizon, turn {horizon}: no more turns will be played \
             here and nothing after it is scored. The attempt is judged by the clean run of \
             your saved governor and plan from turn 0 on other maps. Finish up: {test}save \
             the final governor with save_script, record what you learned with notes, then \
             stop with a short summary. This session has {calls_left} tool calls left."
        )
    }

    /// This session's own tool list: [`list`], plus `run_script`, `save_script`, `scripts`,
    /// `notes` and `sdk_reference` once [`Self::with_scripts`] has turned them on, and
    /// `test_governor` once [`Self::with_trial`] has.
    pub fn list(&self) -> Vec<Value> {
        let mut tools = list();
        if self.scripts.is_some() {
            tools.push(run_script_tool());
            tools.push(save_script_tool());
            tools.push(scripts_tool());
            tools.push(notes_tool());
            tools.push(plan_tool());
            tools.push(sdk_reference_tool());
            if let Some(t) = &self.trial {
                tools.push(trial::tool(t));
            }
        }
        tools
    }

    /// The run log written so far, for a test to read back (`Writer::get_ref`).
    pub fn log(&self) -> &Writer<W> {
        &self.log
    }

    /// Writes the log's `end` line (#327): the world's own tick right now, and `reason` (stdin
    /// closed, or an error reading it). The last thing `fn_agent serve` writes before it exits,
    /// so `fn_tui --watch` can tell a finished run from one that's merely caught up with a live
    /// agent still thinking.
    pub fn end(&mut self, reason: &str) -> Result<(), String> {
        self.log.write_end(self.host.tick(), reason).map_err(|e| e.to_string())
    }

    /// Runs `name` with `arguments` (as `tools/call`'s own params shape), returning the tool's
    /// JSON result, or the reason it couldn't run at all (a bad argument, an unknown tool, or a
    /// log write that failed). A step `act` couldn't plan is not one of these: it's
    /// `Host::act`'s own `error` field in the result, so the steps before it still show as
    /// having run.
    ///
    /// Writes this call's own [`LogLine::Call`] line (#497, docs/design/agent-studio.md, "A new
    /// log line: `call`") before [`Self::dispatch`] runs it, so it always comes ahead of that
    /// same call's own `Keys`/`Look`/`Inspect`/`Script`/`Wake`/`Note` lines -- a live watcher
    /// sees "started" the moment the call lands, not only once `run_script`'s own lines flush at
    /// the end of the run. Written even for a call that goes on to fail (a bad argument, an
    /// unknown tool): that's acceptable, the design doc's own call.
    pub fn call(&mut self, name: &str, arguments: Value) -> Result<Value, String> {
        let mut summary = call_summary(name, &arguments);
        if name == trial::TOOL
            && let Some(key) = self.test_key(&arguments)
        {
            summary = key.summary(self.has_tested(&key));
        }
        self.log
            .write_line(&LogLine::Call { tool: name.to_owned(), summary })
            .map_err(|e| e.to_string())?;
        if self.at_horizon() {
            self.horizon_calls += 1;
            if self.horizon_calls > HORIZON_GRACE_CALLS {
                return Err(format!(
                    "this game reached its horizon (turn {}) and the {HORIZON_GRACE_CALLS} tool \
                     calls left for finishing up are used. Nothing more can be done in this \
                     session: stop now and reply with a short summary.",
                    self.horizon.unwrap_or_default()
                ));
            }
        }
        let result = self.dispatch(name, arguments)?;
        self.flush_new_lines()?;
        Ok(result)
    }

    fn dispatch(&mut self, name: &str, arguments: Value) -> Result<Value, String> {
        match name {
            "briefing" => Ok(self.briefing()),
            "observe" => Ok(ok(&self.host.observe())),
            "look" => {
                let a: LookArgs = args(name, arguments)?;
                Ok(ok(&self.host.look(a.x, a.y, a.w, a.h)))
            }
            "inspect" => {
                let a: InspectArgs = args(name, arguments)?;
                Ok(ok(&self.host.inspect(a.x, a.y)))
            }
            "screen" => {
                let a: ScreenArgs = args(name, arguments)?;
                self.host.screen(&a.name).map(|v| ok(&v))
            }
            "frame" => {
                let a: FrameArgs = args(name, arguments).unwrap_or_default();
                let (w, h) = (
                    a.w.unwrap_or(fn_tui::cli::DEFAULT_SIZE.0),
                    a.h.unwrap_or(fn_tui::cli::DEFAULT_SIZE.1),
                );
                let (used_w, used_h) = fn_tui::surface::Host::clamp_frame_size(w, h);
                let frame = self.host.frame(w, h);
                let clamped =
                    ((used_w, used_h) != (w, h)).then(|| json!({"w": used_w, "h": used_h}));
                Ok(json!({ "frame": frame, "clamped": clamped }))
            }
            "act" => {
                let a: ActArgs = args(name, arguments)?;
                Ok(ok(&self.host.act(&a.steps, a.note)))
            }
            "end_turn" => {
                let a: EndTurnArgs = args(name, arguments).unwrap_or_default();
                let turns = a.turns.unwrap_or(1).max(1);
                let Some(horizon) = self.horizon else {
                    return Ok(ok(&self.host.end_turn(turns)));
                };
                // At the horizon no turn is played, and that is a plain answer, not an error.
                let left = horizon.saturating_sub(self.host.observe().turn);
                let observation = if left == 0 {
                    self.host.observe()
                } else {
                    self.host.end_turn(turns.min(left))
                };
                let mut result = ok(&observation);
                if observation.turn >= horizon {
                    result["horizon"] = json!(self.horizon_note(horizon));
                }
                Ok(result)
            }
            "run_script" => self.run_script(arguments),
            "save_script" => {
                self.require_scripts(name)?;
                let a: SaveScriptArgs = args(name, arguments)?;
                let version = self.library.save(&a.name, &a.code);
                // Logged right away (#480, this module's own doc comment on `save_script_tool`
                // and `rebuild_session`): `turns: 0` is this line's own "never run" marker --
                // `resolve_turns` always clamps a real `run_script` call's own `turns` to at
                // least 1, so a save-only line can never be mistaken for one.
                self.log
                    .write_line(&LogLine::Script {
                        name: a.name.clone(),
                        version,
                        code: a.code.clone(),
                        turns: 0,
                        wake_on: Vec::new(),
                    })
                    .map_err(|e| e.to_string())?;
                let mut saved = json!({"name": a.name, "version": version});
                if let Some(hint) = script::style::long_line_hint(&a.code) {
                    saved["hint"] = json!(hint);
                }
                Ok(saved)
            }
            "scripts" => {
                self.require_scripts(name)?;
                let a: ScriptsArgs = args(name, arguments).unwrap_or_default();
                match a.name {
                    Some(script) => self.library.read(&script),
                    None => Ok(self.library.list()),
                }
            }
            "sdk_reference" => {
                self.require_scripts(name)?;
                let plumbing = script::bindings::plumbing_reference(&mut self.host);
                let porcelain = script::prelude::reference();
                let action_steps = script::action_steps::reference();
                Ok(json!({
                    "plumbing": plumbing,
                    "porcelain": porcelain,
                    "action_steps": action_steps,
                    "probes": script::bindings::PROBE_NOTE,
                    "plan": crate::plan::reference(),
                }))
            }
            "plan" => {
                let cap = self.require_scripts(name)?.plan_bytes;
                let a: PlanArgs = args(name, arguments)?;
                let changes = a.set.is_some() || a.merge.is_some();
                let next = crate::plan::apply(&self.plan, a.set, a.merge, cap)?;
                if changes {
                    self.log
                        .write_line(&LogLine::Plan { plan: next.clone() })
                        .map_err(|e| e.to_string())?;
                    self.plan = next;
                }
                Ok(json!({"plan": self.plan}))
            }
            "test_governor" => self.test_governor(arguments),
            "notes" => {
                self.require_scripts(name)?;
                let a: NotesArgs = args(name, arguments).unwrap_or_default();
                if let Some(line) = a.append.filter(|l| !l.is_empty()) {
                    self.log
                        .write_line(&LogLine::Note { text: line.clone() })
                        .map_err(|e| e.to_string())?;
                    self.notes.push(line);
                }
                Ok(json!({"notes": self.notes}))
            }
            other => Err(format!("no such tool {other:?}; call tools/list")),
        }
    }

    /// `limits` once [`Self::with_scripts`] has turned the script tools on for this session, or
    /// an ordinary tool error naming `tool` otherwise -- the guard every one of `run_script`,
    /// `save_script`, `scripts`, `notes` and `plan` shares.
    fn require_scripts(&self, tool: &str) -> Result<&ScriptLimits, String> {
        self.scripts
            .as_ref()
            .ok_or_else(|| format!("{tool}: this session wasn't started with --scripts"))
    }

    /// `run_script`'s own dispatch (#477, #479): resolves `arguments` into either a saved
    /// script's own name and code (`run_script {name}`, from [`Self::library`]) or an ad hoc
    /// one (`run_script {code}`, `version` 0), writes that run's own `Script` log line, runs it
    /// (`script::run`), then writes the `Wake` line and updates [`Self::memory`] and (for a
    /// named run) [`Self::library`]'s own last outcome -- in that order, so a watcher or a
    /// resumed session reads `Script`, then the run's own `Keys`/`Turn` lines, then `Wake`,
    /// exactly as they happened (docs/design/agent-scripting.md, "Determinism, replay and
    /// watching").
    fn run_script(&mut self, arguments: Value) -> Result<Value, String> {
        let limits = self.require_scripts("run_script")?.clone();
        let a: RunScriptArgs = args("run_script", arguments)?;
        let probe = a.name.is_none();
        let (tag, code, version) = match (a.name, a.code) {
            (Some(n), None) => {
                let (code, version) = self
                    .library
                    .get(&n)
                    .map(|(c, v)| (c.to_owned(), v))
                    .ok_or_else(|| format!("run_script: no such saved script {n:?}"))?;
                (n, code, version)
            }
            (None, Some(code)) => {
                let tag = a.note.filter(|n| !n.is_empty()).unwrap_or_else(|| "script".to_owned());
                (tag, code, 0)
            }
            _ => {
                return Err(
                    "run_script needs either name or code, but not both or neither".to_owned()
                );
            }
        };
        let wake_on = a.wake_on.unwrap_or_else(|| limits.default_wake.clone());
        let mut turns = limits.resolve_turns(a.turns);

        // At the live game's horizon (#569) a saved script is not run at all: it would act on a
        // game that no longer counts, and its first `wait` could not play. The answer is a
        // plain "horizon", nothing is logged but the `call` line, and a replay is unchanged.
        let left = self.horizon.map(|h| h.saturating_sub(self.host.observe().turn));
        if let (Some(horizon), Some(0), false) = (self.horizon, left, probe) {
            return Ok(json!({
                "reason": "horizon",
                "why": self.horizon_note(horizon),
                "script": tag,
                "turns_run": 0,
                "observe": self.host.observe(),
            }));
        }
        // A run can't play past the horizon: its turn budget is what is left of it.
        if let Some(left) = left {
            turns = turns.min(left.max(1));
        }

        self.log
            .write_line(&LogLine::Script {
                name: tag.clone(),
                version,
                code: code.clone(),
                turns,
                wake_on: wake_on.clone(),
            })
            .map_err(|e| e.to_string())?;

        let request = script::Request {
            code: &code,
            turns: Some(turns),
            note: Some(&tag),
            version,
            wake_on: &wake_on,
            memory: &self.memory,
            plan: &self.plan,
            probe,
        };
        let mut outcome = script::run(&mut self.host, request, &limits);

        // A run that used up the turns the horizon left is not "out of budget": the game is
        // over, and the governor did nothing wrong (#569). Any other reason stands, with the
        // note beside it.
        let mut horizon_note = None;
        if let Some(horizon) = self.horizon
            && outcome.observe.turn >= horizon
        {
            let note = self.horizon_note(horizon);
            if outcome.reason == "budget" {
                outcome.reason = "horizon";
                outcome.why = Some(note);
            } else {
                horizon_note = Some(note);
            }
        }

        // The script's own `Keys`/`Turn` lines land between `Script` and `Wake`, not after:
        // flushing here (rather than waiting for `Self::call`'s own flush) keeps the log in the
        // order the run actually happened.
        self.flush_new_lines()?;

        self.memory = outcome.memory.clone();
        if version > 0 {
            self.library.record_run(&tag, outcome.reason, outcome.turns_run);
        }

        self.log
            .write_line(&LogLine::Wake {
                reason: outcome.reason.to_owned(),
                why: outcome.why.clone(),
                turn: outcome.observe.turn,
                memory: outcome.memory.clone(),
            })
            .map_err(|e| e.to_string())?;

        let mut result = ok(&outcome);
        if let Some(note) = horizon_note {
            result["horizon"] = json!(note);
        }
        Ok(result)
    }

    /// `test_governor` (#561, [`crate::trial`]): the saved `governor` and the plan as they are
    /// now, played from turn 0 on a world of their own. Reads `self.library`, `self.plan` and the
    /// live game's header, and writes nothing back to any of them.
    fn test_governor(&mut self, arguments: Value) -> Result<Value, String> {
        let limits = self.require_scripts(trial::TOOL)?.clone();
        let Some(t) = self.trial.clone() else {
            return Err(format!("{}: this session has no evaluation maps to test on", trial::TOOL));
        };
        // A test this attempt has already run, on the same governor, plan, map and turns (#639):
        // the earlier verdict again, and no test spent.
        if let Some(key) = self.test_key(&arguments)
            && self.has_tested(&key)
        {
            return self.repeat_verdict(&key, &limits, &t);
        }
        self.trial_calls += 1;
        let a: TestGovernorArgs = args(trial::TOOL, arguments)?;
        if self.trial_calls > t.max_tests {
            return Err(format!(
                "{}: all {} tests for this attempt are used",
                trial::TOOL,
                t.max_tests
            ));
        }
        let seed = self.test_seed(&a, &t);
        if !t.seeds.contains(&seed) {
            let maps: Vec<String> = t.seeds.iter().map(u64::to_string).collect();
            return Err(format!(
                "{}: seed {seed} isn't an evaluation map (they are {})",
                trial::TOOL,
                maps.join(", ")
            ));
        }
        let turns = a.turns.unwrap_or(t.turns).clamp(1, t.turns);
        let Some((code, _)) = self.library.get(crate::scorecard::GOVERNOR) else {
            return Err(format!(
                "{}: no script named \"{}\" is saved; save_script one first",
                trial::TOOL,
                crate::scorecard::GOVERNOR
            ));
        };
        let key = TestKey {
            code: code.to_owned(),
            plan: self.plan.clone(),
            seed,
            turns,
            detail: a.detail.unwrap_or(false),
        };
        let result = self.run_test(&key, &limits, t.max_tests - self.trial_calls)?;
        self.tested.push((key, Some(result.clone())));
        Ok(result)
    }

    /// The map a test runs on when none is asked for: the live game's, if it is a train seed.
    fn test_seed(&self, a: &TestGovernorArgs, t: &Trial) -> u64 {
        a.seed.unwrap_or_else(|| {
            let live = self.host.log().seed;
            if t.seeds.contains(&live) { live } else { t.seeds[0] }
        })
    }

    /// What a `test_governor` call with `arguments` would test right now (#639), or `None` if it
    /// would be refused (a bad argument, a map that isn't a train seed, no governor saved).
    fn test_key(&self, arguments: &Value) -> Option<TestKey> {
        let t = self.trial.as_ref()?;
        let a: TestGovernorArgs = serde_json::from_value(arguments.clone()).ok()?;
        let seed = self.test_seed(&a, t);
        if !t.seeds.contains(&seed) {
            return None;
        }
        let (code, _) = self.library.get(crate::scorecard::GOVERNOR)?;
        Some(TestKey {
            code: code.to_owned(),
            plan: self.plan.clone(),
            seed,
            turns: a.turns.unwrap_or(t.turns).clamp(1, t.turns),
            detail: a.detail.unwrap_or(false),
        })
    }

    fn has_tested(&self, key: &TestKey) -> bool {
        self.tested.iter().any(|(k, _)| k == key)
    }

    /// A test, played: `left` is how many tests remain after it.
    fn run_test(&self, key: &TestKey, limits: &ScriptLimits, left: u32) -> Result<Value, String> {
        let header = self.host.header();
        let verdict =
            trial::run(&header, key.seed, &key.code, &key.plan, key.turns, key.detail, limits)?;
        Ok(verdict.json(left))
    }

    /// The earlier verdict for a repeated test (#639), marked as one. The play is deterministic,
    /// so a session that did not run the earlier test itself (a resumed one) plays it again for
    /// the same result; either way no test is spent.
    fn repeat_verdict(
        &mut self,
        key: &TestKey,
        limits: &ScriptLimits,
        t: &Trial,
    ) -> Result<Value, String> {
        let left = t.max_tests.saturating_sub(self.trial_calls);
        let cached = self.tested.iter().find(|(k, _)| k == key).and_then(|(_, v)| v.clone());
        let mut result = match cached {
            Some(v) => v,
            None => {
                let v = self.run_test(key, limits, left)?;
                if let Some(slot) = self.tested.iter_mut().find(|(k, _)| k == key) {
                    slot.1 = Some(v.clone());
                }
                v
            }
        };
        result["tests_left"] = json!(left);
        result["repeat"] = json!(true);
        result["note"] = json!(trial::REPEAT_NOTE);
        Ok(result)
    }

    /// Everything `briefing` returns except the goal text, the limit and calls left, which
    /// belong to a race preset (`data/races.toml`, #318, deliberately not built here: the
    /// orchestrator's own note on #313 and the batch this shipped in say build nothing
    /// race-specific yet). A sandboxed racer still has no better way to learn its own seed,
    /// nation or turn length than this tool.
    fn briefing(&self) -> Value {
        let log = self.host.log();
        let help: Vec<Value> = fn_tui::input::help_rows()
            .into_iter()
            .map(|r| json!({"group": r.group.title(), "keys": r.keys, "what": r.what}))
            .collect();
        let mut briefing = json!({
            "seed": log.seed,
            "nation": log.nation.as_str(),
            "turn_seconds": self.host.turn_seconds(),
            "help": help,
        });
        if self.scripts.is_some() {
            briefing["probes"] = json!(script::bindings::PROBE_NOTE);
            // The rule the run is scored on, from data/score.toml (#531): weights, never a
            // number about this run. Pure data; nothing of any world is read.
            briefing["scoring"] = json!(crate::scorecard::bundled_score_rule());
        }
        if let Some(horizon) = self.horizon {
            briefing["horizon"] = json!(format!(
                "This game ends at turn {horizon}: no turn is played past it, and tool results \
                 say so when it is reached."
            ));
        }
        briefing
    }

    /// Writes whatever of `host.log().lines()` isn't on disk yet (`Self::written`'s own count),
    /// flushing each as it goes (`Writer::write_line`).
    fn flush_new_lines(&mut self) -> Result<(), String> {
        let lines = self.host.log().lines();
        for line in &lines[self.written..] {
            self.log.write_line(line).map_err(|e| e.to_string())?;
        }
        self.written = lines.len();
        Ok(())
    }
}

/// Rebuilds the script library, `memory` and lab notes a resumed session should start from, by
/// replaying `lines`' own `Script`, `Turn`, `Wake` and `Note` lines in order (#479, #480,
/// `Tools::resume`, docs/design/agent-scripting.md, "Memory across sessions"):
/// - Any `Script` line with `version >= 1` restores its own `name` and `code` into the library
///   (`Library::restore`) -- whether it came from `save_script` (`turns == 0`, this dispatch's
///   own "never run" marker, `Self::dispatch`'s own `"save_script"` arm) or from `run_script
///   {name}` (`turns >= 1`: `ScriptLimits::resolve_turns` always clamps to at least 1, so the
///   two can never be confused). Only the latter also opens a pending run to close with the
///   next `Wake` line -- a save-only line never gets one, since no `Wake` line ever follows it.
///   `version == 0` is an ad hoc `run_script {code}` call (never `save_script`d, so nothing to
///   restore into the library either) and opens no pending run.
/// - Every `Turn` line while a run is pending counts toward that run's own turns run -- exactly
///   what `fn_agent::script::Outcome::turns_run` counted live, since every turn a script runs
///   is logged the same way (`fn_tui::surface::LogLine::Turn`).
/// - The `Wake` line that follows closes whatever run is pending (`Library::record_run` with
///   its own `reason` and the turns counted since the `Script` line), and its own `memory` is
///   kept as the session's current one regardless -- `memory` is global, not per-script, so
///   only the very last `Wake` line's value matters.
/// - Every `Note` line's own `text`, oldest first.
/// - The latest `Plan` line's own `plan` (#524), `{}` with none: like `memory` it is global, so
///   only the last one matters.
fn rebuild_session(lines: &[LogLine]) -> (Library, Value, Vec<String>, Value) {
    let mut library = Library::new();
    let mut memory = json!({});
    let mut notes = Vec::new();
    let mut plan = json!({});
    let mut pending: Option<String> = None;
    let mut turns_run: u32 = 0;
    for line in lines {
        match line {
            LogLine::Script { name, version, code, turns, .. } => {
                if *version >= 1 {
                    library.restore(name, *version, code);
                }
                pending = if *version >= 1 && *turns >= 1 { Some(name.clone()) } else { None };
                turns_run = 0;
            }
            LogLine::Turn { .. } => turns_run += 1,
            LogLine::Wake { reason, memory: m, .. } => {
                if let Some(name) = pending.take() {
                    library.record_run(&name, reason, turns_run);
                }
                memory = m.clone();
                turns_run = 0;
            }
            LogLine::Note { text } => notes.push(text.clone()),
            LogLine::Plan { plan: p } => plan = p.clone(),
            LogLine::Header(_)
            | LogLine::Keys { .. }
            | LogLine::Look { .. }
            | LogLine::Inspect { .. }
            | LogLine::End { .. }
            | LogLine::Call { .. }
            | LogLine::Score { .. }
            | LogLine::Say { .. }
            | LogLine::Think { .. } => {}
        }
    }
    (library, memory, notes, plan)
}

#[cfg(test)]
mod call_summary_tests {
    use serde_json::json;

    use super::{CALL_SUMMARY_MAX, call_summary};

    #[test]
    fn briefing_has_no_summary() {
        assert_eq!(call_summary("briefing", &json!({})), "");
    }

    #[test]
    fn observe_has_no_summary() {
        assert_eq!(call_summary("observe", &json!({})), "");
    }

    #[test]
    fn look_names_the_region() {
        assert_eq!(call_summary("look", &json!({"x": 80, "y": 60, "w": 6, "h": 4})), "(80,60) 6x4");
    }

    #[test]
    fn inspect_has_no_summary() {
        assert_eq!(call_summary("inspect", &json!({"x": 1, "y": 2})), "");
    }

    #[test]
    fn screen_names_the_screen() {
        assert_eq!(call_summary("screen", &json!({"name": "build"})), "build");
    }

    #[test]
    fn frame_names_the_size_it_was_given() {
        assert_eq!(call_summary("frame", &json!({"w": 100, "h": 30})), "100x30");
    }

    #[test]
    fn frame_with_no_size_falls_back_to_the_default() {
        let (w, h) = fn_tui::cli::DEFAULT_SIZE;
        assert_eq!(call_summary("frame", &json!({})), format!("{w}x{h}"));
    }

    #[test]
    fn act_counts_steps_and_quotes_the_note() {
        let args = json!({
            "steps": [
                {"step": "cursor", "x": 1, "y": 1},
                {"step": "cursor", "x": 2, "y": 2},
            ],
            "note": "wood for two beds",
        });
        assert_eq!(call_summary("act", &args), "2 steps \"wood for two beds\"");
    }

    #[test]
    fn act_with_no_note_just_counts_steps() {
        let args = json!({"steps": [{"step": "cursor", "x": 1, "y": 1}]});
        assert_eq!(call_summary("act", &args), "1 steps");
    }

    #[test]
    fn end_turn_names_the_turn_count() {
        assert_eq!(call_summary("end_turn", &json!({"turns": 5})), "5");
    }

    #[test]
    fn end_turn_with_no_turns_given_defaults_to_one() {
        assert_eq!(call_summary("end_turn", &json!({})), "1");
    }

    #[test]
    fn run_script_by_name_names_it_and_the_turns() {
        let args = json!({"name": "keep-fed", "turns": 45});
        assert_eq!(call_summary("run_script", &args), "keep-fed 45t");
    }

    #[test]
    fn run_script_ad_hoc_never_shows_the_code() {
        let args = json!({"code": "wait(1);", "turns": 3});
        let summary = call_summary("run_script", &args);
        assert_eq!(summary, "ad hoc 3t");
        assert!(!summary.contains("wait"));
    }

    #[test]
    fn run_script_with_no_turns_given_names_only_the_script() {
        assert_eq!(call_summary("run_script", &json!({"name": "keep-fed"})), "keep-fed");
    }

    #[test]
    fn save_script_has_no_summary() {
        let args = json!({"name": "keep-fed", "code": "wait(1);"});
        assert_eq!(call_summary("save_script", &args), "");
    }

    #[test]
    fn scripts_has_no_summary() {
        assert_eq!(call_summary("scripts", &json!({})), "");
    }

    #[test]
    fn sdk_reference_has_no_summary() {
        assert_eq!(call_summary("sdk_reference", &json!({})), "");
    }

    #[test]
    fn notes_append_shows_only_the_word_append_never_the_text() {
        let args = json!({"append": "thirst wakes me too late"});
        assert_eq!(call_summary("notes", &args), "append");
    }

    #[test]
    fn notes_with_no_append_has_no_summary() {
        assert_eq!(call_summary("notes", &json!({})), "");
    }

    #[test]
    fn plan_names_the_half_used_and_never_the_plan() {
        assert_eq!(call_summary("plan", &json!({"set": {"goal": "secret"}})), "set");
        assert_eq!(call_summary("plan", &json!({"merge": {"goal": "secret"}})), "merge");
        assert_eq!(call_summary("plan", &json!({})), "");
    }

    #[test]
    fn an_unknown_tool_has_no_summary() {
        assert_eq!(call_summary("bogus", &json!({"anything": "goes"})), "");
    }

    #[test]
    fn a_long_summary_is_capped_at_sixty_characters() {
        let args = json!({"steps": [], "note": "a".repeat(100)});
        let summary = call_summary("act", &args);
        assert_eq!(summary.chars().count(), CALL_SUMMARY_MAX);
    }
}

#[cfg(test)]
mod attempt_limit_tests {
    use super::HORIZON_GRACE_CALLS;
    use crate::script::limits::AttemptLimits;

    /// #570: the calls a session has once the game is at its horizon must fit every test as a
    /// pair (the test and the edit it asks for), with room for the plan, the notes, a `scripts`
    /// read and the last save. Raising `max_tests` in `data/agent.toml` without raising the grace
    /// would leave an attempt that saved its tests for the end out of calls with tests unused.
    #[test]
    fn the_grace_fits_every_test_as_a_pair() {
        let tests = AttemptLimits::bundled().max_tests;
        assert!(
            HORIZON_GRACE_CALLS >= 2 * tests + 20,
            "{HORIZON_GRACE_CALLS} calls after the horizon can't hold {tests} tests and their fixes"
        );
    }
}

#[cfg(test)]
mod say_tests {
    use fn_tui::surface::LogLine;
    use serde_json::json;

    use super::rebuild_session;

    /// #576: a `--resume` session rebuilds the same library, memory, notes and plan whether or
    /// not the log holds the playtest's remarks, and each note is still there once.
    #[test]
    fn a_resumed_session_ignores_remarks() {
        let base = vec![
            LogLine::Note { text: "first".into() },
            LogLine::Turn { index: 1, tick: 200 },
            LogLine::Plan { plan: json!({"goal": "water"}) },
            LogLine::Note { text: "second".into() },
        ];
        let mut with = base.clone();
        with.insert(1, LogLine::Say { text: "I expected more water".into() });
        with.push(LogLine::Say { text: "game problem: x".into() });

        let (lib_a, mem_a, notes_a, plan_a) = rebuild_session(&base);
        let (lib_b, mem_b, notes_b, plan_b) = rebuild_session(&with);
        assert_eq!((mem_a, notes_a.clone(), plan_a), (mem_b, notes_b, plan_b));
        assert_eq!(notes_a, ["first", "second"]);
        let _ = (lib_a, lib_b);
    }
}

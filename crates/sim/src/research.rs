//! The tech tree: definitions from `data/research.toml`, resolved and validated at load.
//!
//! See `docs/design/research.md`. Techs are referenced by `TechId`, their index in the file.
//! The file must list prereqs before the techs that need them, so `TechId` order is a valid
//! topological order and cycles are impossible by construction. Later code relies on that: it can
//! walk techs in id order and know every prereq has already been visited.
//!
//! Static definitions come first. `Research` at the bottom is the live state that `World` holds:
//! known techs, the knowledge pool and the queue. `effective_modifiers` and
//! `modifier_breakdown` apply completed techs' multipliers to a nation's modifiers.

use serde::Deserialize;

use crate::defs::{Defs, DefsError};
use crate::jobs::{ItemId, Stack};
use crate::nation::{ModifierMultipliers, Modifiers, Nation};
use crate::world::TICKS_PER_SECOND;

// `Deserialize` is `save::ids`' remapping impl (#602).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub struct TechId(pub u16);

/// Largest multiplier a single tech may apply. Keeps a typo like `12` instead of `1.2` from
/// loading.
pub const MAX_MULTIPLIER: f32 = 4.0;

/// The nation's base modifiers times the known techs' multipliers that reach it, applied in
/// ascending `TechId` order. `f32` multiplication isn't associative, so the order is fixed here
/// rather than left to completion order: any research order that reaches the same known set gives
/// bitwise-identical results.
///
/// `nation` is the unit's own nation (the settlement's, for the settlement's cached value) and
/// `home` the settlement's. A tech's multipliers apply if `applies_to` says so: shared techs,
/// the home nation's techs (newcomers ride on the home tree, #239) and the unit's own nation's. A
/// borrowed tech (`TechDef::teachable`, learned from another nation) therefore helps only its
/// teachers' nation (docs/design/horizons-phase-6.md, "Borrowed techs"). With nothing borrowed
/// every known tech is shared or the home nation's, so the result is what applying them all gave.
pub fn effective_modifiers(
    nation: Nation,
    home: Nation,
    known: impl IntoIterator<Item = TechId>,
    defs: &Defs,
) -> Modifiers {
    let mut mods = defs.nation(nation).modifiers;
    for t in sorted(known) {
        let tech = defs.tech(t);
        if tech.modifiers_apply(nation, home) {
            mods.apply(&tech.unlocks.modifiers);
        }
    }
    mods
}

/// How `effective_modifiers` arrives at the modifier called `name`: the nation's base value, then
/// each known tech that multiplies it for this unit, in the same order as `effective_modifiers`.
/// Each entry is `(source name, factor)`; the product of the factors (left to right) is the
/// effective value. Empty if `name` isn't a modifier.
pub fn modifier_breakdown<'d>(
    name: &str,
    nation: Nation,
    home: Nation,
    known: impl IntoIterator<Item = TechId>,
    defs: &'d Defs,
) -> Vec<(&'d str, f32)> {
    let nation_id = nation;
    let nation = defs.nation(nation);
    let Some(base) = nation.modifiers.get(name) else { return Vec::new() };
    let mut out = vec![(nation.name.as_str(), base)];
    for t in sorted(known) {
        let tech = defs.tech(t);
        if !tech.modifiers_apply(nation_id, home) {
            continue;
        }
        if let Some((_, f)) = tech.unlocks.modifiers.iter().find(|(n, _)| *n == name) {
            out.push((tech.name.as_str(), f));
        }
    }
    out
}

/// `ids` in ascending order, without duplicates.
fn sorted(ids: impl IntoIterator<Item = TechId>) -> Vec<TechId> {
    let mut v: Vec<TechId> = ids.into_iter().collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Knowledge production rates. Converted to integer millis per tick by the research system.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResearchSettings {
    /// Settlement-wide trickle that bootstraps the first techs.
    pub passive_knowledge_per_minute: f64,
    /// Per scholar at a study hall, before the `study` modifier.
    pub study_knowledge_per_minute: f64,
    /// Knowledge points the pool may hold with no research target queued: just enough to
    /// bootstrap a first pick without letting the passive trickle (or a seat left idle, #284)
    /// quietly bank toward several techs at once. Below the cheapest tech's cost.
    pub idle_knowledge_cap: f64,
    /// Only a tech costing at least this many points may have `cost_items` (docs/design/
    /// horizons-phase-4.md, "Item bills"), so the first tiers of the tree stay labour-only.
    #[serde(default = "default_cost_items_from")]
    pub cost_items_from: u32,
    /// The id of the building that takes a research bill's deliveries (`study_hall`). Required
    /// once any tech has `cost_items`; it must have seats. Resolved to `bill_hall_id` at load.
    #[serde(default)]
    pub bill_hall: Option<String>,
    /// `bill_hall` as a building id, filled in once the buildings load.
    #[serde(skip)]
    pub bill_hall_id: Option<crate::building::BuildingId>,
    /// A borrowed tech costs this many times its own `cost` (`TechDef::teachable`, docs/design/
    /// horizons-phase-6.md, "Borrowed techs"), before the difficulty preset's `research_cost`.
    /// 1.0 to `MAX_BORROW_COST`. *Provisional* until the playtest (#752).
    #[serde(default = "default_borrow_cost")]
    pub borrow_cost: f32,
    /// Residents of a borrowed tech's nation that must live in the settlement to learn it: the
    /// implicit `requires.residents` of a borrowed tech. 1 to `MAX_RESIDENTS_REQUIRED`.
    /// *Provisional* until the playtest (#752).
    #[serde(default = "default_borrow_residents")]
    pub borrow_residents: u32,
    /// `passive_knowledge_per_minute` as integer millis per tick, filled in at load.
    #[serde(skip)]
    pub passive_millis_per_tick: u64,
    /// `study_knowledge_per_minute` as integer millis per tick, filled in at load.
    #[serde(skip)]
    pub study_millis_per_tick: u64,
    /// `idle_knowledge_cap` in milli-points, filled in at load.
    #[serde(skip)]
    pub idle_knowledge_cap_millis: u64,
    /// What a teaching scroll reads for when nothing is left to offer (`[teachings]
    /// empty_scroll_knowledge`, docs/design/horizons-phase-5.md, owner #735), in points. Filled
    /// in at load from the file's top-level `[teachings]` table; 0 without one.
    #[serde(skip)]
    pub empty_scroll_knowledge: u32,
}

/// `[teachings]` in research.toml (docs/design/horizons-phase-5.md, "The draw").
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTeachings {
    empty_scroll_knowledge: u32,
}

/// `[tech.teaching]`: a hidden tech, offered only by a teaching scroll's draft
/// (docs/design/horizons-phase-5.md, "Hidden, kept, lost"). Never core, never a starting tech,
/// never a prereq.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeachingDef {
    /// The draft skips this teaching while the rule fails (`World::site_holds`).
    #[serde(default)]
    pub site: Option<SiteRule>,
}

/// A teaching's `site` rule: at least `min_tiles` tiles within `within` (Chebyshev) of the
/// settlement's anchor whose terrain is in `terrains` and biome in `biomes`. An omitted list
/// matches anything; at least one is given. Names are checked once biomes load
/// (`Defs::validate`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteRule {
    #[serde(default)]
    pub terrains: Option<Vec<crate::defs::Terrain>>,
    #[serde(default)]
    pub biomes: Option<Vec<String>>,
    pub within: u32,
    pub min_tiles: u32,
}

fn default_cost_items_from() -> u32 {
    1000
}

fn default_borrow_cost() -> f32 {
    2.0
}

fn default_borrow_residents() -> u32 {
    3
}

/// Largest `[settings] borrow_cost`.
pub const MAX_BORROW_COST: f32 = 10.0;

/// Largest count one `[[tech.cost_items]]` line may ask for.
pub const MAX_COST_ITEM_COUNT: u32 = 99;

/// One `[[tech.cost_items]]` line as written: an item id and a count.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawCostItem {
    item: String,
    count: u32,
}

/// Knowledge is stored in milli-points so rates stay integers.
pub const MILLIS_PER_POINT: u64 = 1000;

/// Converts a points-per-minute rate to whole millis per tick (rounded to nearest).
fn millis_per_tick(per_minute: f64) -> u64 {
    (per_minute * MILLIS_PER_POINT as f64 / (60.0 * f64::from(TICKS_PER_SECOND))).round() as u64
}

/// What learning a tech makes available: modifier multipliers, plus ids checked against the def
/// kind they name once it loads (`building::BuildingsFile::resolve`, `jobs::JobsFile::resolve`,
/// `bending::BendingFile::resolve`), which also records the unlocking tech on that def's
/// `unlocked_by` field. An item no tech names this way is available from the start (issue #22).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unlocks {
    #[serde(default)]
    pub modifiers: ModifierMultipliers,
    /// Ids of buildings in `data/buildings.toml` this tech unlocks.
    #[serde(default)]
    pub buildings: Vec<String>,
    /// Ids of resources in `data/resources.toml` whose harvest designation (`data/jobs.toml`)
    /// this tech unlocks.
    #[serde(default)]
    pub jobs: Vec<String>,
    /// Ids of abilities in `data/bending.toml` this tech unlocks.
    #[serde(default)]
    pub abilities: Vec<String>,
    /// Properties of existing buildings this tech raises (`[[tech.unlocks.upgrades]]`,
    /// docs/design/horizons-phase-1.md): checked and recorded on `BuildingDef::seat_upgrades`
    /// once the buildings load.
    #[serde(default)]
    pub upgrades: Vec<Upgrade>,
    /// Named features the sim knows (`Feature`), docs/design/horizons-phase-1.md: each is
    /// unlocked by at most one tech, and systems ask `World::has_feature`, never a tech id.
    #[serde(default)]
    pub features: Vec<Feature>,
    /// Biome id to step-speed multiplier, each in (0, 4] (`biome_speed`, #740, `sandbending`'s
    /// sand sailers: `desert = 2.0`). Applied through `MoveRules`, so routes plan with it. Two
    /// techs naming one biome multiply.
    #[serde(default)]
    pub biome_speed: std::collections::BTreeMap<String, f32>,
    /// Terrain name to the movement cost entering it has once this tech is known, each in
    /// 1..=`MAX_TERRAIN_COST` (`terrain_cost`, #201, `water_travel`'s canoes: `lake = 3`).
    /// Applied through `MoveRules`, so it can open terrain that is impassable on foot, and
    /// regions and routes follow. Two techs naming one terrain: the cheaper cost wins.
    #[serde(default)]
    pub terrain_cost: std::collections::BTreeMap<String, u32>,
}

/// Largest `terrain_cost` a tech may set (the smallest is 1, normal walking speed).
pub const MAX_TERRAIN_COST: u32 = 10;

/// Largest `requires.scrolls_read` a tech may ask for (the smallest is 1).
pub const MAX_SCROLLS_REQUIRED: u32 = 20;
/// Largest `requires.population` (the smallest is 1).
pub const MAX_POPULATION_REQUIRED: u32 = 200;
/// Largest `requires.masters` (the smallest is 1).
pub const MAX_MASTERS_REQUIRED: u32 = 20;
/// Largest count in `requires.residents` (the smallest is 1).
pub const MAX_RESIDENTS_REQUIRED: u32 = 50;

/// What a tech needs beyond its prereqs before it can be queued and completed (`requires = { ... }`
/// on a `[[tech]]`, docs/design/horizons-phase-3.md, "Research conditions", and
/// docs/design/horizons-phase-6.md, "Conditions: the rest of `requires`"). Every key is optional
/// and all that are set must hold. The table is `deny_unknown_fields`, so a key that doesn't
/// exist yet fails to load instead of being ignored.
///
/// Each condition is checked against [`Facts`] when a target is set (`Research::set_target`) and
/// again when the front tech is about to complete (`Research::tick_with`). A tally and a chapter
/// never fall, but `population`, `masters` and `residents` can: a tech whose knowledge and bill
/// are in then waits at the front of the queue (`Research::waiting_on`). Once a tech is learned,
/// it stays learned.
///
/// To add a key: a field here, a check in `ResearchFile::resolve` (and in `check_chapters` if it
/// names other data), a field on `Facts` that `World::facts` fills, an arm in `Requires::unmet`
/// and a `Condition` variant with its `Display`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    /// Scrolls read at a study hall so far (`Tallies::scrolls_read`), 1 to
    /// `MAX_SCROLLS_REQUIRED`.
    #[serde(default)]
    pub scrolls_read: Option<u32>,
    /// The id of a `[[chapter]]` in `data/endeavor.toml` that must be met (`World::chapter_met`).
    /// Checked against the endeavor once it loads (`Defs::with_endeavor`).
    #[serde(default)]
    pub chapter: Option<String>,
    /// Residents on the roster: not the Avatar, not beasts, airship crew away on a voyage
    /// included (`Facts::population`). 1 to `MAX_POPULATION_REQUIRED`. Can fall.
    #[serde(default)]
    pub population: Option<u32>,
    /// Residents at `Rank::Master` by their own nation's thresholds (`Facts::masters`), 1 to
    /// `MAX_MASTERS_REQUIRED`. Can fall when a master dies; ranks never do.
    #[serde(default)]
    pub masters: Option<u32>,
    /// Narrows `masters` to residents of these nations: 1 to 4 distinct ones, and `masters` must
    /// be set.
    #[serde(default)]
    pub masters_of: Option<Vec<Nation>>,
    /// Residents of each named nation (`Facts::residents`), the home nation included: each count
    /// 1 to `MAX_RESIDENTS_REQUIRED`. Can fall.
    #[serde(default)]
    pub residents: std::collections::BTreeMap<Nation, u32>,
    /// Notables of each named nation living here (`Facts::notables`, docs/design/factory-endgame.md,
    /// "The goal: the Republic Council", #1030): each count 1 to `MAX_RESIDENTS_REQUIRED`. Can
    /// fall, when a Notable slips a tier.
    #[serde(default)]
    pub notables: std::collections::BTreeMap<Nation, u32>,
    /// The Harmony Gate stands (`Facts::united`): the Republic era's goods techs
    /// (docs/design/factory-endgame.md, #1027) open only in a United City. The gate never falls.
    #[serde(default)]
    pub united: bool,
    /// The city's balance with the spirits at least this, 1 to 100 (`Facts::balance`,
    /// docs/design/spirits.md, "Layer 4: the Spirit Portal", #1030). Can fall.
    #[serde(default)]
    pub balance: Option<u32>,
    /// The Council Hall stands (`Facts::council`, F5). A landmark, so it never falls.
    #[serde(default)]
    pub council: bool,
}

/// What the world knows that `Requires` asks about: filled by `World::facts`, so `research`
/// never reaches into the world. `Facts::default()` is a settlement that has done nothing yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts<'a> {
    /// Scrolls read so far, a count that never falls.
    pub scrolls_read: u32,
    /// Ids of the chapters met so far; a chapter stays met.
    pub chapters_met: Vec<&'a str>,
    /// Teachings kept from a draft (docs/design/horizons-phase-5.md, #737): the only teachings
    /// `set_target` takes. A teaching in neither list is hidden.
    pub kept: Vec<TechId>,
    /// Teachings lost to a draft: refused for the rest of the game.
    pub lost: Vec<TechId>,
    /// Residents: units that are neither guests (the Avatar) nor beasts. Airship crew away on a
    /// voyage still count. Filled once a tick (`World::refresh_roster`).
    pub population: u16,
    /// Residents at `Rank::Master`, by `Nation::index` of their own nation (`World::nation_of`).
    pub masters: [u16; 4],
    /// Residents by `Nation::index` of their own nation, the home nation included.
    pub residents: [u16; 4],
    /// Residents at the Notable tier, by `Nation::index` of their own nation.
    pub notables: [u16; 4],
    /// Whether the Harmony Gate stands (`World::united`): from then on a fusion tech is on the
    /// tree (docs/design/horizons-phase-6.md, "Fusions"). The gate never falls.
    pub united: bool,
    /// The city's balance with the spirits, rounded as the readout shows it: `None` until the first minute after
    /// the gate measures it (`World::balance`).
    pub balance: Option<u32>,
    /// Whether the Council Hall stands (`World::council_seated`).
    pub council: bool,
}

/// One unmet `Requires` key, as the player reads it: `Display` is `3 scrolls read`, the
/// chapter's name (`Known on the road`), `24 people`, `a Fire or Air master` or
/// `3 Earth residents (2 live here)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// At least this many scrolls read.
    ScrollsRead(u32),
    /// A chapter's display name.
    Chapter(String),
    /// At least this many residents.
    Population(u32),
    /// At least `count` masters among residents of `of` (any nation when empty).
    Masters { count: u32, of: Vec<Nation> },
    /// At least `need` residents of `nation`, `have` of them living here now.
    Residents { nation: Nation, need: u32, have: u32 },
    /// At least `need` Notables of `nation`, `have` of them living here now.
    Notables { nation: Nation, need: u32, have: u32 },
    /// The Harmony Gate stands.
    United,
    /// The city's balance with the spirits at least this.
    Balance(u32),
    /// The Council Hall stands.
    Council,
}

impl std::fmt::Display for Condition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ScrollsRead(1) => f.write_str("1 scroll read"),
            Self::ScrollsRead(n) => write!(f, "{n} scrolls read"),
            Self::Chapter(name) => f.write_str(name),
            Self::Population(1) => f.write_str("1 person"),
            Self::Population(n) => write!(f, "{n} people"),
            Self::Masters { count, of } => {
                let names: Vec<&str> = of.iter().map(|n| n.title()).collect();
                let who = match names.split_last() {
                    None => String::new(),
                    Some((last, [])) => format!("{last} "),
                    Some((last, rest)) => format!("{} or {last} ", rest.join(", ")),
                };
                match count {
                    1 => write!(f, "a {who}master"),
                    n => write!(f, "{n} {who}masters"),
                }
            }
            Self::Residents { nation, need, have } => {
                let noun = if *need == 1 { "resident" } else { "residents" };
                let verb = if *have == 1 { "lives" } else { "live" };
                write!(f, "{need} {} {noun} ({have} {verb} here)", nation.title())
            }
            Self::Notables { nation, need, have } => {
                let noun = if *need == 1 { "Notable" } else { "Notables" };
                let verb = if *have == 1 { "lives" } else { "live" };
                write!(f, "{need} {} {noun} ({have} {verb} here)", nation.title())
            }
            Self::United => f.write_str("the Harmony Gate standing"),
            Self::Balance(n) => write!(f, "balance with the spirits at {n}"),
            Self::Council => f.write_str("the Council Hall standing"),
        }
    }
}

impl Requires {
    /// Whether no key is set.
    pub fn is_empty(&self) -> bool {
        self.scrolls_read.is_none()
            && self.chapter.is_none()
            && self.population.is_none()
            && self.masters.is_none()
            && self.masters_of.is_none()
            && self.residents.is_empty()
            && self.notables.is_empty()
            && !self.united
            && self.balance.is_none()
            && !self.council
    }

    /// The keys `facts` doesn't meet yet, in a fixed order (scrolls, chapter, population,
    /// masters, residents in nation order, then the gate). Empty once they are all met, and always
    /// for a tech with no `requires`. A chapter reads as its name from `defs.endeavor`, or its id
    /// if the endeavor isn't loaded.
    pub fn unmet(&self, facts: &Facts<'_>, defs: &Defs) -> Vec<Condition> {
        let mut out = Vec::new();
        if let Some(n) = self.scrolls_read.filter(|&n| facts.scrolls_read < n) {
            out.push(Condition::ScrollsRead(n));
        }
        if let Some(id) = self.chapter.as_deref().filter(|id| !facts.chapters_met.contains(id)) {
            let name = defs.endeavor.chapters.iter().find(|c| c.id == id).map_or(id, |c| &c.name);
            out.push(Condition::Chapter(name.to_owned()));
        }
        if let Some(n) = self.population.filter(|&n| u32::from(facts.population) < n) {
            out.push(Condition::Population(n));
        }
        if let Some(count) = self.masters {
            let of = self.masters_of.as_deref().unwrap_or(&[]);
            let have: u32 = if of.is_empty() {
                facts.masters.iter().map(|&m| u32::from(m)).sum()
            } else {
                of.iter().map(|n| u32::from(facts.masters[n.index()])).sum()
            };
            if have < count {
                out.push(Condition::Masters { count, of: of.to_vec() });
            }
        }
        for (&nation, &need) in &self.residents {
            let have = u32::from(facts.residents[nation.index()]);
            if have < need {
                out.push(Condition::Residents { nation, need, have });
            }
        }
        for (&nation, &need) in &self.notables {
            let have = u32::from(facts.notables[nation.index()]);
            if have < need {
                out.push(Condition::Notables { nation, need, have });
            }
        }
        if self.united && !facts.united {
            out.push(Condition::United);
        }
        if self.council && !facts.council {
            out.push(Condition::Council);
        }
        if let Some(n) = self.balance.filter(|&n| facts.balance.is_none_or(|b| b < n)) {
            out.push(Condition::Balance(n));
        }
        out
    }
}

/// A closed list of things a tech can switch on that are neither a building, a job, an ability
/// nor a modifier (`unlocks.features`). An unknown name fails to load. A feature no tech names
/// is available from the start, like every other unlock kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// `World::almanac`: when the next frost (and later caravan) comes.
    Almanac,
    /// `Command::StandingSow`: a farm plot that re-sows itself whenever it's empty.
    StandingSow,
    /// Taking a building down returns `[deconstruct] packed_refund` in `packed_work`, and haul
    /// beasts take build-site deliveries (`nomad_way`, #728).
    PackUp,
    /// A Fish order on any `[shore_fishing]` water tile with a walkable neighbour
    /// (`southern_ways`, #727).
    ShoreFishing,
    /// A closed ring of `[enclosure] walls` shelters what's inside from winter
    /// (`agrarian_ring`, #721, `World::is_sheltered`).
    ShelteredRings,
    /// Each nation's celestial day: a chi refill and faster regen, with warnings and Almanac
    /// lines (`star_charts`, #760, `World::celestial_day`).
    CelestialDays,
}

/// One `[[tech.unlocks.upgrades]]` entry: a building and exactly one property to raise: `seats`
/// (more study seats) or `recipe` (unlocks one of its `[[building.alt_recipe]]`, docs/design/
/// horizons-phase-3.md). The loader checks that exactly one is set. Any other key fails to load.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upgrade {
    /// An id from `data/buildings.toml`. Empty for an item upgrade (`item`); exactly one of the
    /// two is given.
    #[serde(default)]
    pub building: String,
    /// An id from `data/jobs.toml`'s items, for an upgrade to an item (docs/design/
    /// horizons-phase-4.md, "New upgrade properties"). Its one property is `stands_for`.
    #[serde(default)]
    pub item: Option<String>,
    /// On an item upgrade: the item it pays for one for one once the tech is known, as brick
    /// pays for stone (`northern_city`: ice for stone). Resolved into `Defs::item_upgrades`.
    #[serde(default)]
    pub stands_for: Option<String>,
    /// Added to the building's own `seats`: 1 to 8.
    #[serde(default)]
    pub seats: Option<u32>,
    /// The id of an alt recipe on the building that this tech unlocks.
    #[serde(default)]
    pub recipe: Option<String>,
    /// `true`: sites of the building placed once the tech is known have no bill, only work
    /// (`southern_ways`'s Waystation, #727). Only `true` is accepted.
    #[serde(default)]
    pub free: Option<bool>,
    /// No tile within this many tiles (Chebyshev from the footprint, unscaled) of a finished one
    /// is cold once the tech is known: 1 to 12 (`southern_ways`'s Waystation, #727).
    #[serde(default)]
    pub shelter: Option<u32>,
    /// Replaces a power source's `boost` once the tech is known: 1.0 to 4.0 (`metal_city`'s Hot
    /// Spring Mill, #722).
    #[serde(default)]
    pub boost: Option<f32>,
    /// Gives a heat source a `[building.aura]` over its own heat reach once the tech is known
    /// (`sun_warriors`' campfire, #724).
    #[serde(default)]
    pub aura: Option<UpgradeAura>,
    /// `true`: the building's bunker never burns and no Refuel haul is posted once the tech is
    /// known (`sun_warriors`' Hothouse, #724). Only `true` is accepted.
    #[serde(default)]
    pub fuel_free: Option<bool>,
    /// Recipe buildings within `radius` of this power source run with no crafter at `rate`
    /// once the tech is known (`great_works`' Lightning Station, #725).
    #[serde(default)]
    pub automate: Option<UpgradeAutomate>,
    /// Fox spirits added to each finished study hall, 1 to 4: each fills one of its seats and
    /// studies like a scholar (`spirit_library`, #739).
    #[serde(default)]
    pub spirit_seats: Option<u32>,
    /// Replaces a healing building's `vials_per_year`, 1 to 4 (`spirit_water`, #739).
    #[serde(default)]
    pub vials_per_year: Option<u32>,
    /// A power source finished beside one of `beside`'s terrains burns no fuel, and reaches at
    /// least `radius` tiles (`steam_power`'s Steam Engine, #757).
    #[serde(default)]
    pub bank: Option<UpgradeBank>,
}

/// The `bank` upgrade's value (#757): the terrains a source's footprint ring must touch to be
/// on the bank, and the base power radius (1 to 12, before `power_generation`) it gets there if
/// that is larger than its own.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpgradeBank {
    pub beside: Vec<crate::defs::Terrain>,
    pub radius: u32,
}

/// The `aura` upgrade's value: the multipliers of a `[building.aura]`, whose radius is the heat
/// source's own reach (#724).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpgradeAura {
    #[serde(default)]
    pub heal: Option<f32>,
    #[serde(default)]
    pub chi_regen: Option<f32>,
    #[serde(default)]
    pub study: Option<f32>,
}

fn default_crew_tier() -> crate::standing::Tier {
    crate::standing::Tier::Notable
}

/// The `automate` upgrade's value (#725): `rate` 0.1 to 1.0, `radius` 1 to 8 (unscaled, from
/// the source's footprint), and `beside` (#1037), terrains a machine's own footprint must touch
/// to run (Water's race, Earth's face); empty for anywhere in reach.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpgradeAutomate {
    pub rate: f32,
    pub radius: u32,
    #[serde(default)]
    pub beside: Vec<crate::defs::Terrain>,
    /// The draw its machines can share before they brown out (#1030); 0 for no limit.
    #[serde(default)]
    pub capacity: u32,
    /// Residents who can crew it, each adding `per_crew` to `capacity` (#1030).
    #[serde(default)]
    pub crew: u32,
    #[serde(default)]
    pub per_crew: u32,
    /// The lowest standing tier that can crew it (#1113). Defaults to Notable; the plants set
    /// `settler` so a city without Notables can still power its way to them.
    #[serde(default = "default_crew_tier")]
    pub crew_tier: crate::standing::Tier,
}

/// A school: one permanent fork in a nation's tree (`[[school]]` in `data/research.toml`,
/// docs/design/horizons-phase-4.md, "Shared sim work, 1. Schools"). Indexed by `SchoolId`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchoolDef {
    pub id: String,
    pub nation: Nation,
    /// The fork's heading on the Research screen and in the confirm: `Which city?`.
    pub question: String,
}

/// A school's position in `Defs::schools`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SchoolId(pub u16);

#[derive(Debug, Clone, PartialEq)]
pub struct TechDef {
    pub id: String,
    pub name: String,
    pub description: String,
    /// `None` for the shared civilization tier and for a `nations` tech; otherwise only this
    /// nation sees the tech.
    pub nation: Option<Nation>,
    /// Empty unless the data says `nations = [...]`: a tech for those nations only (at least
    /// two, never alongside `nation`), such as `herding`. Its prereqs are shared techs. Ask
    /// `open_to` and `is_shared` rather than reading this and `nation`.
    pub nations: Vec<Nation>,
    /// Knowledge points, always > 0.
    pub cost: u32,
    /// Every prereq is smaller than this tech's own id (file order is topological).
    pub prereqs: Vec<TechId>,
    pub unlocks: Unlocks,
    /// Counted by the Harmony Gate's signs (`core = true` in the data): `BranchComplete` counts
    /// only a nation's core techs, and `EveryBuilding` only buildings no tech or a core tech
    /// unlocks. Defaults to false, so a later tech can't lengthen the gate by forgetting a line
    /// (docs/design/horizons-phase-1.md, "The rule every phase-1 tech follows").
    pub core: bool,
    /// Conditions beyond `prereqs` (`Requires`); none for most techs.
    pub requires: Requires,
    /// The school this tech is one option of (`school = "..."`). Learning any other tech of the
    /// same school closes this one for the rest of the game (`Research::closed_by`).
    pub school: Option<SchoolId>,
    /// Items haulers must bring to a study hall before the tech completes
    /// (`[[tech.cost_items]]`, docs/design/horizons-phase-4.md, "Item bills"). Empty for most
    /// techs. Never scaled by the difficulty preset's `research_cost`.
    pub cost_items: Vec<Stack>,
    /// Set for a hidden tech (`[tech.teaching]`, docs/design/horizons-phase-5.md): the tree
    /// shows it only once a draft keeps or loses it.
    pub teaching: Option<TeachingDef>,
    /// The two nations a fusion tech joins (`fusion = ["earth", "fire"]`, in file order), `None`
    /// for every other tech. A fusion is open to every nation once the gate stands
    /// (`Facts::united`) and names neither `nation` nor `nations`; its `requires.residents` are
    /// exactly these two nations (docs/design/horizons-phase-6.md, "Fusions"). Ask `is_fusion`.
    pub fusion: Option<[Nation; 2]>,
    /// Set by `teachable = true`: a settlement of another nation can learn this tech once the
    /// gate stands, at `[settings] borrow_cost` times its cost while `borrow_residents` people of
    /// this tech's nation live there (docs/design/horizons-phase-6.md, "Borrowed techs"). Only a
    /// tech of a single `nation` that is neither a school option nor a fusion can be. One that
    /// unlocks an ability is a leaf of the tree (#969). Ask `borrowed_from`.
    pub teachable: bool,
}

impl TechDef {
    /// The nation this tech is borrowed from if `home` learns it: the tech's own nation when it
    /// is `teachable` and not `home`'s. `None` for every tech `home` simply researches.
    pub fn borrowed_from(&self, home: Nation) -> Option<Nation> {
        self.nation.filter(|&n| self.teachable && n != home)
    }

    /// Whether `home` can learn this tech: its own tree, a fusion, or a teachable tech of another
    /// nation. (`open_to` is only the first two: the tree page.)
    pub fn learnable_by(&self, home: Nation) -> bool {
        self.open_to(home) || self.borrowed_from(home).is_some()
    }

    /// Whether this tech's `modifiers` reach a unit of `unit` in a settlement of `home`: shared
    /// and fusion techs reach everyone, a nation's techs its own units and the home nation's
    /// (`effective_modifiers`). Only a borrowed tech is left out for the home nation's units.
    pub fn modifiers_apply(&self, unit: Nation, home: Nation) -> bool {
        self.nation.is_none_or(|n| n == home || n == unit)
    }

    /// Knowledge points `home` pays for this tech before the difficulty preset's
    /// `research_cost`: its own `cost`, times `borrow_cost` if `home` borrows it. Rounded to
    /// whole points; the sim itself pays the exact amount (`cost_millis`).
    pub fn cost_for(&self, home: Nation, borrow_cost: f32) -> u32 {
        match self.borrowed_from(home) {
            Some(_) => (f64::from(self.cost) * f64::from(borrow_cost)).round() as u32,
            None => self.cost,
        }
    }

    /// The `requires` conditions `facts` doesn't meet yet for `home`, in `Requires::unmet`'s
    /// order, then (for a borrowed tech) the implicit `residents = { <nation> = borrow_residents }`
    /// unless an explicit `requires.residents` already asks for as many.
    pub fn unmet(&self, home: Nation, facts: &Facts<'_>, defs: &Defs) -> Vec<Condition> {
        let mut out = self.requires.unmet(facts, defs);
        if let Some(nation) = self.borrowed_from(home) {
            let need = defs.research.borrow_residents;
            let have = u32::from(facts.residents[nation.index()]);
            let asked = self.requires.residents.get(&nation).is_some_and(|&n| n >= need);
            if have < need && !asked {
                out.push(Condition::Residents { nation, need, have });
            }
        }
        out
    }

    /// Whether this is a fusion tech (`fusion` is set).
    pub fn is_fusion(&self) -> bool {
        self.fusion.is_some()
    }

    /// Whether the tree shows this tech, given the gate: a fusion, or a tech that
    /// `requires.united` (the Republic era's goods, #1027), only once it stands
    /// (`Facts::united`). Every other tech is always shown here (a teaching has its own rule,
    /// `World::is_hidden_teaching`).
    pub fn visible_when(&self, united: bool) -> bool {
        (self.fusion.is_none() && !self.requires.united) || united
    }

    /// Whether `prereq` may be required by a fusion tech of `pair`: a shared tech, or a teachable
    /// tech of either nation of the pair. The one place that rule lives.
    fn fusion_may_require(prereq: &TechDef, pair: [Nation; 2]) -> bool {
        prereq.is_shared() || (prereq.teachable && prereq.nation.is_some_and(|n| pair.contains(&n)))
    }

    /// Whether `nation` sees this tech: it is shared, or it is the tech's own nation, or one of
    /// its `nations`, or it is a fusion (every nation, once the gate stands: `visible_when`).
    pub fn open_to(&self, nation: Nation) -> bool {
        if self.fusion.is_some() {
            return true;
        }
        match self.nation {
            Some(n) => n == nation,
            None => self.nations.is_empty() || self.nations.contains(&nation),
        }
    }

    /// Whether every nation sees this tech: the shared civilization tier.
    pub fn is_shared(&self) -> bool {
        self.nation.is_none() && self.nations.is_empty() && self.fusion.is_none()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResearchFile {
    settings: ResearchSettings,
    #[serde(default)]
    school: Vec<SchoolDef>,
    #[serde(default)]
    tech: Vec<RawTech>,
    #[serde(default)]
    teachings: Option<RawTeachings>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTech {
    id: String,
    name: String,
    description: String,
    #[serde(default)]
    nation: Option<Nation>,
    #[serde(default)]
    nations: Vec<Nation>,
    cost: u32,
    #[serde(default)]
    prereqs: Vec<String>,
    #[serde(default)]
    unlocks: Unlocks,
    #[serde(default)]
    core: bool,
    #[serde(default)]
    requires: Requires,
    #[serde(default)]
    school: Option<String>,
    #[serde(default)]
    cost_items: Vec<RawCostItem>,
    #[serde(default)]
    teaching: Option<TeachingDef>,
    #[serde(default)]
    fusion: Option<Vec<Nation>>,
    #[serde(default)]
    teachable: bool,
}

/// Each tech's `cost_items` as written, by `TechId`, for `resolve_cost_items` once the items
/// are known.
pub(crate) type RawCostItems = Vec<(TechId, Vec<RawCostItem>)>;

fn nation_label(n: Option<Nation>) -> &'static str {
    n.map_or("shared", Nation::as_str)
}

/// Validates a tech's `teachable = true` (docs/design/horizons-phase-6.md, "Borrowed techs:
/// `teachable`"): a single `nation` (not shared, not `nations`, so not `herding`), no school, no
/// fusion, and no `cost_items`, because a borrowed tech has no item bill. It may unlock
/// abilities (#969: the leaf bends), and then no tech may require it (checked where prereqs
/// resolve), so a borrowed bend never drags a chain of borrowed bends behind it. The message is
/// the tech's error, without its id.
fn check_teachable(raw: &RawTech) -> Result<(), String> {
    if !raw.nations.is_empty() {
        return Err("`teachable` can't be combined with `nations`".into());
    }
    if raw.nation.is_none() {
        return Err("`teachable` needs a single `nation`, not a shared tech".into());
    }
    for (what, set) in [
        ("fusion", raw.fusion.is_some()),
        ("school", raw.school.is_some()),
        ("cost_items", !raw.cost_items.is_empty()),
    ] {
        if set {
            return Err(format!("a teachable tech can't be combined with `{what}`"));
        }
    }
    Ok(())
}

/// Validates a tech's `fusion = [a, b]` against the rest of the tech (docs/design/horizons-phase-6.md,
/// "Fusions: the `fusion` field"): two distinct nations; no `nation`, `nations`, `school`,
/// `teaching`, `teachable` or `core`; `requires.residents` naming exactly those two; `masters` optional (#955), and
/// when given `masters_of` naming one or both. The message is the tech's error, without its id.
fn check_fusion(raw: &RawTech, pair: &[Nation]) -> Result<[Nation; 2], String> {
    let [a, b] = pair else {
        return Err(format!("`fusion` must list exactly two nations, not {}", pair.len()));
    };
    if a == b {
        return Err(format!("`fusion` lists {} twice", a.as_str()));
    }
    for (what, set) in [
        ("nation", raw.nation.is_some()),
        ("nations", !raw.nations.is_empty()),
        ("school", raw.school.is_some()),
        ("teaching", raw.teaching.is_some()),
        ("teachable", raw.teachable),
        ("core", raw.core),
    ] {
        if set {
            return Err(format!("a fusion can't be combined with `{what}`"));
        }
    }
    let res = &raw.requires.residents;
    if res.len() != 2 || !res.contains_key(a) || !res.contains_key(b) {
        return Err(format!(
            "a fusion's requires.residents must name exactly {} and {}",
            a.as_str(),
            b.as_str()
        ));
    }
    let of = raw.requires.masters_of.as_deref().unwrap_or(&[]);
    if let Some(n) = of.iter().find(|n| **n != *a && **n != *b) {
        return Err(format!(
            "requires.masters_of names {}, which isn't one of the fusion's nations",
            n.as_str()
        ));
    }
    Ok([*a, *b])
}

impl ResearchFile {
    /// Validates the file and resolves string prereqs to `TechId`s and school names to
    /// `SchoolId`s. A school's rules that need the nations' starting techs are checked later, by
    /// `check_schools`.
    pub(crate) fn resolve(
        self,
    ) -> Result<(ResearchSettings, Vec<SchoolDef>, Vec<TechDef>, RawCostItems), DefsError> {
        let mut s = self.settings;
        for (what, v) in [
            ("passive_knowledge_per_minute", s.passive_knowledge_per_minute),
            ("study_knowledge_per_minute", s.study_knowledge_per_minute),
            ("idle_knowledge_cap", s.idle_knowledge_cap),
        ] {
            if !(v.is_finite() && v >= 0.0) {
                return Err(DefsError(format!(
                    "research settings: {what} must be finite and >= 0"
                )));
            }
        }
        if !(s.borrow_cost.is_finite() && (1.0..=MAX_BORROW_COST).contains(&s.borrow_cost)) {
            return Err(DefsError(format!(
                "research settings: borrow_cost must be 1 to {MAX_BORROW_COST}"
            )));
        }
        if !(1..=MAX_RESIDENTS_REQUIRED).contains(&s.borrow_residents) {
            return Err(DefsError(format!(
                "research settings: borrow_residents must be 1 to {MAX_RESIDENTS_REQUIRED}"
            )));
        }
        s.passive_millis_per_tick = millis_per_tick(s.passive_knowledge_per_minute);
        s.study_millis_per_tick = millis_per_tick(s.study_knowledge_per_minute);
        s.idle_knowledge_cap_millis =
            (s.idle_knowledge_cap * MILLIS_PER_POINT as f64).round() as u64;
        s.empty_scroll_knowledge = self.teachings.map_or(0, |t| t.empty_scroll_knowledge);
        if self.tech.len() > usize::from(u16::MAX) {
            return Err(DefsError(format!("too many techs: {}", self.tech.len())));
        }

        let schools = self.school;
        for (k, sc) in schools.iter().enumerate() {
            if schools[..k].iter().any(|o| o.id == sc.id) {
                return Err(DefsError(format!("school {}: duplicate id", sc.id)));
            }
            if let Some(o) = schools[..k].iter().find(|o| o.nation == sc.nation) {
                return Err(DefsError(format!(
                    "school {}: {} already has a school ({}); a nation has at most one",
                    sc.id,
                    sc.nation.as_str(),
                    o.id
                )));
            }
        }

        let mut raw_costs: RawCostItems = Vec::new();
        let mut techs: Vec<TechDef> = Vec::with_capacity(self.tech.len());
        let find = |techs: &[TechDef], id: &str| techs.iter().position(|t| t.id == id);
        for raw in self.tech {
            let err = |msg: String| DefsError(format!("tech {}: {msg}", raw.id));
            if find(&techs, &raw.id).is_some() {
                return Err(err("duplicate id".into()));
            }
            if raw.cost == 0 {
                return Err(err("cost must be > 0".into()));
            }
            if !raw.nations.is_empty() {
                if raw.nation.is_some() {
                    return Err(err("`nations` can't be combined with `nation`".into()));
                }
                if raw.nations.len() < 2 {
                    return Err(err(
                        "`nations` must list at least two nations (use `nation` for one)".into(),
                    ));
                }
                for (k, n) in raw.nations.iter().enumerate() {
                    if raw.nations[..k].contains(n) {
                        return Err(err(format!("nation {} listed twice", n.as_str())));
                    }
                }
            }
            let fusion = match &raw.fusion {
                None => None,
                Some(pair) => Some(check_fusion(&raw, pair).map_err(&err)?),
            };
            if raw.teachable {
                check_teachable(&raw).map_err(&err)?;
            }
            if let Some(n) = raw.requires.scrolls_read
                && !(1..=MAX_SCROLLS_REQUIRED).contains(&n)
            {
                return Err(err(format!(
                    "requires.scrolls_read = {n} must be 1 to {MAX_SCROLLS_REQUIRED}"
                )));
            }
            for (key, v, max) in [
                ("population", raw.requires.population, MAX_POPULATION_REQUIRED),
                ("masters", raw.requires.masters, MAX_MASTERS_REQUIRED),
            ] {
                if let Some(n) = v
                    && !(1..=max).contains(&n)
                {
                    return Err(err(format!("requires.{key} = {n} must be 1 to {max}")));
                }
            }
            if let Some(n) = raw.requires.balance
                && !(1..=100).contains(&n)
            {
                return Err(err(format!("requires.balance = {n} must be 1 to 100")));
            }
            for (key, map) in
                [("residents", &raw.requires.residents), ("notables", &raw.requires.notables)]
            {
                for (&nation, &n) in map {
                    if !(1..=MAX_RESIDENTS_REQUIRED).contains(&n) {
                        return Err(err(format!(
                            "requires.{key}.{} = {n} must be 1 to {MAX_RESIDENTS_REQUIRED}",
                            nation.as_str()
                        )));
                    }
                }
            }
            if let Some(of) = &raw.requires.masters_of {
                if raw.requires.masters.is_none() {
                    return Err(err("requires.masters_of needs requires.masters".into()));
                }
                if of.is_empty() || of.len() > Nation::ALL.len() {
                    return Err(err("requires.masters_of must name 1 to 4 nations".into()));
                }
                for (k, n) in of.iter().enumerate() {
                    if of[..k].contains(n) {
                        return Err(err(format!("requires.masters_of lists {} twice", n.as_str())));
                    }
                }
            }
            if raw.core
                && (raw.requires.population.is_some()
                    || raw.requires.masters.is_some()
                    || !raw.requires.residents.is_empty())
            {
                return Err(err(
                    "a core tech can't have `requires.population`, `masters` or `residents`".into(),
                ));
            }
            for (field, m) in raw.unlocks.modifiers.iter() {
                if !(m.is_finite() && m > 0.0 && m <= MAX_MULTIPLIER) {
                    return Err(err(format!(
                        "multiplier {field} = {m} must be finite and in (0, {MAX_MULTIPLIER}]"
                    )));
                }
            }
            for (k, f) in raw.unlocks.features.iter().enumerate() {
                if raw.unlocks.features[..k].contains(f) {
                    return Err(err(format!("feature {f:?} listed twice")));
                }
                if let Some(other) = techs.iter().find(|t| t.unlocks.features.contains(f)) {
                    return Err(err(format!(
                        "feature {f:?} is already unlocked by {:?}; a feature has one tech",
                        other.id
                    )));
                }
            }
            let mut prereqs = Vec::with_capacity(raw.prereqs.len());
            for p in &raw.prereqs {
                // Only earlier techs are in `techs`, so a forward reference lands here too.
                let Some(i) = find(&techs, p) else {
                    return Err(err(format!(
                        "unknown prereq {p:?} (prereqs must be defined earlier in the file)"
                    )));
                };
                let id = TechId(i as u16);
                if prereqs.contains(&id) {
                    return Err(err(format!("prereq {p:?} listed twice")));
                }
                if let Some(pair) = fusion {
                    if !TechDef::fusion_may_require(&techs[i], pair) {
                        return Err(err(format!(
                            "a fusion can only require shared techs or its nations' teachable ones, \
                             and {p:?} isn't one"
                        )));
                    }
                } else if techs[i].fusion.is_some() {
                    return Err(err(format!(
                        "{p:?} is a fusion, which no other tech can require yet"
                    )));
                }
                if fusion.is_none() && !raw.nations.is_empty() && !techs[i].is_shared() {
                    return Err(err(format!(
                        "a `nations` tech can only require shared techs, and {p:?} isn't one"
                    )));
                }
                if !techs[i].nations.is_empty() {
                    return Err(err(format!(
                        "{p:?} is a `nations` tech, which no other tech can require yet"
                    )));
                }
                let pn = techs[i].nation;
                if fusion.is_none() && pn.is_some() && pn != raw.nation {
                    return Err(err(format!(
                        "a {} tech can't require {p:?}, a {} tech",
                        nation_label(raw.nation),
                        nation_label(pn)
                    )));
                }
                if techs[i].school.is_some() {
                    return Err(err(format!(
                        "{p:?} is a school tech, which no other tech can require"
                    )));
                }
                if techs[i].teaching.is_some() {
                    return Err(err(format!(
                        "{p:?} is a teaching, which no other tech can require"
                    )));
                }
                if techs[i].teachable && !techs[i].unlocks.abilities.is_empty() {
                    return Err(err(format!(
                        "{p:?} is a teachable bend, which no other tech can require"
                    )));
                }
                prereqs.push(id);
            }
            let school = match &raw.school {
                None => None,
                Some(name) => {
                    let Some(k) = schools.iter().position(|sc| sc.id == *name) else {
                        return Err(err(format!("unknown school {name:?}")));
                    };
                    if raw.nation != Some(schools[k].nation) {
                        return Err(err(format!(
                            "school {name:?} is {}'s, and this is a {} tech",
                            schools[k].nation.as_str(),
                            nation_label(raw.nation)
                        )));
                    }
                    if raw.core {
                        return Err(err("a school tech can't be `core`".into()));
                    }
                    Some(SchoolId(k as u16))
                }
            };
            if let Some(t) = &raw.teaching {
                if raw.core {
                    return Err(err("a teaching can't be `core`".into()));
                }
                if raw.school.is_some() {
                    return Err(err("a teaching can't be a school option".into()));
                }
                if let Some(site) = &t.site {
                    if site.terrains.is_none() && site.biomes.is_none() {
                        return Err(err("teaching.site needs terrains or biomes".into()));
                    }
                    if !(1..=100).contains(&site.within) {
                        return Err(err("teaching.site.within must be 1 to 100".into()));
                    }
                    if site.min_tiles == 0 {
                        return Err(err("teaching.site.min_tiles must be at least 1".into()));
                    }
                }
            }
            if !raw.cost_items.is_empty() {
                if raw.core {
                    return Err(err("a core tech can't have `cost_items`".into()));
                }
                if raw.cost < s.cost_items_from {
                    return Err(err(format!(
                        "`cost_items` needs a cost of at least {} (cost_items_from), not {}",
                        s.cost_items_from, raw.cost
                    )));
                }
                for (k, c) in raw.cost_items.iter().enumerate() {
                    if raw.cost_items[..k].iter().any(|o| o.item == c.item) {
                        return Err(err(format!("cost_items: {:?} listed twice", c.item)));
                    }
                    if !(1..=MAX_COST_ITEM_COUNT).contains(&c.count) {
                        return Err(err(format!(
                            "cost_items: {} x{} must be 1 to {MAX_COST_ITEM_COUNT}",
                            c.item, c.count
                        )));
                    }
                }
                if s.bill_hall.is_none() {
                    return Err(err("`cost_items` needs research settings `bill_hall`".into()));
                }
                raw_costs.push((TechId(techs.len() as u16), raw.cost_items));
            }
            techs.push(TechDef {
                id: raw.id,
                name: raw.name,
                description: raw.description,
                nation: raw.nation,
                nations: raw.nations,
                cost: raw.cost,
                prereqs,
                unlocks: raw.unlocks,
                core: raw.core,
                requires: raw.requires,
                school,
                cost_items: Vec::new(),
                teaching: raw.teaching,
                fusion,
                teachable: raw.teachable,
            });
        }
        for (k, sc) in schools.iter().enumerate() {
            let n = techs.iter().filter(|t| t.school == Some(SchoolId(k as u16))).count();
            if n == 0 {
                return Err(DefsError(format!("school {}: no tech names it", sc.id)));
            }
            if n != 2 {
                return Err(DefsError(format!(
                    "school {}: has {n} techs, and a school has exactly 2",
                    sc.id
                )));
            }
        }
        Ok((s, schools, techs, raw_costs))
    }
}

/// Resolves each tech's `cost_items` against the items, and `bill_hall` against the buildings
/// (it must have seats). Runs once both are loaded.
pub(crate) fn resolve_cost_items(
    settings: &mut ResearchSettings,
    techs: &mut [TechDef],
    raw: RawCostItems,
    items: &[crate::jobs::ItemDef],
    buildings: &[crate::building::BuildingDef],
) -> Result<(), DefsError> {
    if let Some(hall) = &settings.bill_hall {
        let Some(i) = buildings.iter().position(|b| b.id == *hall) else {
            return Err(DefsError(format!(
                "research settings: bill_hall: unknown building {hall:?}"
            )));
        };
        if buildings[i].seats == 0 {
            return Err(DefsError(format!(
                "research settings: bill_hall: {hall:?} has no seats to take deliveries at"
            )));
        }
        settings.bill_hall_id = Some(crate::building::BuildingId(i as u16));
    }
    for (tech, lines) in raw {
        let def = &mut techs[tech.0 as usize];
        for line in lines {
            let Some(i) = items.iter().position(|it| it.id == line.item) else {
                return Err(DefsError(format!(
                    "tech {}: cost_items: unknown item {:?}",
                    def.id, line.item
                )));
            };
            def.cost_items.push(Stack { item: ItemId(i as u16), count: line.count });
        }
    }
    Ok(())
}

/// Checks that no nation starts with a school tech: a fork is a choice made in play. Runs once
/// `starting_techs` are resolved.
pub(crate) fn check_schools(
    techs: &[TechDef],
    nations: &[crate::nation::NationDef],
) -> Result<(), DefsError> {
    for n in nations {
        if let Some(t) = n.starting_techs.iter().find(|t| techs[t.0 as usize].school.is_some()) {
            return Err(DefsError(format!(
                "nation {}: starting_techs: {:?} is a school tech, which no nation starts with",
                n.id.as_str(),
                techs[t.0 as usize].id
            )));
        }
    }
    Ok(())
}

/// Checks that every `requires.chapter` names a `[[chapter]]` in `chapters`. Chapters live in
/// `data/endeavor.toml`, which loads after the research file, so `Defs::with_endeavor` runs this
/// once it has them.
pub(crate) fn check_chapters(
    techs: &[TechDef],
    chapters: &[crate::endeavor::ChapterDef],
) -> Result<(), DefsError> {
    for t in techs {
        if let Some(c) = &t.requires.chapter
            && !chapters.iter().any(|ch| ch.id == *c)
        {
            return Err(DefsError(format!(
                "tech {}: requires.chapter: unknown chapter {c:?} (not a [[chapter]] in endeavor.toml)",
                t.id
            )));
        }
    }
    Ok(())
}

/// Resolves a nation's `starting_techs`: each must exist and be shared or the nation's own, and
/// every prereq of a starting tech must also be a starting tech.
pub(crate) fn resolve_starting_techs(
    nation: Nation,
    ids: &[String],
    techs: &[TechDef],
) -> Result<Vec<TechId>, DefsError> {
    let err = |msg: String| DefsError(format!("nation {}: starting_techs: {msg}", nation.as_str()));
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(i) = techs.iter().position(|t| t.id == *id) else {
            return Err(err(format!("unknown tech {id:?}")));
        };
        let tech = TechId(i as u16);
        if out.contains(&tech) {
            return Err(err(format!("{id:?} listed twice")));
        }
        if techs[i].teaching.is_some() {
            return Err(err(format!("{id:?} is a teaching, which no nation starts with")));
        }
        if techs[i].fusion.is_some() {
            return Err(err(format!("{id:?} is a fusion, which no nation starts with")));
        }
        if !techs[i].open_to(nation) {
            return Err(match techs[i].nation {
                Some(n) => err(format!("{id:?} belongs to {}", n.as_str())),
                None => err(format!("{id:?} is for other nations only")),
            });
        }
        out.push(tech);
    }
    for &t in &out {
        let def = &techs[t.0 as usize];
        if let Some(p) = def.prereqs.iter().find(|p| !out.contains(p)) {
            return Err(err(format!(
                "{:?} requires {:?}, which must also be a starting tech",
                def.id, techs[p.0 as usize].id
            )));
        }
    }
    Ok(out)
}

/// A tech finishing, as logged in the world's event log (`World::tech_completions`, #605).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TechCompleted {
    pub tech: TechId,
    /// The world tick on which the tech completed.
    pub tick: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResearchError {
    /// No tech with this id exists.
    UnknownTech,
    /// The tech belongs to another nation's branch.
    WrongNation,
    AlreadyKnown,
    /// A tech the target would queue (the target itself or a prereq) has a `Requires` condition
    /// the settlement doesn't meet yet. Holds the first one, reads `needs 3 scrolls read` or
    /// `needs Known on the road`.
    NotYet(Condition),
    /// `Command::ClearResearch` with no finished Archive: clearing the target is only for
    /// starting to scribe (#709).
    NeedsArchive,
    /// The tech is one option of a school whose other option, `chosen`, is already known
    /// (docs/design/horizons-phase-4.md). Clients name it: `Closed: you chose Metal City`.
    Closed {
        chosen: TechId,
    },
    /// A teaching no draft has offered and kept yet (docs/design/horizons-phase-5.md).
    Hidden,
    /// A teaching lost to a draft: gone for the rest of the game.
    Lost,
    /// `Command::KeepTeaching` naming a tech that is in no pending offer.
    NotOffered,
    /// A fusion tech before the Harmony Gate stands (docs/design/horizons-phase-6.md).
    GateFirst,
}

impl std::fmt::Display for ResearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownTech => f.write_str("no such tech"),
            Self::WrongNation => f.write_str("that tech belongs to another nation"),
            Self::AlreadyKnown => f.write_str("that tech is already known"),
            Self::NotYet(c) => write!(f, "needs {c}"),
            Self::NeedsArchive => f.write_str("needs an Archive"),
            Self::Closed { .. } => f.write_str("the other path of this school was chosen"),
            Self::Hidden => f.write_str("that teaching hasn't been found"),
            Self::Lost => f.write_str("that teaching was lost to the ruins"),
            Self::NotOffered => f.write_str("that teaching isn't on offer"),
            Self::GateFirst => f.write_str("a fusion waits for the Harmony Gate"),
        }
    }
}

impl std::error::Error for ResearchError {}

/// A settlement's research state. Knowledge is one pool shared by the whole settlement; the
/// queue is spent from it in order, and leftover knowledge carries over.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Research {
    /// Indexed by `TechId`.
    known: Vec<bool>,
    pool_millis: u64,
    /// The next tech to finish is at the front. Always ascending by `TechId`, so every tech's
    /// unknown prereqs are ahead of it.
    queue: Vec<TechId>,
    /// A v1 to v3 save's completions (#605). Completions are logged in `World::events` now;
    /// these are merged into it on load, never written.
    #[serde(default, skip_serializing, rename = "log")]
    v3_log: Vec<TechCompleted>,
    /// Knowledge the pool's cap trimmed while scribing was on, in milli-points
    /// (docs/design/horizons-phase-3.md, "Scribing"; #709). `World::tick_scribing` turns it into
    /// scroll copies, `copy_points` x 1000 at a time. Kept when the last Archive comes down.
    #[serde(default)]
    scribe_millis: u64,
    /// What has been delivered toward queued techs' `cost_items` (docs/design/
    /// horizons-phase-4.md, "Item bills"). A bill exists once its first item arrives, and goes
    /// when its tech completes or leaves the queue.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    bills: Vec<Bill>,
    /// Items delivered toward a tech that left the queue, waiting for a finished bill hall to be
    /// dropped beside (`World::tick_bills`). Empty whenever a hall stands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    refunds: Vec<Stack>,
}

/// Items delivered so far toward one queued tech's `cost_items`, in the def's line order.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Bill {
    pub tech: TechId,
    pub delivered: Vec<u32>,
}

impl Research {
    /// Seeds the known set from the nation's `starting_techs`, with an empty pool and queue.
    pub fn new(nation: Nation, defs: &Defs) -> Self {
        let mut known = vec![false; defs.techs.len()];
        for t in &defs.nation(nation).starting_techs {
            known[t.0 as usize] = true;
        }
        Self {
            known,
            pool_millis: 0,
            queue: Vec::new(),
            v3_log: Vec::new(),
            scribe_millis: 0,
            bills: Vec::new(),
            refunds: Vec::new(),
        }
    }

    /// Does this state cover exactly `defs`' techs, with a queue that names only real ones? False
    /// for a state read from a save made against other data.
    pub(crate) fn fits(&self, defs: &Defs) -> bool {
        self.known.len() == defs.techs.len()
            && self.queue.iter().all(|t| (t.0 as usize) < defs.techs.len())
            && self.bills.iter().all(|b| (b.tech.0 as usize) < defs.techs.len())
    }

    /// Rebuilds the positional state of a research state read from a save for today's tech
    /// table (#602): `known` is indexed by the save's own tech table, so it is remapped through
    /// `map` (today's index of each saved index, `None` where the tech is gone) to `defs.techs`.
    /// The queue's ids were already remapped as they were read; it is re-sorted, because its
    /// invariant is ascending `TechId` and file order keeps prereqs first. Fails with the saved
    /// index of a known tech today's data doesn't have, or `None` if `known` doesn't match the
    /// save's table at all.
    pub(crate) fn remap(
        &mut self,
        map: &[Option<usize>],
        defs: &Defs,
    ) -> Result<(), Option<usize>> {
        if self.known.len() != map.len() {
            return Err(None);
        }
        let mut known = vec![false; defs.techs.len()];
        for (saved, _) in self.known.iter().enumerate().filter(|(_, k)| **k) {
            known[map[saved].ok_or(Some(saved))?] = true;
        }
        self.known = known;
        self.queue.sort_unstable();
        Ok(())
    }

    pub fn is_known(&self, tech: TechId) -> bool {
        self.known.get(tech.0 as usize).copied().unwrap_or(false)
    }

    /// Known techs in `TechId` order.
    pub fn known_techs(&self) -> impl Iterator<Item = TechId> + '_ {
        self.known.iter().enumerate().filter(|(_, k)| **k).map(|(i, _)| TechId(i as u16))
    }

    /// Banked knowledge in milli-points (1000 per point).
    pub fn pool_millis(&self) -> u64 {
        self.pool_millis
    }

    /// The research queue, front first.
    pub fn queue(&self) -> &[TechId] {
        &self.queue
    }

    /// Knowledge waiting to become scroll copies, in milli-points (#709).
    pub fn scribe_millis(&self) -> u64 {
        self.scribe_millis
    }

    /// Spends `millis` of `scribe_millis` on a copy. Only `World::tick_scribing` calls it, having
    /// checked there is that much.
    pub(crate) fn spend_scribe(&mut self, millis: u64) {
        self.scribe_millis = self.scribe_millis.saturating_sub(millis);
    }

    /// Empties the queue (`Command::ClearResearch`). What the pool holds above
    /// `idle_knowledge_cap` moves to `scribe_millis`, so nothing banked toward the dropped
    /// target is lost (#709). The caller has checked there is an Archive.
    pub(crate) fn clear_target(&mut self, defs: &Defs) {
        self.queue.clear();
        self.drop_stale_bills(defs);
        let cap = defs.research.idle_knowledge_cap_millis;
        let over = self.pool_millis.saturating_sub(cap);
        self.pool_millis -= over;
        self.scribe_millis += over;
    }

    /// Whether a pre-v4 save's completions are still waiting for `World::upgrade_from_v3`.
    pub(crate) fn has_v3_log(&self) -> bool {
        !self.v3_log.is_empty()
    }

    /// A pre-v4 save's completions, leaving none behind.
    pub(crate) fn take_v3_log(&mut self) -> Vec<TechCompleted> {
        std::mem::take(&mut self.v3_log)
    }

    /// Replaces the queue with `tech` plus its unknown prereqs, in ascending `TechId` order.
    /// Knowledge already banked is kept. Refuses with `ResearchError::NotYet`, leaving the queue
    /// as it was, if any tech it would queue has a condition `facts` doesn't meet: a `Requires`
    /// key, or for a borrowed tech the residents of its nation (`TechDef::unmet`). Conditions are
    /// checked again when the front tech completes (`tick_with`), because some can fall.
    ///
    /// A teachable tech of another nation is a target too, once the gate stands
    /// (`ResearchError::GateFirst`): it and its teachable prereqs queue as borrowed techs, and
    /// its prereqs of that nation that aren't teachable are waived (`Defs::borrow_prereqs`).
    pub fn set_target(
        &mut self,
        tech: TechId,
        nation: Nation,
        facts: &Facts<'_>,
        defs: &Defs,
    ) -> Result<(), ResearchError> {
        let def = defs.techs.get(tech.0 as usize).ok_or(ResearchError::UnknownTech)?;
        if !def.learnable_by(nation) {
            return Err(ResearchError::WrongNation);
        }
        if self.is_known(tech) {
            return Err(ResearchError::AlreadyKnown);
        }
        // A fusion is on the tree, and another nation's craft on offer, only once the gate stands.
        if !def.visible_when(facts.united) || (def.borrowed_from(nation).is_some() && !facts.united)
        {
            return Err(ResearchError::GateFirst);
        }
        // No tech requires a teaching (load refuses it), so only the target itself can be one. A
        // teaching is hidden and lost for its own nation's draft (`world/teachings.rs`); another
        // nation's city borrows a teachable one from its newcomers without finding the scroll.
        if def.teaching.is_some() && def.borrowed_from(nation).is_none() {
            if facts.lost.contains(&tech) {
                return Err(ResearchError::Lost);
            }
            if !facts.kept.contains(&tech) {
                return Err(ResearchError::Hidden);
            }
        }
        // No tech requires a school tech (load refuses it), so only the target itself can be
        // closed.
        if let Some(chosen) = self.closed_by(tech, defs) {
            return Err(ResearchError::Closed { chosen });
        }
        // Prereqs always have smaller ids, so one descending pass finds the whole closure.
        let mut needed = vec![false; tech.0 as usize + 1];
        needed[tech.0 as usize] = true;
        for i in (0..=tech.0 as usize).rev() {
            if needed[i] && !self.known[i] {
                // A borrowed tech's own-nation prereqs that aren't teachable are waived.
                if defs.techs[i].borrowed_from(nation).is_some() {
                    for p in defs.borrow_prereqs(TechId(i as u16)) {
                        needed[p.0 as usize] = true;
                    }
                } else {
                    for p in &defs.techs[i].prereqs {
                        needed[p.0 as usize] = true;
                    }
                }
            }
        }
        let queue: Vec<TechId> = (0..needed.len())
            .filter(|&i| needed[i] && !self.known[i])
            .map(|i| TechId(i as u16))
            .collect();
        for &t in &queue {
            if let Some(c) = defs.tech(t).unmet(nation, facts, defs).into_iter().next() {
                return Err(ResearchError::NotYet(c));
            }
        }
        self.queue = queue;
        self.drop_stale_bills(defs);
        Ok(())
    }

    /// Moves what was delivered toward any tech no longer queued to `refunds`.
    fn drop_stale_bills(&mut self, defs: &Defs) {
        let queue = &self.queue;
        let (keep, stale): (Vec<Bill>, Vec<Bill>) =
            std::mem::take(&mut self.bills).into_iter().partition(|b| queue.contains(&b.tech));
        self.bills = keep;
        for bill in stale {
            for (line, &n) in defs.tech(bill.tech).cost_items.iter().zip(&bill.delivered) {
                if n > 0 {
                    self.refunds.push(Stack { item: line.item, count: n });
                }
            }
        }
    }

    /// The bill of a queued tech: its `cost_items` with what has been delivered of each, as
    /// `(item, delivered, needed)`, in line order. Empty for a tech with no `cost_items`.
    pub fn bill(&self, tech: TechId, defs: &Defs) -> Vec<(ItemId, u32, u32)> {
        let delivered = self.bills.iter().find(|b| b.tech == tech).map(|b| &b.delivered);
        defs.tech(tech)
            .cost_items
            .iter()
            .enumerate()
            .map(|(k, line)| {
                let got = delivered.and_then(|d| d.get(k)).copied().unwrap_or(0);
                (line.item, got.min(line.count), line.count)
            })
            .collect()
    }

    /// Whether `tech`'s bill is in: true for a tech with no `cost_items`.
    pub fn bill_full(&self, tech: TechId, defs: &Defs) -> bool {
        self.bill(tech, defs).iter().all(|&(_, got, need)| got >= need)
    }

    /// What queued techs still owe, front first: `(tech, item, still owed)` for each short line.
    pub fn bills_owed<'a>(
        &'a self,
        defs: &'a Defs,
    ) -> impl Iterator<Item = (TechId, ItemId, u32)> + 'a {
        self.queue.iter().flat_map(move |&t| {
            self.bill(t, defs)
                .into_iter()
                .filter(|&(_, got, need)| got < need)
                .map(move |(item, got, need)| (t, item, need - got))
        })
    }

    /// Puts up to `count` of `item` on the first queued bill short of it, never more than it
    /// owes. Returns how many it took; the rest stays with the carrier.
    pub(crate) fn pay_bill(&mut self, item: ItemId, count: u32, defs: &Defs) -> u32 {
        let Some((tech, _, owed)) = self.bills_owed(defs).find(|&(_, i, _)| i == item) else {
            return 0;
        };
        let put = count.min(owed);
        let lines = &defs.tech(tech).cost_items;
        let k = lines.iter().position(|l| l.item == item).expect("owed, so listed");
        let bill = match self.bills.iter().position(|b| b.tech == tech) {
            Some(b) => &mut self.bills[b],
            None => {
                self.bills.push(Bill { tech, delivered: vec![0; lines.len()] });
                self.bills.last_mut().expect("just pushed")
            }
        };
        if bill.delivered.len() < lines.len() {
            bill.delivered.resize(lines.len(), 0);
        }
        bill.delivered[k] += put;
        put
    }

    /// Whether the front tech is waiting only on its bill: the pool already covers its scaled
    /// cost and some line is short. Study seats are then not worth claiming (#284's rule), so
    /// scholars become hands for the hauling.
    pub fn waiting_on_bill(&self, defs: &Defs, research_cost: f32, home: Nation) -> bool {
        self.queue.first().is_some_and(|&front| {
            self.pool_millis >= cost_millis(defs, front, home, research_cost)
                && !self.bill_full(front, defs)
        })
    }

    /// Items waiting to be dropped beside a bill hall, leaving none behind.
    pub(crate) fn take_refunds(&mut self) -> Vec<Stack> {
        std::mem::take(&mut self.refunds)
    }

    /// Whether any refund is waiting for a bill hall.
    pub(crate) fn has_refunds(&self) -> bool {
        !self.refunds.is_empty()
    }

    /// The known school mate that closes `tech`, if any: `None` for a tech outside a school, and
    /// for a school tech while no other option of its school is learned. Closed is derived from
    /// `known` alone, so nothing about it is saved. Queuing a school tech closes nothing.
    pub fn closed_by(&self, tech: TechId, defs: &Defs) -> Option<TechId> {
        defs.school_mates(tech).find(|&m| self.is_known(m))
    }

    /// Adds knowledge straight to the pool, outside the passive trickle `tick` adds on its own:
    /// an ancient scroll, read and used up at a study hall (`world/work.rs`, #24). A one-off
    /// reward, so unlike `add_toward_target` it isn't capped. Techs it can now afford complete
    /// on the next `tick`, not immediately, so knowledge earned partway through a tick can't
    /// retroactively unlock something earlier in that same tick.
    pub fn add_knowledge(&mut self, millis: u64) {
        self.pool_millis += millis;
    }

    /// The most the pool may hold right now: `research_cost` times the cost of the tech at the
    /// front of the queue (the one it is currently paying toward), or the unscaled
    /// `idle_knowledge_cap_millis` with nothing queued (a flat buffer, not a cost, so the
    /// difficulty preset's `research_cost` knob doesn't touch it). Used by `add_toward_target` so
    /// a steady, no-effort source can't bank ahead of what is actually being worked toward
    /// (#284).
    fn cap_millis(&self, defs: &Defs, research_cost: f32, home: Nation) -> u64 {
        match self.queue.first() {
            Some(&front) => cost_millis(defs, front, home, research_cost),
            None => defs.research.idle_knowledge_cap_millis,
        }
    }

    /// Adds knowledge from a source that runs on its own with no cost to the player: the passive
    /// "oral tradition" trickle (`tick`) and a seated scholar (`world/study.rs`, #21). Clamped at
    /// `cap_millis` so hours of it can't quietly bank toward several techs at once, the bug
    /// #284 fixed (an ancient scroll, `add_knowledge`, is a deliberate one-off reward and isn't
    /// capped this way). `research_cost` is the difficulty preset's knob (1.0 is identity, #294).
    /// With `scribing` on (`World::scribing_on`, #709) what the clamp trims goes to
    /// `scribe_millis` instead of being lost; the pool's own arithmetic is the same either way.
    pub(crate) fn add_toward_target(
        &mut self,
        millis: u64,
        defs: &Defs,
        research_cost: f32,
        home: Nation,
        scribing: bool,
    ) {
        let total = self.pool_millis + millis;
        let cap = self.cap_millis(defs, research_cost, home);
        self.pool_millis = total.min(cap);
        if scribing {
            self.scribe_millis += total - self.pool_millis;
        }
    }

    /// Marks `tech` known at once, skipping the queue and its cost. For tests that need a nation
    /// to have a tech without waiting out the research, and the Republic playtest start
    /// (`World::start_republic`, #1025).
    pub(crate) fn grant(&mut self, tech: TechId) {
        self.known[tech.0 as usize] = true;
    }

    /// Adds knowledge straight to the pool with no cap, for tests that want to skip ahead of
    /// what natural production could bank (`add_toward_target`'s cap is what #284 is about, not
    /// these tests).
    #[cfg(test)]
    pub(crate) fn bank_for_test(&mut self, millis: u64) {
        self.pool_millis += millis;
    }

    /// Adds one tick of passive knowledge, then completes queued techs the pool can pay for,
    /// returning them in order (the world logs them, `World::tech_completions`). `tick` is the
    /// world tick being simulated, recorded on completions. `research_cost` is the difficulty
    /// preset's knob, multiplying every tech's cost (1.0 is identity, #294). `home` is the
    /// settlement's nation, which decides what a borrowed tech costs. Checks no `requires`
    /// condition (it knows no facts): the world goes through `tick_with`.
    #[must_use = "the completions belong in the world's event log"]
    pub fn tick(
        &mut self,
        tick: u64,
        defs: &Defs,
        research_cost: f32,
        home: Nation,
    ) -> Vec<TechCompleted> {
        self.tick_scribing(tick, defs, research_cost, home, false, None)
    }

    /// `tick`, but a tech completes only while `facts` meets its `requires` too. With the
    /// knowledge and the bill in and a condition unmet, the front tech waits (`waiting_on`).
    #[must_use = "the completions belong in the world's event log"]
    pub fn tick_with(
        &mut self,
        tick: u64,
        defs: &Defs,
        research_cost: f32,
        home: Nation,
        facts: &Facts<'_>,
    ) -> Vec<TechCompleted> {
        self.tick_scribing(tick, defs, research_cost, home, false, Some(facts))
    }

    /// The first `requires` condition `facts` doesn't meet on the front tech, once its knowledge
    /// and its bill are in: the tech is waiting on it (`Waiting: 3 Fire residents (2 live here)`).
    /// `None` while knowledge or the bill is still short (those come first), with an empty
    /// queue, and once every condition holds.
    pub fn waiting_on(
        &self,
        facts: &Facts<'_>,
        defs: &Defs,
        research_cost: f32,
        home: Nation,
    ) -> Option<Condition> {
        let &front = self.queue.first()?;
        let ready = self.pool_millis >= cost_millis(defs, front, home, research_cost)
            && self.bill_full(front, defs);
        if !ready {
            return None;
        }
        defs.tech(front).unmet(home, facts, defs).into_iter().next()
    }

    /// `tick_with`, with the passive trickle's overflow scribed when `scribing` is on (#709).
    /// `facts` of `None` checks no condition (`tick`).
    #[must_use = "the completions belong in the world's event log"]
    pub(crate) fn tick_scribing(
        &mut self,
        tick: u64,
        defs: &Defs,
        research_cost: f32,
        home: Nation,
        scribing: bool,
        facts: Option<&Facts<'_>>,
    ) -> Vec<TechCompleted> {
        let mut done = Vec::new();
        self.add_toward_target(
            defs.research.passive_millis_per_tick,
            defs,
            research_cost,
            home,
            scribing,
        );
        while let Some(&front) = self.queue.first() {
            let cost = cost_millis(defs, front, home, research_cost);
            if cost > self.pool_millis || !self.bill_full(front, defs) {
                break;
            }
            // Knowledge and bill are in; a fallen condition keeps the tech at the front with its
            // points and items, and the next tick tries again.
            if facts.is_some_and(|f| !defs.tech(front).unmet(home, f, defs).is_empty()) {
                break;
            }
            self.pool_millis -= cost;
            self.queue.remove(0);
            self.bills.retain(|b| b.tech != front);
            self.known[front.0 as usize] = true;
            done.push(TechCompleted { tech: front, tick });
        }
        done
    }
}

/// What `home` pays for `tech` in milli-points: its `cost`, times `[settings] borrow_cost` if
/// `home` borrows it, times the difficulty preset's `research_cost` knob (1.0 is identity), in
/// that order. `f64` only to multiply by non-integer factors; exact for the small integer costs
/// `data/research.toml` validates, so a tech `home` researches itself at `research_cost == 1.0`
/// reproduces the unscaled value bit-for-bit.
pub(crate) fn cost_millis(defs: &Defs, tech: TechId, home: Nation, research_cost: f32) -> u64 {
    let def = defs.tech(tech);
    let borrow =
        if def.borrowed_from(home).is_some() { f64::from(defs.research.borrow_cost) } else { 1.0 };
    (f64::from(def.cost) * borrow * f64::from(research_cost) * MILLIS_PER_POINT as f64).round()
        as u64
}

#[cfg(test)]
mod fusion_tests;
#[cfg(test)]
mod teachable_tests;

#[cfg(test)]
mod tests {
    use crate::defs::{Defs, DefsError};
    use crate::nation::Nation;

    use super::TechId;

    const BIOMES: &str = include_str!("../../../data/biomes.toml");
    const RESOURCES: &str = include_str!("../../../data/resources.toml");
    const NEEDS: &str = include_str!("../../../data/needs.toml");
    const JOBS: &str = include_str!("../../../data/jobs.toml");
    const NATIONS: &str = include_str!("../../../data/nations.toml");
    const RESEARCH: &str = include_str!("../../../data/research.toml");
    const BENDING: &str = include_str!("../../../data/bending.toml");
    const BUILDINGS: &str = include_str!("../../../data/buildings.toml");

    const SETTINGS: &str = "[settings]\npassive_knowledge_per_minute = 3.0\n\
         study_knowledge_per_minute = 9.0\nidle_knowledge_cap = 10.0\n";

    /// The bundled starting techs, which every test tree below must define.
    const BASICS: &str = "
        [[tech]]
        id = 'fire_making'
        name = 'F'
        description = ''
        cost = 25
        [[tech]]
        id = 'fishing'
        name = 'F'
        description = ''
        cost = 25
        [[tech]]
        id = 'stoneworking'
        name = 'S'
        description = ''
        cost = 25
        [[tech]]
        id = 'orchards'
        name = 'O'
        description = ''
        nation = 'air'
        cost = 25
    ";

    /// The bundled bending without Call Rain, its last ability: a joint bend needs the
    /// `cloudbending` fusion (#759), which these tests' own research tables don't have.
    fn bending() -> &'static str {
        &BENDING[..BENDING.find("# Water + Air, from the `cloudbending`").expect("Call Rain")]
    }

    fn load(research: &str, nations: &str) -> Result<Defs, DefsError> {
        Defs::from_toml(BIOMES, RESOURCES, nations, research, NEEDS, JOBS, bending(), BUILDINGS)
    }

    /// Loads the bundled nations with `BASICS` plus `techs`.
    fn with_techs(techs: &str) -> Result<Defs, DefsError> {
        load(&format!("{SETTINGS}{BASICS}{techs}"), NATIONS)
    }

    fn tech(id: &str, extra: &str) -> String {
        format!("\n[[tech]]\nid = '{id}'\nname = '{id}'\ndescription = ''\n{extra}\n")
    }

    fn assert_err(r: Result<Defs, DefsError>, needle: &str) {
        let err = r.expect_err("should be rejected");
        assert!(err.0.contains(needle), "expected {needle:?} in: {err}");
    }

    #[test]
    fn bundled_tree_loads() {
        let defs = Defs::bundled();
        assert!(defs.techs.len() >= 11 + 6 * 3 + 7);
        let writing = defs.tech(defs.tech_id("writing").unwrap());
        assert_eq!(writing.nation, None);
        assert_eq!(writing.unlocks.modifiers.study, Some(1.25));
        assert_eq!(writing.prereqs, [defs.tech_id("pottery").unwrap()]);
        let walls = defs.tech(defs.tech_id("earthen_walls").unwrap());
        assert_eq!(walls.nation, Some(Nation::Earth));
        assert_eq!(walls.cost, 120);
        assert!(defs.tech_id("bloodbending").is_none());
        assert_eq!(defs.research.study_knowledge_per_minute, 9.0);
    }

    #[test]
    fn bundled_tree_has_twelve_shared_techs_and_a_branch_per_nation() {
        let defs = Defs::bundled();
        // Core techs only: the optional phase-1 techs (docs/design/horizons-phase-1.md) sit
        // outside the tree this pins.
        let count = |n| defs.techs.iter().filter(|t| t.nation == n && t.core).count();
        // 12, not 11: #383 added the shared `prospecting` tech, gating gold mining the way
        // `stoneworking` already gates stone.
        assert_eq!(count(None), 12);
        for n in [Nation::Earth, Nation::Fire, Nation::Water] {
            assert_eq!(count(Some(n)), 6, "{n:?}");
        }
        // Air's branch also holds its starting tech, `orchards` (owner decision, research.md).
        assert_eq!(count(Some(Nation::Air)), 7);
    }

    #[test]
    fn bundled_starting_techs() {
        let defs = Defs::bundled();
        for (n, id) in [
            (Nation::Fire, "fire_making"),
            (Nation::Water, "fishing"),
            (Nation::Earth, "stoneworking"),
            (Nation::Air, "orchards"),
        ] {
            assert_eq!(defs.nation(n).starting_techs, [defs.tech_id(id).unwrap()], "{n:?}");
        }
    }

    #[test]
    fn every_nation_starts_with_unit_study() {
        let defs = Defs::bundled();
        for n in Nation::ALL {
            assert_eq!(defs.nation(n).modifiers.study, 1.0, "{n:?}");
        }
    }

    #[test]
    fn prereqs_resolve_in_topological_order() {
        let defs =
            with_techs(&tech("a", "cost = 1\nprereqs = ['fire_making', 'fishing']")).unwrap();
        let a = defs.tech_id("a").unwrap();
        let expect = [defs.tech_id("fire_making").unwrap(), defs.tech_id("fishing").unwrap()];
        assert_eq!(defs.tech(a).prereqs, expect);
        assert!(defs.tech(a).prereqs.iter().all(|&p| p < a));
        assert_eq!(defs.tech(TechId(0)).id, "fire_making");
    }

    #[test]
    fn duplicate_id_is_rejected() {
        assert_err(with_techs(&tech("fishing", "cost = 1")), "duplicate id");
    }

    #[test]
    fn unknown_prereq_is_rejected() {
        assert_err(with_techs(&tech("a", "cost = 1\nprereqs = ['alchemy']")), "alchemy");
    }

    #[test]
    fn prereq_after_its_dependant_is_rejected() {
        let src = tech("a", "cost = 1\nprereqs = ['b']") + &tech("b", "cost = 1");
        assert_err(with_techs(&src), "defined earlier");
    }

    #[test]
    fn self_prereq_is_rejected() {
        assert_err(with_techs(&tech("a", "cost = 1\nprereqs = ['a']")), "unknown prereq");
    }

    #[test]
    fn duplicate_prereq_is_rejected() {
        let src = tech("a", "cost = 1\nprereqs = ['fishing', 'fishing']");
        assert_err(with_techs(&src), "twice");
    }

    #[test]
    fn shared_tech_requiring_a_nation_tech_is_rejected() {
        assert_err(with_techs(&tech("a", "cost = 1\nprereqs = ['orchards']")), "shared tech");
    }

    #[test]
    fn nation_tech_requiring_another_nations_tech_is_rejected() {
        let src = tech("a", "nation = 'fire'\ncost = 1\nprereqs = ['orchards']");
        assert_err(with_techs(&src), "air tech");
    }

    #[test]
    fn nation_tech_may_require_shared_and_own_techs() {
        let src = tech("a", "nation = 'air'\ncost = 1\nprereqs = ['fishing', 'orchards']");
        assert!(with_techs(&src).is_ok());
    }

    #[test]
    fn a_nations_tech_names_two_or_more_nations_and_not_nation() {
        let ok = tech("a", "nations = ['earth', 'fire']\ncost = 1\nprereqs = ['fishing']");
        let defs = with_techs(&ok).unwrap();
        let a = defs.tech(defs.tech_id("a").unwrap());
        assert_eq!((a.nation, a.nations.clone()), (None, vec![Nation::Earth, Nation::Fire]));
        assert!(!a.is_shared());
        for n in Nation::ALL {
            assert_eq!(a.open_to(n), matches!(n, Nation::Earth | Nation::Fire), "{n:?}");
            assert_eq!(defs.techs_for(n).any(|(_, t)| t.id == "a"), a.open_to(n), "{n:?}");
        }
        let one = tech("a", "nations = ['earth']\ncost = 1");
        assert_err(with_techs(&one), "at least two");
        let both = tech("a", "nation = 'earth'\nnations = ['earth', 'fire']\ncost = 1");
        assert_err(with_techs(&both), "can't be combined");
        let twice = tech("a", "nations = ['fire', 'fire']\ncost = 1");
        assert_err(with_techs(&twice), "listed twice");
        let unknown = tech("a", "nations = ['fire', 'mars']\ncost = 1");
        assert!(with_techs(&unknown).is_err());
    }

    #[test]
    fn a_nations_tech_requires_only_shared_techs() {
        let own = tech("a", "nation = 'air'\ncost = 1\nprereqs = ['fishing']");
        let src = own + &tech("b", "nations = ['air', 'fire']\ncost = 1\nprereqs = ['a']");
        assert_err(with_techs(&src), "only require shared");
        let air = tech("b", "nations = ['air', 'fire']\ncost = 1\nprereqs = ['orchards']");
        assert_err(with_techs(&air), "only require shared");
        let shared = tech("b", "nations = ['air', 'fire']\ncost = 1\nprereqs = ['fishing']");
        assert!(with_techs(&shared).is_ok());
    }

    #[test]
    fn no_tech_requires_a_nations_tech() {
        let base = tech("a", "nations = ['earth', 'fire']\ncost = 1");
        for extra in ["", "nation = 'earth'\n"] {
            let src = base.clone() + &tech("b", &format!("{extra}cost = 1\nprereqs = ['a']"));
            assert_err(with_techs(&src), "`nations` tech");
        }
    }

    #[test]
    fn a_nations_tech_is_refused_to_an_unlisted_nation() {
        let src = tech("a", "nations = ['earth', 'fire']\ncost = 1");
        let defs = with_techs(&src).unwrap();
        let a = defs.tech_id("a").unwrap();
        for n in Nation::ALL {
            let r =
                super::Research::new(n, &defs).set_target(a, n, &super::Facts::default(), &defs);
            let listed = matches!(n, Nation::Earth | Nation::Fire);
            assert_eq!(r.is_ok(), listed, "{n:?}");
            if !listed {
                assert_eq!(r, Err(super::ResearchError::WrongNation));
            }
        }
    }

    #[test]
    fn zero_cost_is_rejected() {
        assert_err(with_techs(&tech("a", "cost = 0")), "cost must be > 0");
    }

    #[test]
    fn effective_modifiers_ignore_the_order_techs_are_listed_in() {
        use super::{effective_modifiers, modifier_breakdown};
        let defs = Defs::bundled();
        let id = |s: &str| defs.tech_id(s).unwrap();
        // Three techs that all multiply `construction`.
        let known = ["carpentry", "masonry", "earthen_walls"].map(id);
        let bits = |k: &[TechId]| {
            let m = effective_modifiers(Nation::Earth, Nation::Earth, k.iter().copied(), &defs);
            m.construction.to_bits()
        };
        let want = bits(&known);
        let mut k = known;
        for _ in 0..known.len() {
            k.rotate_left(1);
            assert_eq!(bits(&k), want);
            k.reverse();
            assert_eq!(bits(&k), want);
        }
        // The breakdown multiplies out (left to right) to the effective value.
        let parts = modifier_breakdown("construction", Nation::Earth, Nation::Earth, known, &defs);
        let names: Vec<_> = parts.iter().map(|p| p.0).collect();
        assert_eq!(names, ["Earth Kingdom", "Carpentry", "Masonry", "Earthen Walls"]);
        assert_eq!(parts.iter().fold(1.0f32, |acc, p| acc * p.1).to_bits(), want);
    }

    #[test]
    fn bad_multipliers_are_rejected() {
        for m in ["0.0", "-1.0", "4.01", "inf", "nan"] {
            let src =
                tech("a", &format!("cost = 1\n[tech.unlocks]\nmodifiers = {{ heating = {m} }}"));
            assert_err(with_techs(&src), "multiplier heating");
        }
        let ok = tech("a", "cost = 1\n[tech.unlocks]\nmodifiers = { heating = 4.0, study = 0.5 }");
        assert!(with_techs(&ok).is_ok());
    }

    #[test]
    fn unknown_modifier_name_is_rejected() {
        let src = tech("a", "cost = 1\n[tech.unlocks]\nmodifiers = { contstruction = 1.2 }");
        assert_err(with_techs(&src), "contstruction");
    }

    #[test]
    fn unknown_tech_fields_are_rejected() {
        assert_err(with_techs(&tech("a", "cost = 1\ncots = 2")), "cots");
    }

    #[test]
    fn bad_settings_are_rejected() {
        let src = RESEARCH
            .replace("passive_knowledge_per_minute = 3.0", "passive_knowledge_per_minute = -1.0");
        assert_ne!(src, RESEARCH);
        assert_err(load(&src, NATIONS), "passive_knowledge_per_minute");
    }

    fn with_air_start(ids: &str) -> Result<Defs, DefsError> {
        let nations =
            NATIONS.replace("starting_techs = [\"orchards\"]", &format!("starting_techs = {ids}"));
        assert_ne!(nations, NATIONS);
        let extra = tech("gliders", "nation = 'air'\ncost = 1\nprereqs = ['orchards']")
            + &tech("forging", "nation = 'fire'\ncost = 1");
        load(&format!("{SETTINGS}{BASICS}{extra}"), &nations)
    }

    #[test]
    fn starting_techs_may_be_shared_or_own() {
        let defs = with_air_start("['orchards', 'gliders', 'fishing']").unwrap();
        assert_eq!(defs.nation(Nation::Air).starting_techs.len(), 3);
    }

    #[test]
    fn starting_tech_of_another_nation_is_rejected() {
        assert_err(with_air_start("['orchards', 'forging']"), "belongs to fire");
    }

    #[test]
    fn starting_techs_must_be_closed_under_prereqs() {
        assert_err(with_air_start("['gliders']"), "must also be a starting tech");
    }

    #[test]
    fn unknown_starting_tech_is_rejected() {
        assert_err(with_air_start("['levitation']"), "levitation");
    }

    #[test]
    fn features_are_a_closed_list_with_one_tech_each() {
        let with = |extra: &str| {
            let mut files = crate::defs::BUNDLED_FILES;
            let research = format!(
                "{}\n[[tech]]\nid = \"t\"\nname = \"T\"\ndescription = \"\"\ncost = 10\n\
                 [tech.unlocks]\n{extra}\n",
                files[3]
            );
            files[3] = &research;
            Defs::from_files(files).map(|_| ())
        };
        assert!(with("features = [\"weather\"]").is_err(), "unknown name");
        let e = with("features = [\"almanac\"]").unwrap_err().0;
        assert!(e.contains("already unlocked by \"calendar\""), "{e}");
        let defs = Defs::bundled();
        let calendar = defs.tech_id("calendar").unwrap();
        assert_eq!(defs.feature_tech(super::Feature::Almanac), Some(calendar));
        assert!(!defs.tech(calendar).core, "an optional horizons tech");
    }

    // Research conditions (`requires`, docs/design/horizons-phase-3.md).

    use super::{Condition, Facts, Research, ResearchError};

    /// The bundled files plus one extra tech, `gated`, with `extra` as its keys.
    fn with_gated(extra: &str) -> Result<Defs, DefsError> {
        let mut files = crate::defs::BUNDLED_FILES;
        let research = format!(
            "{}\n[[tech]]\nid = \"gated\"\nname = \"Gated\"\ndescription = \"\"\ncost = 10\n{extra}\n",
            files[3]
        );
        files[3] = &research;
        Defs::from_files(files)
    }

    const BOTH: &str = "requires = { scrolls_read = 3, chapter = \"known_on_the_road\" }";

    #[test]
    fn requires_takes_either_key_or_both() {
        let none = with_gated("").unwrap();
        assert!(none.tech(none.tech_id("gated").unwrap()).requires.is_empty());
        for (extra, scrolls, chapter) in [
            ("requires = { scrolls_read = 3 }", Some(3), None),
            ("requires = { scrolls_read = 1 }", Some(1), None),
            ("requires = { chapter = \"known_on_the_road\" }", None, Some("known_on_the_road")),
            (BOTH, Some(3), Some("known_on_the_road")),
            ("requires = { scrolls_read = 20 }", Some(20), None),
        ] {
            let defs = with_gated(extra).unwrap();
            let r = &defs.tech(defs.tech_id("gated").unwrap()).requires;
            assert_eq!((r.scrolls_read, r.chapter.as_deref()), (scrolls, chapter), "{extra}");
        }
    }

    #[test]
    fn requires_is_checked_strictly() {
        for bad in ["0", "21", "1000"] {
            let e = with_gated(&format!("requires = {{ scrolls_read = {bad} }}")).unwrap_err();
            assert!(e.0.contains("scrolls_read") && e.0.contains("1 to 20"), "{bad}: {e}");
        }
        let e = with_gated("requires = { scrolls_read = -1 }").unwrap_err();
        assert!(e.0.contains("scrolls_read"), "{e}");
        let e = with_gated("requires = { chapter = \"nowhere\" }").unwrap_err();
        assert!(e.0.contains("gated") && e.0.contains("unknown chapter \"nowhere\""), "{e}");
        // `winters_survived` is the one key the spec lists that no tech asks for (phase 6).
        let e = with_gated("requires = { winters_survived = 5 }").unwrap_err();
        assert!(e.0.contains("winters_survived"), "an unknown key fails to load: {e}");
    }

    // Phase 6's keys (docs/design/horizons-phase-6.md, "Conditions: the rest of `requires`").

    #[test]
    fn the_phase_six_keys_load_and_are_range_checked() {
        let all = "requires = { residents = { earth = 3, water = 50 }, masters = 20, \
                   masters_of = ['earth', 'water'], population = 200 }";
        let defs = with_gated(all).unwrap();
        let r = &defs.tech(defs.tech_id("gated").unwrap()).requires;
        assert_eq!((r.population, r.masters), (Some(200), Some(20)));
        assert_eq!(r.masters_of.as_deref(), Some(&[Nation::Earth, Nation::Water][..]));
        assert_eq!(r.residents.get(&Nation::Water), Some(&50));
        assert!(!r.is_empty());
        for (bad, needle) in [
            ("population = 0", "requires.population = 0 must be 1 to 200"),
            ("population = 201", "requires.population = 201 must be 1 to 200"),
            ("masters = 0", "requires.masters = 0 must be 1 to 20"),
            ("masters = 21", "requires.masters = 21 must be 1 to 20"),
            ("residents = { fire = 0 }", "requires.residents.fire = 0 must be 1 to 50"),
            ("residents = { fire = 51 }", "requires.residents.fire = 51 must be 1 to 50"),
            ("residents = { mars = 3 }", "mars"),
            ("masters_of = ['fire']", "masters_of needs requires.masters"),
            ("masters = 1, masters_of = []", "1 to 4 nations"),
            ("masters = 1, masters_of = ['fire', 'fire']", "lists fire twice"),
            ("masters = 1, masters_of = ['mars']", "mars"),
            ("population = -1", "population"),
        ] {
            let e = with_gated(&format!("requires = {{ {bad} }}")).unwrap_err();
            assert!(e.0.contains(needle), "{bad}: {e}");
        }
        // Each key alone is fine, and a core tech may carry none of the new ones.
        for ok in ["population = 1", "masters = 1", "residents = { air = 1 }"] {
            with_gated(&format!("requires = {{ {ok} }}")).unwrap();
            let e = with_gated(&format!("core = true\nrequires = {{ {ok} }}")).unwrap_err();
            assert!(e.0.contains("a core tech can't have"), "{ok}: {e}");
        }
        // Phase 3's two keys stay allowed on a core tech.
        with_gated("core = true\nrequires = { scrolls_read = 3 }").unwrap();
    }

    fn unmet(requires: &str, facts: &Facts<'_>) -> Vec<String> {
        let defs = with_gated(requires).unwrap();
        let r = &defs.tech(defs.tech_id("gated").unwrap()).requires;
        r.unmet(facts, &defs).iter().map(ToString::to_string).collect()
    }

    #[test]
    fn the_new_conditions_read_as_the_design_words_them() {
        let none = Facts::default();
        assert_eq!(unmet("requires = { population = 24 }", &none), ["24 people"]);
        assert_eq!(unmet("requires = { population = 1 }", &none), ["1 person"]);
        let fire_air = "requires = { masters = 1, masters_of = ['fire', 'air'] }";
        assert_eq!(unmet(fire_air, &none), ["a Fire or Air master"]);
        assert_eq!(unmet("requires = { masters = 2 }", &none), ["2 masters"]);
        assert_eq!(unmet("requires = { masters = 1 }", &none), ["a master"]);
        let three = "requires = { masters = 2, masters_of = ['fire', 'air', 'water'] }";
        assert_eq!(unmet(three, &none), ["2 Fire, Air or Water masters"]);
        let earth3 = "requires = { residents = { earth = 3 } }";
        let two_live = Facts { residents: [0, 0, 2, 0], ..Facts::default() };
        assert_eq!(unmet(earth3, &two_live), ["3 Earth residents (2 live here)"]);
        let one_lives = Facts { residents: [0, 0, 1, 0], ..Facts::default() };
        assert_eq!(unmet(earth3, &one_lives), ["3 Earth residents (1 lives here)"]);
        assert_eq!(unmet(earth3, &none), ["3 Earth residents (0 live here)"]);
        // The error a queueing refusal shows.
        let c = Condition::Masters { count: 1, of: vec![Nation::Fire, Nation::Air] };
        assert_eq!(ResearchError::NotYet(c).to_string(), "needs a Fire or Air master");
    }

    #[test]
    fn the_new_conditions_are_met_by_the_right_counts() {
        let req = "requires = { population = 24, masters = 1, masters_of = ['fire', 'air'], \
                   residents = { fire = 3, air = 3 } }";
        let ok = Facts {
            population: 24,
            masters: [0, 0, 5, 1],
            residents: [3, 0, 0, 3],
            ..Facts::default()
        };
        assert!(unmet(req, &ok).is_empty());
        // Each key fails alone, and the list is in the fixed order.
        assert_eq!(unmet(req, &Facts { population: 23, ..ok.clone() }), ["24 people"]);
        let earth_master = Facts { masters: [0, 0, 5, 0], ..ok.clone() };
        assert_eq!(unmet(req, &earth_master), ["a Fire or Air master"]);
        let few = Facts { residents: [2, 0, 0, 2], ..ok.clone() };
        assert_eq!(
            unmet(req, &few),
            ["3 Air residents (2 live here)", "3 Fire residents (2 live here)"]
        );
        // `masters` without `masters_of` counts every nation's.
        let any = "requires = { masters = 2 }";
        assert!(unmet(any, &Facts { masters: [1, 0, 0, 1], ..Facts::default() }).is_empty());
        assert!(!unmet(any, &Facts { masters: [1, 0, 0, 0], ..Facts::default() }).is_empty());
    }

    #[test]
    fn a_refused_target_names_the_new_conditions_and_the_queue_is_left_alone() {
        let defs = with_gated("requires = { population = 24 }").unwrap();
        let gated = defs.tech_id("gated").unwrap();
        let mut r = Research::new(Nation::Fire, &defs);
        let e = r.set_target(gated, Nation::Fire, &Facts::default(), &defs).unwrap_err();
        assert_eq!(e, ResearchError::NotYet(Condition::Population(24)));
        assert_eq!(e.to_string(), "needs 24 people");
        assert!(r.queue().is_empty());
        r.set_target(gated, Nation::Fire, &Facts { population: 24, ..Facts::default() }, &defs)
            .unwrap();
        assert_eq!(r.queue(), [gated]);
    }

    #[test]
    fn completion_needs_knowledge_the_bill_and_the_conditions_all_at_once() {
        let defs = with_gated("requires = { residents = { fire = 3 } }").unwrap();
        let gated = defs.tech_id("gated").unwrap();
        let (three, two) = (
            Facts { residents: [0, 0, 0, 3], ..Facts::default() },
            Facts { residents: [0, 0, 0, 2], ..Facts::default() },
        );
        let mut r = Research::new(Nation::Fire, &defs);
        r.set_target(gated, Nation::Fire, &three, &defs).unwrap();
        // Knowledge short: not waiting on the condition yet, whatever the facts say.
        assert_eq!(r.waiting_on(&two, &defs, 1.0, Nation::Fire), None);
        assert!(r.tick_with(1, &defs, 1.0, Nation::Fire, &three).is_empty());
        r.bank_for_test(10_000);
        // Knowledge in, condition fallen: it waits at the front, keeping what it has.
        assert!(r.tick_with(2, &defs, 1.0, Nation::Fire, &two).is_empty());
        assert_eq!((r.queue(), r.pool_millis()), (&[gated][..], 10_000));
        assert_eq!(
            r.waiting_on(&two, &defs, 1.0, Nation::Fire).unwrap().to_string(),
            "3 Fire residents (2 live here)"
        );
        assert_eq!(r.waiting_on(&three, &defs, 1.0, Nation::Fire), None);
        // A newcomer: it finishes on the next tick, and stays known whatever happens after.
        let done = r.tick_with(3, &defs, 1.0, Nation::Fire, &three);
        assert_eq!(done.iter().map(|c| (c.tech, c.tick)).collect::<Vec<_>>(), [(gated, 3)]);
        assert_eq!(r.pool_millis(), 0, "the cost was paid");
        assert!(r.tick_with(4, &defs, 1.0, Nation::Fire, &Facts::default()).is_empty());
        assert!(r.is_known(gated));
    }

    #[test]
    fn only_the_front_tech_is_rechecked_and_a_tech_with_no_requires_never_waits() {
        let src = tech("front", "cost = 1\nrequires = { population = 5 }")
            + &tech("back", "cost = 1\nprereqs = ['front']\nrequires = { population = 9 }")
            + &tech("free", "cost = 1");
        let defs = with_techs(&src).unwrap();
        let (front, back, free) = (
            defs.tech_id("front").unwrap(),
            defs.tech_id("back").unwrap(),
            defs.tech_id("free").unwrap(),
        );
        let mut r = Research::new(Nation::Fire, &defs);
        let nine = Facts { population: 9, ..Facts::default() };
        r.set_target(back, Nation::Fire, &nine, &defs).unwrap();
        r.bank_for_test(1_000);
        // `front` completes at 5. `back` is checked only once it is at the front, and waits.
        let five = Facts { population: 5, ..Facts::default() };
        let done = r.tick_with(1, &defs, 1.0, Nation::Fire, &five);
        assert_eq!(done.iter().map(|c| c.tech).collect::<Vec<_>>(), [front]);
        assert_eq!(r.queue(), [back]);
        r.bank_for_test(1_000);
        assert_eq!(r.waiting_on(&five, &defs, 1.0, Nation::Fire), Some(Condition::Population(9)));
        assert!(r.tick_with(2, &defs, 1.0, Nation::Fire, &five).is_empty());
        assert_eq!(r.tick_with(3, &defs, 1.0, Nation::Fire, &nine).len(), 1);
        // Nothing ever waits without `requires`.
        let mut r = Research::new(Nation::Fire, &defs);
        r.set_target(free, Nation::Fire, &Facts::default(), &defs).unwrap();
        r.bank_for_test(1_000);
        assert_eq!(r.waiting_on(&Facts::default(), &defs, 1.0, Nation::Fire), None);
        assert_eq!(r.tick_with(1, &defs, 1.0, Nation::Fire, &Facts::default()).len(), 1);
    }

    #[test]
    fn a_refused_target_leaves_the_queue_alone_and_names_the_condition() {
        let defs = with_gated(BOTH).unwrap();
        let gated = defs.tech_id("gated").unwrap();
        let mut r = Research::new(Nation::Fire, &defs);
        let shelter = defs.tech_id("shelter").unwrap();
        r.set_target(shelter, Nation::Fire, &Facts::default(), &defs).unwrap();
        let queue = r.queue().to_vec();

        let refused = r.set_target(gated, Nation::Fire, &Facts::default(), &defs);
        assert_eq!(refused, Err(ResearchError::NotYet(Condition::ScrollsRead(3))));
        assert_eq!(refused.unwrap_err().to_string(), "needs 3 scrolls read");
        assert_eq!(r.queue(), queue, "a refusal changes nothing");

        // The scrolls alone aren't enough, and then the error names the chapter.
        let scrolls = Facts { scrolls_read: 3, ..Facts::default() };
        let refused = r.set_target(gated, Nation::Fire, &scrolls, &defs).unwrap_err();
        assert_eq!(refused.to_string(), "needs Known on the road");
        assert_eq!(r.queue(), queue);
        let near =
            Facts { scrolls_read: 2, chapters_met: vec!["known_on_the_road"], ..Facts::default() };
        let refused = r.set_target(gated, Nation::Fire, &near, &defs).unwrap_err();
        assert_eq!(refused.to_string(), "needs 3 scrolls read");
    }

    #[test]
    fn a_target_is_accepted_once_its_conditions_are_met() {
        let defs = with_gated(BOTH).unwrap();
        let gated = defs.tech_id("gated").unwrap();
        let mut r = Research::new(Nation::Fire, &defs);
        let met =
            Facts { scrolls_read: 3, chapters_met: vec!["known_on_the_road"], ..Facts::default() };
        r.set_target(gated, Nation::Fire, &met, &defs).unwrap();
        assert_eq!(r.queue(), [gated]);
        // More than enough counts too.
        let lots = Facts { scrolls_read: 9, ..met };
        r.set_target(gated, Nation::Fire, &lots, &defs).unwrap();
    }

    #[test]
    fn a_gated_prereq_refuses_the_techs_that_need_it() {
        let src = tech("gate", "cost = 1\nrequires = { scrolls_read = 1 }")
            + &tech("after", "cost = 1\nprereqs = ['gate']");
        let defs = with_techs(&src).unwrap();
        let after = defs.tech_id("after").unwrap();
        let mut r = Research::new(Nation::Fire, &defs);
        let e = r.set_target(after, Nation::Fire, &Facts::default(), &defs).unwrap_err();
        assert_eq!(e.to_string(), "needs 1 scroll read");
        let one = Facts { scrolls_read: 1, ..Facts::default() };
        r.set_target(after, Nation::Fire, &one, &defs).unwrap();
        assert_eq!(r.queue().len(), 2);
    }

    #[test]
    fn a_known_gated_tech_no_longer_blocks_its_dependants() {
        let src = tech("gate", "cost = 1\nrequires = { scrolls_read = 1 }")
            + &tech("after", "cost = 1\nprereqs = ['gate']");
        let defs = with_techs(&src).unwrap();
        let (gate, after) = (defs.tech_id("gate").unwrap(), defs.tech_id("after").unwrap());
        let mut r = Research::new(Nation::Fire, &defs);
        r.grant(gate);
        r.set_target(after, Nation::Fire, &Facts::default(), &defs).unwrap();
        assert_eq!(r.queue(), [after]);
    }

    // Schools (docs/design/horizons-phase-4.md, "Shared sim work, 1. Schools").

    /// The bundled research file without Fire's own school (#724, #725), which these tests
    /// stand in for with their own: it is the file's last block.
    fn without_fire_school(research: &str) -> &str {
        let start = research.find("# Fire's \"What is fire for?\"").expect("Fire's school block");
        assert!(!research[start..].contains("[[school]]\nid = \"water"), "Fire's block moved");
        &research[..start]
    }

    /// The bundled files, less Fire's school, plus `extra` appended to the research file.
    fn with_research(extra: &str) -> Result<Defs, DefsError> {
        let mut files = crate::defs::BUNDLED_FILES;
        let research = format!("{}\n{extra}\n", without_fire_school(files[3]));
        files[3] = &research;
        // The cut drops `cloudbending` with the blocks after Fire's school, and Call Rain with it.
        files[6] = bending();
        Defs::from_files(files)
    }

    fn school_tech(id: &str, nation: &str, school: &str, extra: &str) -> String {
        format!(
            "[[tech]]\nid = \"{id}\"\nname = \"{id}\"\ndescription = \"\"\nnation = \"{nation}\"\n\
             cost = 1000\nprereqs = [\"forging\"]\nschool = \"{school}\"\n{extra}\n"
        )
    }

    const FIRE_SCHOOL: &str =
        "[[school]]\nid = \"fire_purpose\"\nnation = \"fire\"\nquestion = \"What is fire for?\"\n";

    /// A valid fire school, `sun` and `works`, plus `extra`.
    fn fire_fork(extra: &str) -> Result<Defs, DefsError> {
        with_research(&format!(
            "{FIRE_SCHOOL}{}{}{extra}",
            school_tech("sun", "fire", "fire_purpose", ""),
            school_tech("works", "fire", "fire_purpose", "")
        ))
    }

    #[test]
    fn a_school_loads_with_its_two_techs() {
        let defs = fire_fork("").unwrap();
        let (sun, works) = (defs.tech_id("sun").unwrap(), defs.tech_id("works").unwrap());
        let school = defs.tech(sun).school.unwrap();
        assert_eq!(defs.school(school).question, "What is fire for?");
        assert_eq!(defs.tech(works).school, Some(school));
        assert_eq!(defs.school_mates(sun).collect::<Vec<_>>(), [works]);
        assert_eq!(defs.school_mates(works).collect::<Vec<_>>(), [sun]);
        assert_eq!(defs.school_techs(Nation::Fire), [sun, works]);
        let forging = defs.tech_id("forging").unwrap();
        assert_eq!(defs.school_mates(forging).count(), 0);
    }

    #[test]
    fn school_validation_errors() {
        let one = |extra: &str| {
            with_research(&format!(
                "{FIRE_SCHOOL}{}{extra}",
                school_tech("sun", "fire", "fire_purpose", "")
            ))
        };
        assert_err(one(""), "has 1 techs");
        assert_err(
            fire_fork(&school_tech("third", "fire", "fire_purpose", "")),
            "has 3 techs, and a school has exactly 2",
        );
        assert_err(with_research(FIRE_SCHOOL), "no tech names it");
        assert_err(one(&school_tech("x", "fire", "nowhere", "")), "unknown school \"nowhere\"");
        // A tech of another nation, or a shared one, in fire's school.
        let water = "[[tech]]\nid = \"w\"\nname = \"w\"\ndescription = \"\"\nnation = \"water\"\n\
                     cost = 1000\nschool = \"fire_purpose\"\n";
        assert_err(one(water), "school \"fire_purpose\" is fire's, and this is a water tech");
        let shared = "[[tech]]\nid = \"s\"\nname = \"s\"\ndescription = \"\"\ncost = 1000\n\
                      school = \"fire_purpose\"\n";
        assert_err(one(shared), "this is a shared tech");
        assert_err(
            one(&school_tech("core_one", "fire", "fire_purpose", "core = true")),
            "a school tech can't be `core`",
        );
        let second = "[[school]]\nid = \"again\"\nnation = \"fire\"\nquestion = \"?\"\n";
        assert_err(fire_fork(second), "fire already has a school (fire_purpose)");
        let dup = "[[school]]\nid = \"fire_purpose\"\nnation = \"air\"\nquestion = \"?\"\n";
        assert_err(fire_fork(dup), "school fire_purpose: duplicate id");
        let needs_sun = "[[tech]]\nid = \"after\"\nname = \"a\"\ndescription = \"\"\n\
                         nation = \"fire\"\ncost = 10\nprereqs = [\"sun\"]\n";
        assert_err(
            fire_fork(needs_sun),
            "\"sun\" is a school tech, which no other tech can require",
        );
        let unknown = "[[school]]\nid = \"x\"\nnation = \"air\"\nquestion = \"?\"\ncolour = 1\n";
        assert_err(fire_fork(unknown), "colour");
    }

    #[test]
    fn no_nation_starts_with_a_school_tech() {
        let mut files = crate::defs::BUNDLED_FILES;
        let research = format!(
            "{}\n{FIRE_SCHOOL}{}{}",
            without_fire_school(files[3]),
            school_tech("sun", "fire", "fire_purpose", "").replace("prereqs = [\"forging\"]\n", ""),
            school_tech("works", "fire", "fire_purpose", "")
        );
        files[3] = &research;
        files[6] = bending();
        let nations = files[2].replacen(
            "starting_techs = [\"fire_making\"]",
            "starting_techs = [\"fire_making\", \"sun\"]",
            1,
        );
        assert_ne!(nations, files[2], "the fixture found fire's starting techs");
        files[2] = &nations;
        assert_err(
            Defs::from_files(files),
            "\"sun\" is a school tech, which no nation starts with",
        );
    }

    #[test]
    fn learning_one_option_closes_the_other_and_switching_is_free_until_then() {
        let defs = fire_fork("").unwrap();
        let (sun, works) = (defs.tech_id("sun").unwrap(), defs.tech_id("works").unwrap());
        let facts = Facts::default();
        let mut r = Research::new(Nation::Fire, &defs);
        assert_eq!(r.closed_by(sun, &defs), None);
        r.set_target(sun, Nation::Fire, &facts, &defs).unwrap();
        // Queuing closes nothing: the player may switch.
        assert_eq!(r.closed_by(works, &defs), None);
        r.set_target(works, Nation::Fire, &facts, &defs).unwrap();
        assert_eq!(r.queue().last(), Some(&works));
        r.set_target(sun, Nation::Fire, &facts, &defs).unwrap();
        r.grant(sun);
        assert_eq!(r.closed_by(works, &defs), Some(sun));
        assert_eq!(r.closed_by(sun, &defs), None, "a known tech isn't closed");
        let queue = r.queue().to_vec();
        let e = r.set_target(works, Nation::Fire, &facts, &defs).unwrap_err();
        assert_eq!(e, ResearchError::Closed { chosen: sun });
        assert_eq!(e.to_string(), "the other path of this school was chosen");
        assert_eq!(r.queue(), queue, "a refusal leaves the queue alone");
    }

    /// #890 option A (#1024): the three schools that billed ancient scrolls, which the opening
    /// paid on 1 to 3 seeds of 32, bill scroll copies from the Archive, a production chain.
    #[test]
    fn the_three_scroll_schools_bill_scroll_copies() {
        let defs = Defs::bundled();
        let copy = defs.item_id("scroll_copy").unwrap();
        for id in ["sun_warriors", "southern_ways", "nomad_way"] {
            let tech = defs.tech(defs.tech_id(id).unwrap());
            let bill: Vec<_> = tech.cost_items.iter().map(|s| (s.item, s.count)).collect();
            assert_eq!(bill, [(copy, 3)], "{id}");
        }
    }
}

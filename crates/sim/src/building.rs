//! Buildings: constructible structures (`data/buildings.toml`, issue #64), each covering a
//! rectangle of tiles (`BuildingDef::footprint`, #207; docs/design/buildings.md).
//!
//! A `BuildingDef` just says what a building costs, how long it takes to build and whether units
//! may walk onto it once it's finished; everything about *designating* one, hauling its cost to
//! the site and the work that finishes it lives in `world/build.rs`. What a finished building
//! *does* is data on its def too:
//!
//! - `seats > 0` makes it a study hall: the moment one finishes construction `world/study.rs`
//!   opens that many `JobKind::Study` jobs on it (issue #21).
//! - `bed` makes it somewhere to sleep: a tired unit walks to the nearest free one and regains
//!   energy faster there (`world/work.rs`, issue #58). 1x1 only unless it also has a `capacity`
//!   (#227), in which case that many units sleep inside it at once, through the door, the same
//!   way a study hall's seats work.
//! - `track` makes it a track (rail, #135; the Paved Road, docs/design/horizons-phase-1.md): a
//!   straight step between two tiles of the same track building is faster. The speed is data on
//!   the def; the tile carries the track's index (`TileBuilding::track`) so pathfinding never
//!   has to consult the defs (see `path.rs`, `MoveRules::with_tracks`).
//! - `heat` makes it a permanent heat source (`world/heat.rs`, issue #58): meals eaten within
//!   its radius are cooked, and sleep within it is better. It is the same `HeatSource` Fire's
//!   Hearthflame lights for a while, so the cooking and warm-sleep code is shared.
//!
//! - `orchard` makes it a grove-keeper (issue #142): it plants and tends renewable trees around
//!   itself (`world/orchard.rs`). Every number is on `OrchardDef`.
//!
//! - `farm` makes it a farm plot (issue #198): empty until a `JobKind::Sow` job plants it, then
//!   it grows `grow_seconds` (scaled by `World::crop_growth_rate`, the hook irrigation channels
//!   and terraces scale) before a `JobKind::Reap` job gathers its crop and it's empty again. The
//!   rules are in `world/farm.rs`; every number is on `FarmDef`.
//!
//! - `irrigation` makes it irrigate (issue #126, Water's channel; #372, Earth's terrace): farm
//!   plots within its `radius` grow `growth_boost` times as fast, the same way an orchard tends
//!   trees nearby. Every number is on `IrrigationDef`; the lookup is `World::irrigation_rate` in
//!   `world/farm.rs`.
//!
//! - `healing` makes it somewhere hurt settlers rest (issue #375, Water's Healing Hut): a unit
//!   whose health is below `seek_below` and whose needs are all comfortable walks to the nearest
//!   one with room and heals `regen_per_minute` times `modifier`, if named, until health reaches
//!   `stop_at` or a need pre-empts it (`world/work.rs`'s `Task::Healing`). Needs a `capacity`,
//!   the door it heals through, the same way a study hall's seats do. Every number is on
//!   `HealingDef`.
//!
//! - `endeavor` marks the end game's great work (the Harmony Gate, #236): it is never designated
//!   from the build picker. The Endeavor screen places it (`Command::BeginEndeavor`) and its
//!   stages in `data/endeavor.toml` carry its cost and work instead (`world/gate.rs`).
//!
//! - `beside` (issue #373) restricts *where* a building may go, on top of the usual per-tile
//!   checks: at least one tile of its footprint's ring (`Footprint::ring`) must be one of the
//!   named terrains, or `World::check_build` refuses it (`world/build.rs`'s `Blocker::Beside`),
//!   for buildings that work a vein from inside the rock (Earth's Mine Shaft and Deep Mine) or
//!   need open water alongside (a future Water building).
//!
//! - `power` makes a finished building a power source (issue #428, docs/design/late-tree.md):
//!   work inside any `uses_power` building within its reach runs faster. `PowerDef::radius` is
//!   scaled by the nation's `power_generation` modifier, the way `HeatDef::radius` is by
//!   `heating`; `World::power_at` (`world/power.rs`) is the lookup, and two sources in reach of
//!   one consumer don't stack. `uses_power = true` marks the consumer side: today the Workshop,
//!   the Forge, the Brick Kiln, the Smelter, the Mine Shaft, the Deep Mine and the study hall.
//!   Which buildings are sources is data, not this file's business (#255, #204, #200).
//!
//! - `outpost` makes it a far outpost (the Waystation, docs/design/horizons-phase-2.md,
//!   `world/outpost.rs`): a pantry of food at its door, kept stocked by a `Refuel` haul, a
//!   barrel to drink from, and a placement rule that it stand `far_from_stores` tiles from any
//!   stockpile. Beds and the door come from `bed` and `capacity`.
//!
//! - `chart` makes a finished building the Map Room (issue #402, docs/design/cartography.md):
//!   its `seats` become `JobKind::Chart` jobs instead of Study ones (`world/chart.rs`). A
//!   settler holding one slowly uncovers the nearest lost ruin the settlement hasn't found yet,
//!   among `finds` (buried resources, the same ids `Effect::Reveal` uses) within `range` tiles
//!   (Chebyshev) of the room, after `minutes` of seated work at a `study` modifier of 1.0.
//!
//! Which tech must be known before a building may be designated is `Unlocks::buildings` in
//! `data/research.toml`, resolved here into `BuildingDef::unlocked_by` (issue #22). A building no
//! tech names is available from the start.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

use crate::defs::{DefsError, ResourceDef, ResourceId, Terrain};
use crate::jobs::{ItemDef, ItemId};
use crate::nation::{Modifiers, Nation};
use crate::needs::NeedsSettings;
use crate::path::{DIAGONAL, STRAIGHT};
use crate::research::{MAX_MULTIPLIER, TechDef, TechId};

// `Deserialize` is `save::ids`' remapping impl (#602).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub struct BuildingId(pub u16);

/// A finished building's stable identity (`World::buildings`, docs/design/buildings-as-records.md,
/// #604): handed out from a counter in the order buildings finish, and never reused. A plain
/// integer, not a content id, so a save needs no remap for it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct BuildingKey(pub u32);

impl BuildingKey {
    /// The key of a throwaway wall on a cloned map (`TileBuilding::wall`), which names no record.
    pub const NONE: BuildingKey = BuildingKey(u32::MAX);
}

/// What a tile knows about the finished building on it (`Tile::building`): which record it
/// belongs to, and the two things pathfinding (`path.rs`, `flood.rs`) needs without consulting
/// the defs or the record. Everything else (the building's id, its footprint, its state) is on
/// the record (`World::buildings`). The fields are private so that only `World::put_building`
/// stands a building on the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TileBuilding {
    key: BuildingKey,
    /// Whether units may walk onto this tile now that the building stands on it.
    passable: bool,
    /// Which track this tile is (`TrackDef::index`), 0 for none. Not saved: `World::load`
    /// re-stamps it from today's defs (`World::reindex_buildings`), so a save from before the
    /// track rule (which wrote a `rail` flag here) loads the same way.
    #[serde(skip)]
    track: u8,
}

impl TileBuilding {
    pub(crate) fn new(key: BuildingKey, passable: bool, track: u8) -> Self {
        Self { key, passable, track }
    }

    /// A wall with no record behind it, for a throwaway copy of the map that only ever goes to
    /// a flood (`World::would_strand`), or for a pathfinding test.
    pub(crate) fn wall(passable: bool) -> Self {
        Self::new(BuildingKey::NONE, passable, 0)
    }

    /// The record this tile belongs to.
    pub fn key(&self) -> BuildingKey {
        self.key
    }

    /// Whether units may walk onto this tile.
    pub fn passable(&self) -> bool {
        self.passable
    }

    /// Which track this tile is (`TrackDef::index`), 0 for none.
    pub fn track(&self) -> u8 {
        self.track
    }

    /// Sets the track index, for `World::reindex_buildings` after a load.
    pub(crate) fn set_track(&mut self, track: u8) {
        self.track = track;
    }
}

/// The size of a building or site with no footprint in the data.
pub const ONE_BY_ONE: [u8; 2] = [1, 1];

pub(crate) fn one_by_one() -> [u8; 2] {
    ONE_BY_ONE
}

pub(crate) fn is_one_by_one(size: &[u8; 2]) -> bool {
    *size == ONE_BY_ONE
}

/// A building units sleep in (`[building.bed]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BedDef {
    /// Energy regained asleep here, times the base rate (at least 1.0). Stacks with warmth.
    pub sleep_bonus: f32,
    /// A tired unit walks to a free bed within this many path tiles; further than that, it
    /// sleeps where it is.
    pub seek_tiles: u32,
}

/// A building that keeps a fire (`[building.heat]`). Unlike Hearthflame it never goes out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeatDef {
    /// Tiles around it, Chebyshev, that count as near it at a `heating` modifier of 1.0. The
    /// nation's `heating` modifier scales it (`HeatDef::radius_for`).
    pub radius: u32,
    /// Energy regained asleep nearby, times the base rate (at least 1.0).
    pub sleep_bonus: f32,
    /// A unit about to sleep walks to the warmth if it is within this many path tiles.
    pub seek_tiles: u32,
}

impl HeatDef {
    /// The radius at a nation's `heating` modifier: rounded, and never less than 1.
    pub fn radius_for(&self, heating: f32) -> u32 {
        ((self.radius as f32 * heating).round() as u32).max(1)
    }
}

/// A building that is a track (`[building.track]`): rail (#135), the Paved Road
/// (docs/design/horizons-phase-1.md). More than one building may be one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackDef {
    /// How many times faster than bare ground a unit goes from one tile of this track to the
    /// next one beside it (a straight step). More than 1.0.
    pub speed: f32,
    /// This track's index among the track buildings, from 1 in file order: what its tiles carry
    /// (`TileBuilding::track`), and one more than its place in `MoveRules`' track steps.
    pub index: u8,
    /// Consumers within this many tiles of a live run of this track are powered (#722, Metal
    /// Rail); `None` for a track that carries no power.
    pub power_reach: Option<u32>,
    /// Whether a diagonal step between two tiles of this track is sped up too (#1066: the Paved
    /// Road, so a road can run diagonally). Rail never runs that way.
    pub diagonal: bool,
}

impl TrackDef {
    /// The cost of that straight step in the units of `path.rs` (a plain straight step is
    /// `STRAIGHT`), rounded and never less than 1.
    pub fn step_cost(&self) -> u32 {
        ((STRAIGHT as f32 / self.speed).round() as u32).clamp(1, STRAIGHT)
    }

    /// The cost of a diagonal step between two tiles of this track, rounded, or 0 for a track
    /// that only runs straight (`diagonal` off). Never less than the straight step times
    /// `DIAGONAL / STRAIGHT`, rounded up, so the path search's octile estimate stays a lower
    /// bound.
    pub fn diagonal_cost(&self) -> u32 {
        if !self.diagonal {
            return 0;
        }
        let floor = (self.step_cost() * DIAGONAL).div_ceil(STRAIGHT);
        ((DIAGONAL as f32 / self.speed).round() as u32).clamp(floor, DIAGONAL)
    }
}

/// A building that plants and tends trees around itself (`[building.orchard]`, issue #142). The
/// rules are in `world/orchard.rs`; the design is in docs/design/research.md ("The orchard").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrchardDef {
    /// The resource it plants. Must be renewable (its harvest has a `regrow`), so a planted tree
    /// bears again after being picked.
    pub plants: ResourceId,
    /// How far from the building, Chebyshev, it plants and tends.
    pub radius: u32,
    /// How many trees it keeps going at once. It plants again only while it tends fewer.
    pub max_trees: u32,
    /// In-game seconds between plantings while it tends fewer than `max_trees`.
    pub plant_seconds: f32,
    /// In-game seconds from planting to the first fruit.
    pub grow_seconds: f32,
    /// How much faster than normal a resting tree of `plants` within `radius` regrows (at least
    /// 1.0), whoever planted it.
    pub tend_boost: f32,
    /// How far apart a new tree stands from any other resource, in tiles (Chebyshev): at least 1
    /// (touching is allowed) and at most `radius`. 2 leaves a walkable lane between trees.
    pub spacing: u32,
    /// Whether every tree it plants carries a standing harvest order (#81) from the start, so
    /// the fruit is picked and hauled without the player designating it each time.
    pub auto_pick: bool,
}

/// One item and the count of it a building costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostItem {
    pub item: ItemId,
    pub count: u32,
}

/// What a production building turns raw items into (`[building.recipe]`, issue #124): the
/// forge's smith job, a brick kiln, a smelter. `world/forge.rs` runs it: a unit holding the
/// building's craft job fetches `inputs` for one batch, a trip at a time, then works inside for
/// `work` seconds (scaled by `modifier`, if named) and the batch yields `output`, dropped near
/// the building for hauling, before the cycle starts again. Unlike a building's own `cost`, a
/// recipe never finishes: the building keeps making batches for as long as its inputs keep
/// coming, up to `stock_limit` (issue #350). `inputs` may be empty (issue #373): a source
/// recipe, like Earth's Mine Shaft cutting stone out of the rock it's built against. With
/// nothing to fetch, a crafter goes straight to working inside once a batch is free to start
/// (`World::next_craft_shortfall` finds no shortfall), so it still needs a worker and still
/// takes `work` seconds; `stock_limit` still idles it once enough output is stored.
#[derive(Debug, Clone, PartialEq)]
pub struct RecipeDef {
    /// What one batch consumes. May be empty (issue #373: a source recipe); no item named twice.
    pub inputs: Vec<CostItem>,
    /// What one batch yields.
    pub output: CostItem,
    /// In-game seconds of work once a batch's inputs are all in, at `modifier` 1.0.
    pub work: f32,
    /// Nation modifier (`Modifiers::get`) that scales the work speed, if any (the Fire production
    /// buildings all use `heating`).
    pub modifier: Option<String>,
    /// A crafter starts a new batch only while fewer than this many of `output` are in stores
    /// (`World::stored_total`, issue #350: the Brick Kiln and the smelter burn their inputs for
    /// an output nothing uses otherwise). A batch already under way finishes regardless. 0 (the
    /// default) means no limit.
    pub stock_limit: u32,
}

/// One of a building's other recipes (`[[building.alt_recipe]]`, docs/design/horizons-phase-3.md,
/// "Shared sim work, 2"): the Workshop's wares. A building makes its first recipe
/// (`BuildingDef::recipe`) unless the player sets one of these (`Command::SetRecipe`); saves name
/// the chosen one by `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct AltRecipe {
    /// Unique within the building: what saves and `[[tech.unlocks.upgrades]]` name.
    pub id: String,
    pub recipe: RecipeDef,
    /// The tech that unlocks it (`recipe = "id"` in its upgrades), or `None` when available from
    /// the start. Set by `link_upgrades`.
    pub unlocked_by: Option<TechId>,
}

/// A building that grows a crop once sown (`[building.farm]`, issue #198). The rules are in
/// `world/farm.rs`; the design is in docs/design/research.md ("Farm plots").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FarmDef {
    /// What a harvest yields (cabbage to start).
    pub crop: ItemId,
    /// How many of `crop` one harvest yields.
    pub harvest_count: u32,
    /// In-game seconds of work to plant an empty plot (`JobKind::Sow`).
    pub sow_seconds: f32,
    /// In-game seconds from planting to ripe, at a `crop_growth` of 1.0.
    pub grow_seconds: f32,
    /// In-game seconds of work to gather a ripe plot (`JobKind::Reap`).
    pub reap_seconds: f32,
    /// How many times faster than `grow_seconds` the crop grows: the plot's own rate before
    /// `World::crop_growth_rate` multiplies in an irrigating building's boost (the channel,
    /// #126; the terrace, #372), the same way an orchard's `tend_boost` speeds up a tree. 1.0 for the
    /// plain plot.
    pub crop_growth: f32,
}

/// A building that speeds up farm plots nearby (`[building.irrigation]`): Water's irrigation
/// channel (#126), the `irrigation` tech's permanent version of Water the Land (docs/design/
/// bending.md), and Earth's terrace (#372). The rules are in `world/farm.rs`, read by `World::crop_growth_rate` the same way
/// `OrchardDef::tend_boost` speeds up a resting tree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IrrigationDef {
    /// How far from the building, Chebyshev, a farm plot is sped up.
    pub radius: u32,
    /// How many times faster a farm plot within `radius` grows (at least 1.0). Two irrigating
    /// buildings in reach of one plot don't stack; it takes the best boost, the same as an orchard's
    /// `tend_boost`.
    pub growth_boost: f32,
}

/// A raised stone channel (`[building.aqueduct]`, the Aqueduct, #755, docs/design/
/// horizons-phase-6.md, "`aqueducts`"). A finished tile 4-adjacent to a `source` terrain, or to a
/// flowing aqueduct tile, is flowing (`World::is_flowing`, `world/aqueduct.rs`). A flowing tile
/// is a drinking place and irrigates farm plots within `irrigation_radius`, under the same
/// best-boost rule as the channel and the canal (`World::irrigation_rate`).
#[derive(Debug, Clone, PartialEq)]
pub struct AqueductDef {
    /// The fresh-water terrains a tile must touch to start the flow. At least one.
    pub source: Vec<Terrain>,
    /// How far from each flowing tile, Chebyshev, a farm plot is sped up (above 0).
    pub irrigation_radius: u32,
    /// How many times faster a farm plot in reach grows (at least 1.0).
    pub growth_boost: f32,
}

/// A building that speeds up work in buildings nearby (`[building.power]`, issue #428,
/// docs/design/late-tree.md): the Steam Engine and Lightning Station (#255) set this; the
/// Windmill, Wind Turbine and Tide Mill (#204, #200) are out of scope here. The lookup is
/// `World::power_at` in `world/power.rs`, the third reader of the "best thing in reach, no
/// stacking" pattern heat and irrigation already answer.
/// A fuel bunker (`[building.fuel]`, docs/design/horizons-phase-1.md, "Fuel bunkers"): the
/// building's effect is on only while its bunker holds at least one `item`. It burns
/// `per_minute` only while the effect says it is in use (`World::fuel_in_use`), and a `Refuel`
/// haul tops it up from stores once it is at or below half full (`world/fuel.rs`).
#[derive(Debug, Clone, PartialEq)]
pub struct FuelDef {
    /// The first item it burns: the only one for `item = ...`, the first listed for
    /// `items = [...]`.
    pub item: ItemId,
    /// Every item it burns, in list order (one for `item = ...`; at least two for `items`). A
    /// Refuel haul brings whichever of these stores hold the most of, ties by this order
    /// (`World::fuel_shortfall`, #693).
    pub items: Vec<ItemId>,
    /// Items the bunker holds when full: at least 1.
    pub bunker: u32,
    /// Items burned per in-game minute of use: above 0. `None` when the building burns fuel some
    /// other way and its own effect section says when (the balloon's `fuel_per_flight`).
    pub per_minute: Option<f32>,
    /// `per_minute` as millionths of an item per tick, rounded at load, so burning is integer
    /// arithmetic and deterministic on every platform. Finer than millis, because a lamp's
    /// 0.25 a minute is 0.42 thousandths a tick. 0 with no `per_minute`.
    pub micros_per_tick: u64,
}

impl FuelDef {
    /// What it burns, for a line of text: "Fish", or "Fish or Rice" for a list.
    pub fn names(&self, defs: &crate::defs::Defs) -> String {
        let names: Vec<&str> = self.items.iter().map(|&i| defs.item(i).name.as_str()).collect();
        names.join(" or ")
    }
}

/// Pickers that harvest ripe trees in reach with no worker (`[building.pickers]`, the Lemur
/// Roost, docs/design/horizons-phase-1.md, `world/pickers.rs`).
#[derive(Debug, Clone, PartialEq)]
pub struct PickersDef {
    /// The resources it picks: each has a harvest entry (`Defs::validate`).
    pub resources: Vec<ResourceId>,
    /// Chebyshev reach from the footprint. Not modifier-scaled.
    pub radius: u32,
    /// At most one pick this often, in ticks.
    pub pick_ticks: u32,
    /// Every `eat_every`-th item picked is eaten: at least 2.
    pub eat_every: u32,
}

/// Winter growth for farm plots in reach (`[building.hothouse]`, the Hothouse,
/// docs/design/horizons-phase-1.md, `world/hothouse.rs`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HothouseDef {
    /// Chebyshev reach from the footprint. Not modifier-scaled.
    pub radius: u32,
    /// Winter growth for a farm plot in reach, in place of its climate band's and not scaled by
    /// `winter_severity`.
    pub winter_growth: f32,
}

/// A Tea House's effects (`[building.tea_house]`, docs/design/horizons-phase-3.md,
/// "`tea_ceremony`", `world/tea.rs`): while its herb bunker holds an herb it is open, and a
/// caravan that camps then stays longer and shows more deals, and draw gains a term.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TeaHouseDef {
    /// Deals a caravan shows beyond `deals_per_visit` while a house is open.
    pub extra_deals: u32,
    /// Minutes added to a caravan's stay, fixed at its arrival.
    pub extra_stay_minutes: f32,
    /// Added to the draw multiplier while a house is open, under `[growth.draw].max`.
    pub draw: f32,
}

/// The Pai Sho Table's effects (`[building.pai_sho]`, docs/design/horizons-phase-5.md,
/// "`pai_sho`", #738): while one stands, White Lotus traders join the caravan that makes camp in
/// winter with `lotus_deals` more deals, and every request pays `request_reward` times over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaiShoDef {
    /// Deals drawn from every other caravan's list on each winter visit (`trade.lotus`).
    pub lotus_deals: u32,
    /// Every caravan request's reward is multiplied by this.
    pub request_reward: f32,
}

/// A one-way drop for goods (`[building.chute]`, the Chute, docs/design/horizons-phase-1.md,
/// `world/chute.rs`): its foot (`Building::link`) is within `reach` of it and at least `drop`
/// lower.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChuteDef {
    /// The foot is at most this far from the head, Chebyshev.
    pub reach: u32,
    /// The foot's elevation is at least this far below the head's.
    pub drop: u8,
}

/// A two-way link between two buildings of one id (`[building.pair]`, docs/design/
/// horizons-phase-2.md, "Paired links", `world/pair.rs`): each end's `Building::link` is the
/// other's anchor, and the partner is within `reach` of it and at least `min_tiles` away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairDef {
    /// The partner's anchor is at most this far from this one's, Chebyshev.
    pub reach: u32,
    /// And at least this far: a short pair is a waste of a building.
    pub min_tiles: u32,
}

/// An outpost (`[building.outpost]`, the Waystation, docs/design/horizons-phase-2.md,
/// `world/outpost.rs`): somewhere crews far from the stockpile eat, drink and sleep. It holds no
/// general store (#688): only a pantry of food, kept stocked by a `Refuel` haul, and a barrel.
#[derive(Debug, Clone, PartialEq)]
pub struct OutpostDef {
    /// Every footprint tile must be at least this many tiles (Chebyshev) from any stockpile
    /// tile, checked only when the building is placed. 0 is no rule.
    pub far_from_stores: u32,
    /// Items of food the pantry holds when full. 0 is no pantry.
    pub pantry: u32,
    /// The food a pantry keeps: edible items, in the order a hungry unit eats them.
    pub pantry_items: Vec<ItemId>,
    /// A drinking place at the door that counts as fresh water.
    pub barrel: bool,
}

/// How people ride a pair (`[building.glide]`, docs/design/horizons-phase-2.md, "Routes through
/// links", `world/glide.rs`): a hop between the two ends takes `seconds + seconds_per_tile x
/// distance`. Always on a `pair` building.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlideDef {
    /// The fixed part of a hop.
    pub seconds: f32,
    /// And this much more for each tile between the ends (Chebyshev, anchor to anchor).
    pub seconds_per_tile: f32,
    /// Whether a unit carrying a load may ride too (`[building.lift]`, the Sky Lift), not only
    /// one with empty hands (`[building.glide]`, the Wind Gate).
    pub loads: bool,
}

impl GlideDef {
    /// How many ticks a hop over `distance` tiles takes (at least 1).
    pub fn ticks(&self, distance: u32) -> u32 {
        let seconds = self.seconds + self.seconds_per_tile * distance as f32;
        ((seconds * crate::world::TICKS_PER_SECOND as f32).round() as u32).max(1)
    }
}

/// A Balloon Dock's balloon (`[building.balloon]`, docs/design/horizons-phase-2.md,
/// "`cargo_balloons`", `world/balloon.rs`): one balloon per pair, carrying goods between the two
/// docks, and burning `fuel_per_flight` from the launching dock's bunker on every flight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BalloonDef {
    /// Items a flight carries at most.
    pub load: u32,
    /// Items waiting at a dock at most. A full hold sends haulers walking.
    pub hold: u32,
    /// A part-loaded balloon flies once its dock's oldest item has waited this many ticks.
    pub wait_ticks: u64,
    /// Tiles flown per second, anchor to anchor (Chebyshev).
    pub tiles_per_second: f32,
    /// Items burned from the launching dock's bunker per flight, empty flights too. 0 for a
    /// carrier that runs free (the factory era's freight links, #1030), which needs no bunker.
    pub fuel_per_flight: u32,
    /// Carries only light goods: a heavy item (`ItemDef::heavy`) walks instead (Air's Wind
    /// Tube).
    pub light_only: bool,
}

/// The most deals one voyage may carry whatever a dock's `deals` says: `Command::PlanVoyage`
/// holds its `(deal, times)` pairs in an array of this size, so the command stays `Copy`.
pub const MAX_VOYAGE_DEALS: usize = 4;

/// An Airship Dock's airship (`[building.airship]`, the Airship Dock, #758, docs/design/
/// horizons-phase-6.md, "`airships`", `world/voyage.rs`): outbound voyages that trade one
/// nation's caravan deals, with `crew` residents away for `away_minutes`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AirshipDef {
    /// Residents who fly with it, away for the voyage: at least 1.
    pub crew: u8,
    /// The most items one voyage carries out (the give side of every deal in it).
    pub hold: u32,
    /// The most deals one voyage takes from a nation's caravan list: 1 to `MAX_VOYAGE_DEALS`.
    pub deals: u8,
    /// How many ticks the airship is away, fixed at departure.
    pub away_ticks: u64,
    /// Items burned from the dock's bunker when it sails.
    pub fuel_per_voyage: u32,
}

/// One whole item, in `FuelDef::micros_per_tick` units.
pub const FUEL_MICROS: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PowerDef {
    /// Tiles around it, Chebyshev, that count as in reach at a `power_generation` modifier of
    /// 1.0. Scaled by the nation's, the same way `HeatDef::radius` is by `heating`
    /// (`PowerDef::radius_for`).
    pub radius: u32,
    /// How many times faster work runs in a powered building: above 1.0, at most 4.0.
    pub boost: f32,
    /// `boost * 1000`, rounded at load, so `world/study.rs` can scale its integer millis-per-tick
    /// rate without floating point (issue #428: the sim stays deterministic across platforms).
    pub boost_millis: u32,
}

impl PowerDef {
    /// The reach at a nation's `power_generation` modifier: rounded, and never less than 1.
    pub fn radius_for(&self, power_generation: f32) -> u32 {
        ((self.radius as f32 * power_generation).round() as u32).max(1)
    }
}

/// The Archive (`[building.archive]`, docs/design/horizons-phase-3.md, "`archives`", #709): more
/// seats for the study halls in reach, and the place idle knowledge is copied into scrolls
/// (`world/archive.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveDef {
    /// The building whose seats it adds to. It has seats.
    pub hall: BuildingId,
    /// Seats added to each such building in reach. The best Archive in reach counts; two don't
    /// stack.
    pub seats: u32,
    /// Chebyshev tiles, footprint to footprint, that count as in reach.
    pub radius: u32,
    /// The item a copy is.
    pub copy_item: ItemId,
    /// Idle knowledge points that make one copy. Not scaled by the difficulty preset.
    pub copy_points: u32,
    /// Scribing pauses while this many copies are in stores.
    pub stock_limit: u32,
}

/// A building that charts the nearest lost ruin (`[building.chart]`, issue #402,
/// docs/design/cartography.md): the Map Room. `world/chart.rs` runs it.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartDef {
    /// Buried resources (`ResourceDef::buried`) a finished chart may uncover.
    pub finds: Vec<ResourceId>,
    /// In-game minutes of seated work per chart, at a `study` modifier of 1.0.
    pub minutes: f32,
    /// Tiles around the room, Chebyshev, a chart may uncover within.
    pub range: u32,
}

/// A building units heal inside (`[building.healing]`, issue #375, narrowing #125, Water's
/// Healing Hut). A settler whose health is below `seek_below` and whose needs are all
/// comfortable (none at or below `low`, `Needs::any_low`) walks to the nearest one with a free
/// place and rests there (`world/work.rs`'s `Task::Healing`, entered through the door like a
/// study seat, so it needs a `capacity`), healing `regen_per_minute` times `modifier` until
/// health reaches `stop_at` or a need pre-empts it. Data-driven on purpose, so a later source of
/// harm (#385) can tune or add to what a healing building treats without reworking this.
#[derive(Debug, Clone, PartialEq)]
pub struct HealingDef {
    /// Health below which a hurt unit seeks this building out.
    pub seek_below: f32,
    /// Health regained per minute while resting here, before `modifier`. Always above
    /// `data/needs.toml`'s passive `health.regen_per_minute`, or the building would heal no
    /// faster than standing around.
    pub regen_per_minute: f32,
    /// Health this building heals up to, at or below `data/needs.toml`'s `health.max`; the unit
    /// leaves once it gets there (passive regen can still carry it the rest of the way).
    pub stop_at: f32,
    /// Nation modifier (`Modifiers::get`) that scales `regen_per_minute`, if any (Water's
    /// `water_work`).
    pub modifier: Option<String>,
    /// How many times faster sickness (#389) runs out while resting inside (#391, docs/design/
    /// harm.md, "Healing: a job for each feature"). Above 1.0. A sick unit seeks the building at
    /// any health and stays until its sickness has ended as well as health reaching `stop_at`.
    pub sickness_rate: f32,
    /// Vials of spirit water a finished one drops each spring (`World::tick_vials`, #739): 0
    /// unless the `vials_per_year` upgrade is known, which replaces it.
    pub vials_per_year: u32,
    /// The vial item, or `None` for a building that never fills one.
    pub vial_item: Option<ItemId>,
    /// No new vial while this many are held (in stockpiles or waiting on the ground).
    pub vial_stock: u32,
    /// What a vial sets health, and each need that was killing the settler, to when it saves
    /// them (`World::use_vial`).
    pub revive_to: f32,
}

/// A building that speeds chi regen in reach during some seasons (`[building.chi_regen]`,
/// docs/design/horizons-phase-5.md, "`sun_stone`"): a unit within `radius` (Chebyshev from the
/// footprint, unscaled) of a finished one, while the season is one of `seasons`, regains chi
/// `factor` times as fast, awake or asleep. Two don't stack (`World::chi_stone_at`).
#[derive(Debug, Clone, PartialEq)]
pub struct ChiRegenDef {
    pub radius: u32,
    pub factor: f32,
    /// Season ids from `data/seasons.toml`, checked once the defs load.
    pub seasons: Vec<String>,
}

/// A drinking place (`[building.drink]`, the Cistern, #431, docs/design/late-tree.md,
/// "`pottery`"): a passable tile beside a finished one is a spot to drink while it holds at least
/// one drink. Each drink spends one; it holds at most `capacity` and refills by
/// `refill_per_minute` in the seasons that list a rate (none in the rest: frozen in winter).
/// `fresh` water never makes anyone sick, like a river or lake.
#[derive(Debug, Clone, PartialEq)]
pub struct DrinkDef {
    pub fresh: bool,
    pub capacity: u32,
    /// Drinks a minute it refills by, by season id from `data/seasons.toml` (checked once the
    /// seasons load). A season not listed refills nothing.
    pub refill_per_minute: BTreeMap<String, f32>,
}

/// A bath (`[building.bath]`, docs/design/horizons-phase-5.md, "`hot_springs`"): a unit whose
/// energy need comes due below `seek_energy_below`, off its cooldown, walks to a finished one
/// with room within `seek_tiles` instead of lying down. It bathes inside for `minutes`, then its
/// energy is full and the cold can't hurt it for `warm_minutes` (`Unit::warm_until`). One bath
/// per unit per `cooldown_minutes`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BathDef {
    pub seek_energy_below: f32,
    pub seek_tiles: u32,
    pub minutes: f32,
    pub warm_minutes: f32,
    pub cooldown_minutes: f32,
}

/// Largest multiplier an aura may give one stat (`[building.aura]`).
pub const MAX_AURA: f32 = 4.0;

/// A building that makes life easier nearby (`[building.aura]`, docs/design/horizons-phase-4.md,
/// "Small pieces"): units within `radius` (Chebyshev from the footprint, unscaled) regenerate
/// health `heal` times and chi `chi_regen` times as fast, and study seats in a hall whose
/// footprint is in reach run `study` times as fast. Each multiplier is 1.0 to `MAX_AURA`, at
/// least one above 1.0. The best value per stat applies; two auras don't stack
/// (`World::aura_at`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AuraDef {
    pub radius: u32,
    pub heal: f32,
    pub chi_regen: f32,
    pub study: f32,
}

/// What a power source gets on the bank (`bank` upgrade, `steam_power`, #757).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankDef {
    /// Terrains at least one tile of the footprint's ring must touch: the source is on the bank.
    pub beside: Vec<Terrain>,
    /// The base power radius (before `power_generation`) it has there, if larger than its own.
    pub radius: u32,
}

/// How a power source's yard runs its recipe buildings with no crafter (`automate` upgrade,
/// `great_works`, #725, `world/automate.rs`).
#[derive(Debug, Clone, PartialEq)]
pub struct AutomateDef {
    /// The batch's speed against the recipe's plain one (its `modifier` applies, power doesn't).
    pub rate: f32,
    /// Chebyshev from the source's footprint, unscaled.
    pub radius: u32,
    /// Terrains a machine's footprint ring must touch for it to run (#1037: Water's machines
    /// run along water, Earth's at the rock face). Empty: anywhere in reach.
    pub beside: Vec<Terrain>,
    /// The draw its machines share before they brown out (docs/design/factory-endgame.md,
    /// "Layer 4", #1030), before crew. 0: no limit, the yard of every source before plants.
    pub capacity: u32,
    /// Residents who can crew it (`World::crews`), each adding `per_crew` to `capacity`.
    pub crew: u32,
    pub per_crew: u32,
    /// The lowest tier that can crew it (#1113); higher tiers are dealt a post first.
    pub crew_tier: crate::standing::Tier,
}

impl AuraDef {
    /// `study` as integer millis (1000 is 1.0x), as power's `boost_millis` is.
    pub fn study_millis(&self) -> u32 {
        (self.study * 1000.0).round() as u32
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuildingDef {
    pub id: String,
    pub name: String,
    /// What the designation is called in the UI ("Build").
    pub verb: String,
    /// What a construct job hauls to the site before work can start. Empty for an `endeavor`
    /// building, whose stages carry the cost.
    pub cost: Vec<CostItem>,
    /// In-game seconds of work at a `construction` modifier of 1.0. 0 for an `endeavor` building,
    /// whose stages carry the work.
    pub work: f32,
    /// Whether units may walk onto the tile once the building is finished.
    pub passable: bool,
    /// The tiles it covers, `(w, h)`, each 1 to 4 (#207). `(1, 1)` unless the data says
    /// otherwise.
    pub footprint: (u8, u8),
    /// How many units may study here at once. 0 unless this is a study hall (issue #21); a
    /// nonzero value is what tells `world/build.rs` to open that many `JobKind::Study` jobs when
    /// construction finishes.
    pub seats: u32,
    /// How many of `seats` a fox spirit fills in each finished one (`spirit_seats`, #739,
    /// docs/design/horizons-phase-5.md, "`spirit_library`"): 0 unless the data or the upgrade
    /// says otherwise. A fox studies like a seated scholar but isn't a unit, so a hall's
    /// settler seats are `seats_at` minus its foxes (`World::foxes_of`).
    pub spirit_seats: u32,
    /// How many units may be inside at once (`docs/design/buildings.md`, "Units inside
    /// buildings", #226): defaults to `seats` (so a study hall needs no data of its own), else 0.
    /// Only a building with a capacity above 0 may be entered (`World::enter_building`). A `bed`
    /// bigger than 1x1 needs a capacity too: that many sleeping places inside it, rather than one
    /// sleeper lying on its single tile (#227).
    pub capacity: u32,
    /// Set if units sleep here (issue #58). On a 1x1 building the sleeper lies right on its
    /// tile; on a bigger one with a `capacity` (#227), each of that many places is a sleeper
    /// inside, the same as a study hall's seats.
    pub bed: Option<BedDef>,
    /// Set if this keeps a permanent fire: it cooks meals and warms sleep nearby (issue #58).
    pub heat: Option<HeatDef>,
    /// Set if this is a track: hauling units run faster along a line of them (issue #135).
    pub track: Option<TrackDef>,
    /// Set if this plants and tends trees around itself (issue #142).
    pub orchard: Option<OrchardDef>,
    /// Set if this is a production building: the forge, a brick kiln, a smelter (issue #124).
    /// Needs a `capacity` above 0, the number of crafters it seats, each through its door like a
    /// study hall's seats.
    pub recipe: Option<RecipeDef>,
    /// Other recipes the building can be set to make (`[[building.alt_recipe]]`), in data order.
    /// Only on a building with a `recipe`, which stays the default.
    pub alt_recipes: Vec<AltRecipe>,
    /// Set if this is a farm plot: empty until sown, then grows a crop to harvest (issue #198).
    pub farm: Option<FarmDef>,
    /// Set if this speeds up farm plots nearby: the irrigation channel (issue #126).
    pub irrigation: Option<IrrigationDef>,
    /// Set if this is a channel that carries river water along its line (the Aqueduct, #755).
    pub aqueduct: Option<AqueductDef>,
    /// Set if units heal here: Water's Healing Hut (issue #375). Needs a `capacity` above 0,
    /// the number of places a hurt settler heals in at once, each through its door.
    pub healing: Option<HealingDef>,
    /// Chi regen in reach during some seasons (`ChiRegenDef`, the Sun Stone, #741), or `None`.
    pub chi_regen: Option<ChiRegenDef>,
    /// A bath tired units visit instead of sleeping (`BathDef`, the Bathhouse, #741), or `None`.
    pub bath: Option<BathDef>,
    /// A drinking place beside it (`DrinkDef`, the Cistern, #431), or `None`.
    pub drink: Option<DrinkDef>,
    /// Set if this is a power source: work inside a `uses_power` building within its reach runs
    /// faster (issue #428, `world/power.rs`).
    pub power: Option<PowerDef>,
    /// Set if this is the Map Room (issue #402): its `seats` open `JobKind::Chart` jobs instead
    /// of Study ones (`world/chart.rs`).
    pub chart: Option<ChartDef>,
    /// Set if this is an Archive (#709): seats for the halls in reach, and scribing.
    pub archive: Option<ArchiveDef>,
    /// Whether this building's recipe batches (`world/forge.rs`) or study seats
    /// (`world/study.rs`) run faster while a power source is in reach (issue #428). Has no
    /// effect without a `recipe` or `seats`.
    pub uses_power: bool,
    /// How much of an automating yard's `capacity` this machine takes while automated
    /// (docs/design/factory-endgame.md, "Layer 4", #1030): 1 unless set; big works draw more.
    pub draw: u32,
    /// The Council Hall (`council = true`, docs/design/factory-endgame.md, "The goal: the
    /// Republic Council", #1030): once one stands, each nation's seat lends its strongest
    /// modifier to the whole city (`World::council_seated`).
    pub council: bool,
    /// A Spirit Garden (`spirit_garden = true`, docs/design/spirits.md, F6c, #1030): calms the
    /// spirits (`SpiritsDef::calm_per_garden`), and no vine grows near it.
    pub spirit_garden: bool,
    /// The Spirit Portal (`spirit_portal = true`, docs/design/spirits.md, "Layer 4", F6d,
    /// #1030): the portal opens once one stands (`World::portal_open`).
    pub spirit_portal: bool,
    /// What each nation calls this building, if it varies (e.g. the study hall: Meditation
    /// Pavilion for Air). Empty when every nation uses the plain `name`. If set at all, every
    /// nation has an entry (`display_name` is the one place that matters).
    pub names: HashMap<Nation, String>,
    /// The tech that must be known before this building may be designated (`data/research.toml`,
    /// `Unlocks::buildings`, issue #22). `None` means every nation can build it from the start.
    /// A fuel bunker the building's effect runs on (`FuelDef`), or `None` for one that never
    /// needs fuel.
    pub fuel: Option<FuelDef>,
    /// Whether a `[[beast]]` row names this building as its home (`Defs::with_beasts`): set
    /// after the buildings load, so `World` indexes it (`Kind::BeastHome`) and keeps a beast in
    /// it (`world/beast.rs`).
    pub houses_beast: bool,
    /// Pickers that harvest trees in reach with no worker (`PickersDef`), or `None`.
    pub pickers: Option<PickersDef>,
    /// Winter growth for farm plots in reach (`HothouseDef`), or `None`.
    pub hothouse: Option<HothouseDef>,
    /// What an open Tea House gives a caravan visit and draw (`TeaHouseDef`), or `None`. Only on a
    /// building with a `fuel` bunker that burns, which is what opens and closes it.
    pub tea_house: Option<TeaHouseDef>,
    /// White Lotus deals and doubled requests while it stands (`PaiShoDef`), or `None`.
    pub pai_sho: Option<PaiShoDef>,
    /// A one-way drop for goods (`ChuteDef`), or `None`.
    pub chute: Option<ChuteDef>,
    /// A two-way link to a partner of the same id (`PairDef`), or `None`.
    pub pair: Option<PairDef>,
    /// A far outpost's pantry, barrel and placement rule (`OutpostDef`), or `None`.
    pub outpost: Option<OutpostDef>,
    /// How people ride the pair (`GlideDef`), or `None`. Only on a `pair` building.
    pub glide: Option<GlideDef>,
    /// A balloon that flies goods to the partner (`BalloonDef`), or `None`.
    pub balloon: Option<BalloonDef>,
    /// An airship that sails out with goods and a crew (`AirshipDef`), or `None`.
    pub airship: Option<AirshipDef>,
    pub unlocked_by: Option<TechId>,
    /// Seats added by techs (`[[tech.unlocks.upgrades]]`, docs/design/horizons-phase-1.md), each
    /// with the tech that adds them, in tech order. At most one tech per building, today, but a
    /// list keeps `World::seats_at` honest if a second property shares the mechanism.
    pub seat_upgrades: Vec<(TechId, u32)>,
    /// The tech after which new sites have no bill (`free` upgrade, #727), or `None`.
    pub free_upgrade: Option<TechId>,
    /// The tech after which no tile within the radius of a finished one is cold (`shelter`
    /// upgrade, #727), with the radius, or `None`.
    pub shelter_upgrade: Option<(TechId, u32)>,
    /// The tech that adds fox spirits to each finished one, with how many (`spirit_seats`
    /// upgrade, `spirit_library`, #739), or `None`.
    pub spirit_upgrade: Option<(TechId, u32)>,
    /// The tech that makes a healing building fill vials each spring, with how many a year
    /// (`vials_per_year` upgrade, `spirit_water`, #739), or `None`.
    pub vial_upgrade: Option<(TechId, u32)>,
    /// The end game's great work (#236): hidden from the build picker and refused by
    /// `Command::DesignateBuild`. `data/endeavor.toml` names it and holds its stages.
    pub endeavor: bool,
    /// Terrains at least one tile of the footprint's ring must touch (issue #373), or
    /// `World::check_build` refuses the placement. `None` means no such rule. Earth's Mine Shaft
    /// and Deep Mine need `["mountain", "tunnel"]`, the rock they work from inside.
    pub beside: Option<Vec<Terrain>>,
    /// Biome ids every footprint tile must be one of (`on_biomes`, #740: the Sandstone Works
    /// stands on desert), or `World::check_build` refuses it with `Blocker::OnBiome`. Empty
    /// means no such rule. Names are checked against `biomes.toml` once the defs load.
    pub on_biomes: Vec<String>,
    /// Terrains the footprint may stand on as well as buildable land (`also_on`, #722): Metal
    /// Rail in a tunnel. Empty for most.
    pub also_on: Vec<Terrain>,
    /// The tech that raises this power source's `boost`, with the new boost and its millis
    /// (`boost` upgrade, `metal_city`, #722), or `None`.
    pub boost_upgrade: Option<(TechId, f32, u32)>,
    /// The tech that gives this heat source an aura over its heat reach, with the aura (its
    /// `radius` unused: the reach is the fire's own), or `None` (`aura` upgrade, #724).
    pub heat_aura_upgrade: Option<(TechId, AuraDef)>,
    /// The tech after which the bunker never burns (`fuel_free` upgrade, #724), or `None`.
    pub fuel_free_upgrade: Option<TechId>,
    /// The tech after which recipe buildings near this power source run with no crafter, with
    /// how (`automate` upgrade, #725), or `None`.
    pub automate_upgrade: Option<(TechId, AutomateDef)>,
    /// The tech after which a power source on the bank burns no fuel and reaches further (`bank`
    /// upgrade, `steam_power`, #757), or `None`.
    pub bank_upgrade: Option<(TechId, BankDef)>,
    /// An aura over units and halls nearby (`AuraDef`), or `None`.
    pub aura: Option<AuraDef>,
    /// At most one per settlement, counting sites, and it can't be taken down (`landmark =
    /// true`, the High Temple).
    pub landmark: bool,
}

impl BuildingDef {
    /// The word naming what `beside` requires touching, for the placement ghost's refusal
    /// ("must touch rock", issue #373). `None` when this building has no `beside` rule.
    pub fn beside_word(&self) -> Option<&'static str> {
        let terrains = self.beside.as_ref()?;
        Some(if terrains.iter().all(|t| matches!(t, Terrain::Mountain | Terrain::Tunnel)) {
            "rock"
        } else if terrains.iter().all(|t| t.is_water()) {
            "water"
        } else {
            "the right ground"
        })
    }

    /// `names[nation]` if this building has a nation-specific name, else the shared `name`.
    pub fn display_name(&self, nation: Nation) -> &str {
        self.names.get(&nation).map(String::as_str).unwrap_or(&self.name)
    }
}

/// Taking a finished building down (`[deconstruct]` in data/buildings.toml, issue #342): how
/// long the job takes and how much of the building's cost comes back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeconstructDef {
    /// The share of each cost item dropped by the anchor when it comes down, rounded down per
    /// item: 0.5 gives back 2 of a cost of 5. From 0.0 to 1.0.
    pub refund: f32,
    /// Seconds of work, as a share of the building's own `work` (at a `construction` modifier
    /// of 1.0, as building it is). Above 0.0, at most 1.0.
    pub work: f32,
    /// `refund` once the `pack_up` feature is known (`nomad_way`, #728). Defaults to `refund`.
    pub packed_refund: f32,
    /// `work` once the `pack_up` feature is known. Defaults to `work`.
    pub packed_work: f32,
}

impl DeconstructDef {
    /// How many of a cost of `count` come back.
    pub fn refund_of(&self, count: u32) -> u32 {
        Self::share_of(count, self.refund)
    }

    /// `count` times `share`, rounded down.
    pub fn share_of(count: u32, share: f32) -> u32 {
        (count as f32 * share).floor() as u32
    }
}

/// The longest side a footprint may have, in tiles.
const MAX_SIDE: u8 = 4;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDeconstruct {
    refund: f32,
    work: f32,
    #[serde(default)]
    packed_refund: Option<f32>,
    #[serde(default)]
    packed_work: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCost {
    item: String,
    count: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBed {
    sleep_bonus: f32,
    seek_tiles: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHeat {
    radius: u32,
    sleep_bonus: f32,
    seek_tiles: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTrack {
    speed: f32,
    #[serde(default)]
    power_reach: Option<u32>,
    #[serde(default)]
    diagonal: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOrchard {
    plants: String,
    radius: u32,
    max_trees: u32,
    plant_seconds: f32,
    grow_seconds: f32,
    tend_boost: f32,
    spacing: u32,
    auto_pick: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRecipeInput {
    item: String,
    count: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAltRecipe {
    id: String,
    input: Vec<RawRecipeInput>,
    output: String,
    output_count: u32,
    work: f32,
    modifier: Option<String>,
    #[serde(default)]
    stock_limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRecipe {
    input: Vec<RawRecipeInput>,
    output: String,
    output_count: u32,
    work: f32,
    modifier: Option<String>,
    #[serde(default)]
    stock_limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFarm {
    crop: String,
    harvest_count: u32,
    sow_seconds: f32,
    grow_seconds: f32,
    reap_seconds: f32,
    crop_growth: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIrrigation {
    radius: u32,
    growth_boost: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAqueduct {
    source: Vec<Terrain>,
    irrigation_radius: u32,
    growth_boost: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHealing {
    seek_below: f32,
    regen_per_minute: f32,
    stop_at: f32,
    modifier: Option<String>,
    sickness_rate: f32,
    #[serde(default)]
    vials_per_year: u32,
    #[serde(default)]
    vial_item: Option<String>,
    #[serde(default)]
    vial_stock: u32,
    #[serde(default)]
    revive_to: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDrink {
    fresh: bool,
    capacity: u32,
    #[serde(default)]
    refill_per_minute: BTreeMap<String, f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChiRegen {
    radius: u32,
    factor: f32,
    seasons: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBath {
    seek_energy_below: f32,
    seek_tiles: u32,
    minutes: f32,
    warm_minutes: f32,
    cooldown_minutes: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPower {
    radius: u32,
    boost: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPickers {
    resources: Vec<String>,
    radius: u32,
    pick_seconds: f32,
    eat_every: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChute {
    reach: u32,
    drop: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPair {
    reach: u32,
    min_tiles: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGlide {
    seconds: f32,
    seconds_per_tile: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAirship {
    crew: u8,
    hold: u32,
    deals: u8,
    away_minutes: f32,
    fuel_per_voyage: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBalloon {
    load: u32,
    hold: u32,
    wait_seconds: f32,
    tiles_per_second: f32,
    #[serde(default)]
    fuel_per_flight: u32,
    #[serde(default)]
    light_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAura {
    radius: u32,
    #[serde(default)]
    heal: Option<f32>,
    #[serde(default)]
    chi_regen: Option<f32>,
    #[serde(default)]
    study: Option<f32>,
}

/// Checks a `[building.aura]` (or the `aura` upgrade's values): each multiplier 1.0 to
/// `MAX_AURA`, at least one above 1.0, and a radius above 0.
pub(crate) fn resolve_aura(
    what: &str,
    radius: u32,
    heal: Option<f32>,
    chi_regen: Option<f32>,
    study: Option<f32>,
) -> Result<AuraDef, DefsError> {
    if radius == 0 {
        return Err(DefsError(format!("{what}: aura radius must be above 0")));
    }
    let mut out = AuraDef { radius, heal: 1.0, chi_regen: 1.0, study: 1.0 };
    for (name, v, slot) in [
        ("heal", heal, &mut out.heal),
        ("chi_regen", chi_regen, &mut out.chi_regen),
        ("study", study, &mut out.study),
    ] {
        if let Some(v) = v {
            if !(v.is_finite() && (1.0..=MAX_AURA).contains(&v)) {
                return Err(DefsError(format!(
                    "{what}: aura {name} = {v} must be 1.0 to {MAX_AURA}"
                )));
            }
            *slot = v;
        }
    }
    if out.heal <= 1.0 && out.chi_regen <= 1.0 && out.study <= 1.0 {
        return Err(DefsError(format!("{what}: an aura needs a multiplier above 1.0")));
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHothouse {
    radius: u32,
    winter_growth: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPaiSho {
    lotus_deals: u32,
    request_reward: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTeaHouse {
    #[serde(default)]
    extra_deals: u32,
    #[serde(default)]
    extra_stay_minutes: f32,
    #[serde(default)]
    draw: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOutpost {
    #[serde(default)]
    far_from_stores: u32,
    #[serde(default)]
    pantry: u32,
    #[serde(default)]
    pantry_items: Vec<String>,
    #[serde(default)]
    barrel: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFuel {
    /// Exactly one of `item` and `items`.
    item: Option<String>,
    items: Option<Vec<String>>,
    bunker: u32,
    per_minute: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawChart {
    finds: Vec<String>,
    minutes: f32,
    range: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArchive {
    hall: String,
    seats: u32,
    radius: u32,
    copy_item: String,
    copy_points: u32,
    stock_limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBuilding {
    id: String,
    name: String,
    verb: String,
    #[serde(default)]
    cost: Vec<RawCost>,
    #[serde(default)]
    work: Option<f32>,
    passable: bool,
    #[serde(default = "one_by_one")]
    footprint: [u8; 2],
    #[serde(default)]
    seats: u32,
    #[serde(default)]
    spirit_seats: u32,
    /// Defaults to `seats` when absent (#226): most buildings with a capacity are study halls,
    /// where capacity and seats are the same number.
    #[serde(default)]
    capacity: Option<u32>,
    bed: Option<RawBed>,
    heat: Option<RawHeat>,
    track: Option<RawTrack>,
    orchard: Option<RawOrchard>,
    recipe: Option<RawRecipe>,
    #[serde(default)]
    alt_recipe: Vec<RawAltRecipe>,
    farm: Option<RawFarm>,
    irrigation: Option<RawIrrigation>,
    aqueduct: Option<RawAqueduct>,
    healing: Option<RawHealing>,
    chi_regen: Option<RawChiRegen>,
    bath: Option<RawBath>,
    drink: Option<RawDrink>,
    power: Option<RawPower>,
    chart: Option<RawChart>,
    archive: Option<RawArchive>,
    fuel: Option<RawFuel>,
    pickers: Option<RawPickers>,
    hothouse: Option<RawHothouse>,
    tea_house: Option<RawTeaHouse>,
    #[serde(default)]
    pai_sho: Option<RawPaiSho>,
    chute: Option<RawChute>,
    pair: Option<RawPair>,
    outpost: Option<RawOutpost>,
    glide: Option<RawGlide>,
    /// `[building.lift]` (issue #756): a glide that carries loads too.
    lift: Option<RawGlide>,
    balloon: Option<RawBalloon>,
    airship: Option<RawAirship>,
    #[serde(default)]
    uses_power: bool,
    #[serde(default)]
    draw: Option<u32>,
    #[serde(default)]
    council: bool,
    #[serde(default)]
    spirit_garden: bool,
    #[serde(default)]
    spirit_portal: bool,
    #[serde(default)]
    names: HashMap<Nation, String>,
    #[serde(default)]
    endeavor: bool,
    /// `beside = ["mountain", "tunnel"]` (issue #373): the footprint's ring must touch one of
    /// these, or the placement is refused. Absent means no such rule.
    #[serde(default)]
    beside: Option<Vec<Terrain>>,
    #[serde(default)]
    on_biomes: Vec<String>,
    /// `also_on = ["tunnel"]` (#722): terrains the footprint may stand on as well as buildable
    /// land. Only on a passable 1x1 building, so it can never seal a tunnel.
    #[serde(default)]
    also_on: Vec<Terrain>,
    aura: Option<RawAura>,
    #[serde(default)]
    landmark: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildingsFile {
    /// Optional here so that the small fixtures in this module's tests can leave it out;
    /// `Defs::from_toml` requires it (`BuildingsFile::deconstruct`).
    #[serde(default)]
    deconstruct: Option<RawDeconstruct>,
    building: Vec<RawBuilding>,
}

impl BuildingsFile {
    /// The `[deconstruct]` table, checked (issue #342).
    pub(crate) fn deconstruct(&self) -> Result<DeconstructDef, DefsError> {
        let Some(d) = &self.deconstruct else {
            return Err(DefsError("buildings.toml: missing the [deconstruct] table".into()));
        };
        if !(d.refund.is_finite() && (0.0..=1.0).contains(&d.refund)) {
            return Err(DefsError("buildings.toml: deconstruct.refund must be 0.0 to 1.0".into()));
        }
        if !(d.work.is_finite() && d.work > 0.0 && d.work <= 1.0) {
            return Err(DefsError(
                "buildings.toml: deconstruct.work must be above 0.0 and at most 1.0".into(),
            ));
        }
        let packed_refund = d.packed_refund.unwrap_or(d.refund);
        if !(packed_refund.is_finite() && (0.0..=1.0).contains(&packed_refund)) {
            return Err(DefsError(
                "buildings.toml: deconstruct.packed_refund must be 0.0 to 1.0".into(),
            ));
        }
        let packed_work = d.packed_work.unwrap_or(d.work);
        if !(packed_work.is_finite() && packed_work > 0.0 && packed_work <= 1.0) {
            return Err(DefsError(
                "buildings.toml: deconstruct.packed_work must be above 0.0 and at most 1.0".into(),
            ));
        }
        Ok(DeconstructDef { refund: d.refund, work: d.work, packed_refund, packed_work })
    }

    /// Checks the data, links item names to ids, and records which tech unlocks each building.
    pub(crate) fn resolve(
        self,
        items: &[ItemDef],
        techs: &[TechDef],
        resources: &[ResourceDef],
        needs: &NeedsSettings,
    ) -> Result<Vec<BuildingDef>, DefsError> {
        let err = |msg: String| Err(DefsError(format!("buildings.toml: {msg}")));
        let mut buildings: Vec<BuildingDef> = Vec::new();
        // Every building's id and seats, in file order (which is `BuildingId` order), so an
        // archive may name a hall defined after it.
        let halls: Vec<(String, u32)> =
            self.building.iter().map(|b| (b.id.clone(), b.seats)).collect();
        for b in self.building {
            if buildings.iter().any(|d| d.id == b.id) {
                return err(format!("duplicate building {}", b.id));
            }
            let work = match (b.endeavor, b.work) {
                (false, Some(w)) if w.is_finite() && w > 0.0 => w,
                (false, _) => {
                    return err(format!("building {}: work must be a positive number", b.id));
                }
                (true, None) if b.cost.is_empty() => 0.0,
                (true, _) => {
                    return err(format!(
                        "building {}: an endeavor building's cost and work are its stages', in \
                         endeavor.toml",
                        b.id
                    ));
                }
            };
            let mut cost = Vec::new();
            for c in b.cost {
                let Some(item) = items.iter().position(|i| i.id == c.item) else {
                    return err(format!("building {}: unknown item {:?}", b.id, c.item));
                };
                if c.count == 0 {
                    return err(format!("building {}: cost count must be positive", b.id));
                }
                if cost.iter().any(|existing: &CostItem| existing.item.0 as usize == item) {
                    return err(format!("building {}: item {:?} costed twice", b.id, c.item));
                }
                cost.push(CostItem { item: ItemId(item as u16), count: c.count });
            }
            if !b.names.is_empty() && b.names.len() != Nation::ALL.len() {
                return err(format!(
                    "building {}: names must name all four nations, or none",
                    b.id
                ));
            }
            let [w, h] = b.footprint;
            if !(1..=MAX_SIDE).contains(&w) || !(1..=MAX_SIDE).contains(&h) {
                return err(format!(
                    "building {}: footprint sides must be 1 to {MAX_SIDE} tiles, not [{w}, {h}]",
                    b.id
                ));
            }
            let capacity = b.capacity.unwrap_or(b.seats);
            if b.bed.is_some() && b.footprint != ONE_BY_ONE && capacity == 0 {
                return err(format!(
                    "building {}: a bed bigger than 1x1 needs a capacity, the number of places \
                     inside it (one sleeper otherwise lies on its own 1x1 tile)",
                    b.id
                ));
            }
            if b.outpost.as_ref().is_some_and(|o| o.pantry > 0 || o.barrel) && capacity == 0 {
                return err(format!(
                    "building {}: a pantry or barrel needs a capacity, the door it serves from",
                    b.id
                ));
            }
            if b.recipe.is_some() && capacity == 0 {
                return err(format!(
                    "building {}: a recipe needs a capacity, the door a crafter works through",
                    b.id
                ));
            }
            if b.spirit_seats > 0 && (b.spirit_seats > b.seats || b.chart.is_some()) {
                return err(format!(
                    "building {}: spirit_seats = {} must be at most its seats, on a study hall",
                    b.id, b.spirit_seats
                ));
            }
            if b.bath.is_some() && capacity == 0 {
                return err(format!(
                    "building {}: bath needs a capacity, the door a unit bathes through",
                    b.id
                ));
            }
            if b.healing.is_some() && capacity == 0 {
                return err(format!(
                    "building {}: healing needs a capacity, the door a unit heals through",
                    b.id
                ));
            }
            if b.chart.is_some() && capacity == 0 {
                return err(format!(
                    "building {}: chart needs a capacity, the door a scholar charts through",
                    b.id
                ));
            }
            let bonus_ok = |x: f32| x.is_finite() && x >= 1.0;
            if let Some(bed) = &b.bed
                && !(bonus_ok(bed.sleep_bonus) && bed.seek_tiles > 0)
            {
                return err(format!(
                    "building {}: bed needs sleep_bonus >= 1.0 and seek_tiles > 0",
                    b.id
                ));
            }
            if let Some(heat) = &b.heat
                && !(bonus_ok(heat.sleep_bonus) && heat.radius > 0 && heat.seek_tiles > 0)
            {
                return err(format!(
                    "building {}: heat needs radius > 0, sleep_bonus >= 1.0 and seek_tiles > 0",
                    b.id
                ));
            }
            if let Some(track) = &b.track {
                // Faster than walking, and no faster than the cost grid can express.
                if !(track.speed.is_finite() && track.speed > 1.0 && track.speed <= STRAIGHT as f32)
                {
                    return err(format!(
                        "building {}: track speed must be above 1.0 and at most {STRAIGHT}",
                        b.id
                    ));
                }
                if !b.passable {
                    return err(format!("building {}: a track must be passable", b.id));
                }
            }
            if !b.also_on.is_empty() && (!b.passable || b.footprint != [1, 1]) {
                return err(format!(
                    "building {}: also_on is only allowed on a passable 1x1 building",
                    b.id
                ));
            }
            if let Some(reach) = b.track.as_ref().and_then(|t| t.power_reach)
                && !(1..=4).contains(&reach)
            {
                return err(format!("building {}: track power_reach must be 1 to 4", b.id));
            }
            if let Some(beside) = &b.beside
                && beside.is_empty()
            {
                return err(format!("building {}: beside must name at least one terrain", b.id));
            }
            let orchard = match &b.orchard {
                None => None,
                Some(o) => Some(resolve_orchard(&b.id, o, resources)?),
            };
            let recipe = match &b.recipe {
                None => None,
                Some(r) => Some(resolve_recipe(&b.id, r, items)?),
            };
            if recipe.is_none() && !b.alt_recipe.is_empty() {
                return err(format!(
                    "building {}: an alt_recipe needs a [building.recipe], its first recipe",
                    b.id
                ));
            }
            let mut alt_recipes: Vec<AltRecipe> = Vec::new();
            for a in &b.alt_recipe {
                if a.id.trim().is_empty() {
                    return err(format!("building {}: an alt_recipe id must not be empty", b.id));
                }
                if alt_recipes.iter().any(|x| x.id == a.id) {
                    return err(format!(
                        "building {}: alt_recipe id {:?} listed twice",
                        b.id, a.id
                    ));
                }
                let raw = RawRecipe {
                    input: a
                        .input
                        .iter()
                        .map(|i| RawRecipeInput { item: i.item.clone(), count: i.count })
                        .collect(),
                    output: a.output.clone(),
                    output_count: a.output_count,
                    work: a.work,
                    modifier: a.modifier.clone(),
                    stock_limit: a.stock_limit,
                };
                alt_recipes.push(AltRecipe {
                    id: a.id.clone(),
                    recipe: resolve_recipe(&b.id, &raw, items)?,
                    unlocked_by: None,
                });
            }
            let farm = match &b.farm {
                None => None,
                Some(f) => Some(resolve_farm(&b.id, f, items)?),
            };
            let irrigation = match &b.irrigation {
                None => None,
                Some(i) => Some(resolve_irrigation(&b.id, i)?),
            };
            let aqueduct = match &b.aqueduct {
                None => None,
                Some(a) => Some(resolve_aqueduct(&b.id, a, b.passable, b.footprint)?),
            };
            let chi_regen = match &b.chi_regen {
                None => None,
                Some(c) => Some(resolve_chi_regen(&b.id, c)?),
            };
            let bath = match &b.bath {
                None => None,
                Some(c) => Some(resolve_bath(&b.id, c, needs)?),
            };
            let drink = match &b.drink {
                None => None,
                Some(d) => Some(resolve_drink(&b.id, d)?),
            };
            let healing = match &b.healing {
                None => None,
                Some(h) => Some(resolve_healing(&b.id, h, needs, items)?),
            };
            let power = match &b.power {
                None => None,
                Some(p) => Some(resolve_power(&b.id, p)?),
            };
            let chart = match &b.chart {
                None => None,
                Some(c) => Some(resolve_chart(&b.id, c, resources)?),
            };
            let archive = match &b.archive {
                None => None,
                Some(a) => Some(resolve_archive(&b.id, a, &halls, items)?),
            };
            let fuel = match &b.fuel {
                None => None,
                Some(f) => Some(resolve_fuel(&b.id, f, items)?),
            };
            let pickers = match &b.pickers {
                None => None,
                Some(p) => Some(resolve_pickers(&b.id, p, resources)?),
            };
            let hothouse = match &b.hothouse {
                None => None,
                Some(h) => {
                    if h.radius == 0 {
                        return err(format!("building {}: hothouse radius must be above 0", b.id));
                    }
                    if !(h.winter_growth.is_finite() && (0.0..=1.0).contains(&h.winter_growth)) {
                        return err(format!(
                            "building {}: hothouse winter_growth must be between 0 and 1",
                            b.id
                        ));
                    }
                    Some(HothouseDef { radius: h.radius, winter_growth: h.winter_growth })
                }
            };
            let aura = match &b.aura {
                None => None,
                Some(a) => Some(resolve_aura(
                    &format!("building {}", b.id),
                    a.radius,
                    a.heal,
                    a.chi_regen,
                    a.study,
                )?),
            };
            if b.landmark && b.endeavor {
                return err(format!("building {}: the endeavor's gate can't be a landmark", b.id));
            }
            let pai_sho = match &b.pai_sho {
                None => None,
                Some(p) => {
                    if !(1..=8).contains(&p.lotus_deals) {
                        return err(format!(
                            "building {}: pai_sho lotus_deals must be 1 to 8",
                            b.id
                        ));
                    }
                    if !(p.request_reward.is_finite() && (1.0..=4.0).contains(&p.request_reward)) {
                        return err(format!(
                            "building {}: pai_sho request_reward must be 1 to 4",
                            b.id
                        ));
                    }
                    Some(PaiShoDef { lotus_deals: p.lotus_deals, request_reward: p.request_reward })
                }
            };
            let tea_house = match &b.tea_house {
                None => None,
                Some(t) => Some(resolve_tea_house(&b.id, t, fuel.as_ref())?),
            };
            let chute = match &b.chute {
                None => None,
                Some(c) if c.reach == 0 => {
                    return err(format!("building {}: chute reach must be above 0", b.id));
                }
                Some(c) => Some(ChuteDef { reach: c.reach, drop: c.drop }),
            };
            let pair = match &b.pair {
                None => None,
                Some(_) if b.chute.is_some() => {
                    return err(format!("building {}: a pair and a chute both use its link", b.id));
                }
                Some(p) if p.reach == 0 || p.min_tiles > p.reach => {
                    return err(format!(
                        "building {}: pair reach must be above 0 and at least min_tiles",
                        b.id
                    ));
                }
                Some(p) => Some(PairDef { reach: p.reach, min_tiles: p.min_tiles }),
            };
            let outpost = match &b.outpost {
                None => None,
                Some(o) => Some(resolve_outpost(&b.id, o, items)?),
            };
            let glide = match (&b.glide, &b.lift) {
                (None, None) => None,
                (Some(_), Some(_)) => {
                    return err(format!("building {}: a glide and a lift can't both be set", b.id));
                }
                _ if b.pair.is_none() => {
                    return err(format!("building {}: a glide needs a pair", b.id));
                }
                (Some(g), None) | (None, Some(g))
                    if !(g.seconds.is_finite() && g.seconds >= 0.0)
                        || !(g.seconds_per_tile.is_finite() && g.seconds_per_tile >= 0.0) =>
                {
                    return err(format!(
                        "building {}: glide seconds and seconds_per_tile must be 0 or more",
                        b.id
                    ));
                }
                (Some(g), None) => Some(GlideDef {
                    seconds: g.seconds,
                    seconds_per_tile: g.seconds_per_tile,
                    loads: false,
                }),
                (None, Some(g)) => Some(GlideDef {
                    seconds: g.seconds,
                    seconds_per_tile: g.seconds_per_tile,
                    loads: true,
                }),
            };
            let balloon = match &b.balloon {
                None => None,
                Some(r) => Some(resolve_balloon(&b.id, r, pair.is_some(), fuel.as_ref())?),
            };
            let airship = match &b.airship {
                None => None,
                Some(r) => Some(resolve_airship(&b.id, r, fuel.as_ref())?),
            };
            if fuel.as_ref().is_some_and(|f| f.per_minute.is_none())
                && balloon.is_none()
                && airship.is_none()
            {
                return err(format!(
                    "building {}: fuel needs per_minute unless the building burns per flight or voyage",
                    b.id
                ));
            }
            let track = match &b.track {
                None => None,
                Some(d) => {
                    let tracks = buildings.iter().filter(|x| x.track.is_some()).count();
                    let Ok(index) = u8::try_from(tracks + 1) else {
                        return err(format!("building {}: at most 255 tracks", b.id));
                    };
                    Some(TrackDef {
                        speed: d.speed,
                        index,
                        power_reach: d.power_reach,
                        diagonal: d.diagonal,
                    })
                }
            };
            for (nation, name) in &b.names {
                if name.trim().is_empty() {
                    return err(format!(
                        "building {}: {} name must not be empty",
                        b.id,
                        nation.as_str()
                    ));
                }
            }
            if b.draw.is_some_and(|d| !(1..=16).contains(&d)) {
                return err(format!("building {}: draw must be 1 to 16", b.id));
            }
            buildings.push(BuildingDef {
                id: b.id,
                name: b.name,
                verb: b.verb,
                cost,
                work,
                passable: b.passable,
                footprint: (w, h),
                seats: b.seats,
                spirit_seats: b.spirit_seats,
                capacity,
                bed: b.bed.map(|d| BedDef { sleep_bonus: d.sleep_bonus, seek_tiles: d.seek_tiles }),
                heat: b.heat.map(|d| HeatDef {
                    radius: d.radius,
                    sleep_bonus: d.sleep_bonus,
                    seek_tiles: d.seek_tiles,
                }),
                track,
                orchard,
                recipe,
                alt_recipes,
                farm,
                irrigation,
                aqueduct,
                healing,
                chi_regen,
                bath,
                drink,
                power,
                chart,
                archive,
                uses_power: b.uses_power,
                draw: b.draw.unwrap_or(1),
                council: b.council,
                spirit_garden: b.spirit_garden,
                spirit_portal: b.spirit_portal,
                names: b.names,
                fuel,
                houses_beast: false,
                pickers,
                hothouse,
                tea_house,
                pai_sho,
                chute,
                pair,
                outpost,
                glide,
                balloon,
                airship,
                unlocked_by: None,
                seat_upgrades: Vec::new(),
                free_upgrade: None,
                shelter_upgrade: None,
                spirit_upgrade: None,
                vial_upgrade: None,
                endeavor: b.endeavor,
                beside: b.beside,
                on_biomes: b.on_biomes,
                also_on: b.also_on,
                boost_upgrade: None,
                heat_aura_upgrade: None,
                fuel_free_upgrade: None,
                automate_upgrade: None,
                bank_upgrade: None,
                aura,
                landmark: b.landmark,
            });
        }
        link_unlocks(&mut buildings, techs)?;
        link_upgrades(&mut buildings, techs)?;
        Ok(buildings)
    }
}

/// Checks a `[building.archive]`: `hall` names a building with seats, `copy_item` an item, and
/// every number is positive (#709).
fn resolve_archive(
    building: &str,
    a: &RawArchive,
    halls: &[(String, u32)],
    items: &[ItemDef],
) -> Result<ArchiveDef, DefsError> {
    let err =
        |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: archive {msg}")));
    let Some(hall) = halls.iter().position(|(id, _)| *id == a.hall) else {
        return err(&format!("hall names unknown building {:?}", a.hall));
    };
    if halls[hall].1 == 0 {
        return err(&format!("hall {:?} has no seats to add to", a.hall));
    }
    let Some(copy) = items.iter().position(|i| i.id == a.copy_item) else {
        return err(&format!("copy_item names unknown item {:?}", a.copy_item));
    };
    if items[copy].is_readable() {
        return err("copy_item must not be readable, or copies would be read back as knowledge");
    }
    if !(1..=8).contains(&a.seats) {
        return err("seats must be 1 to 8");
    }
    if a.radius == 0 || a.copy_points == 0 || a.stock_limit == 0 {
        return err("radius, copy_points and stock_limit must be above 0");
    }
    Ok(ArchiveDef {
        hall: BuildingId(hall as u16),
        seats: a.seats,
        radius: a.radius,
        copy_item: ItemId(copy as u16),
        copy_points: a.copy_points,
        stock_limit: a.stock_limit,
    })
}

/// Checks a `[building.orchard]` and links its resource. That the resource is renewable is
/// checked once the harvests are known (`Defs::validate`).
fn resolve_orchard(
    building: &str,
    o: &RawOrchard,
    resources: &[ResourceDef],
) -> Result<OrchardDef, DefsError> {
    let err = |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: {msg}")));
    let Some(plants) = resources.iter().position(|r| r.id == o.plants) else {
        return err(&format!("orchard plants unknown resource {:?}", o.plants));
    };
    let seconds_ok = |x: f32| x.is_finite() && x > 0.0;
    if o.radius == 0 || o.max_trees == 0 {
        return err("orchard needs radius > 0 and max_trees > 0");
    }
    if !(seconds_ok(o.plant_seconds) && seconds_ok(o.grow_seconds)) {
        return err("orchard plant_seconds and grow_seconds must be positive numbers");
    }
    if !(o.tend_boost.is_finite() && o.tend_boost >= 1.0) {
        return err("orchard tend_boost must be at least 1.0");
    }
    if o.spacing == 0 || o.spacing > o.radius {
        return err("orchard spacing must be between 1 and its radius");
    }
    Ok(OrchardDef {
        plants: ResourceId(plants as u16),
        radius: o.radius,
        max_trees: o.max_trees,
        plant_seconds: o.plant_seconds,
        grow_seconds: o.grow_seconds,
        tend_boost: o.tend_boost,
        spacing: o.spacing,
        auto_pick: o.auto_pick,
    })
}

/// Checks a `[building.recipe]` and links its items (issue #124).
fn resolve_pickers(
    building: &str,
    p: &RawPickers,
    resources: &[ResourceDef],
) -> Result<PickersDef, DefsError> {
    let err =
        |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: pickers {msg}")));
    if p.resources.is_empty() {
        return err("must name at least one resource");
    }
    let mut ids = Vec::new();
    for r in &p.resources {
        let Some(i) = resources.iter().position(|d| d.id == *r) else {
            return err(&format!("names unknown resource {r:?}"));
        };
        ids.push(ResourceId(i as u16));
    }
    if p.radius == 0 {
        return err("radius must be above 0");
    }
    if !(p.pick_seconds.is_finite() && p.pick_seconds > 0.0) {
        return err("pick_seconds must be above 0");
    }
    if p.eat_every < 2 {
        return err("eat_every must be at least 2");
    }
    let ticks = (p.pick_seconds * crate::world::TICKS_PER_SECOND as f32).round().max(1.0);
    Ok(PickersDef {
        resources: ids,
        radius: p.radius,
        pick_ticks: ticks as u32,
        eat_every: p.eat_every,
    })
}

fn resolve_fuel(building: &str, f: &RawFuel, items: &[ItemDef]) -> Result<FuelDef, DefsError> {
    let err =
        |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: fuel {msg}")));
    let names: Vec<&String> = match (&f.item, &f.items) {
        (Some(one), None) => vec![one],
        (None, Some(list)) if list.len() >= 2 => list.iter().collect(),
        (None, Some(_)) => return err("items must list at least two items; use item for one"),
        _ => return err("needs exactly one of item and items"),
    };
    let mut ids: Vec<ItemId> = Vec::new();
    for name in names {
        let Some(item) = items.iter().position(|d| d.id == *name) else {
            return err(&format!("names unknown item {name:?}"));
        };
        let id = ItemId(item as u16);
        if ids.contains(&id) {
            return err(&format!("lists item {name:?} twice"));
        }
        ids.push(id);
    }
    if f.bunker == 0 {
        return err("bunker must be at least 1");
    }
    if f.per_minute.is_some_and(|m| !(m.is_finite() && m > 0.0)) {
        return err("per_minute must be above 0");
    }
    let micros_per_tick = f.per_minute.map_or(0, |m| {
        let per_tick =
            f64::from(m) * FUEL_MICROS as f64 / (60.0 * f64::from(crate::world::TICKS_PER_SECOND));
        (per_tick.round() as u64).max(1)
    });
    Ok(FuelDef {
        item: ids[0],
        items: ids,
        bunker: f.bunker,
        per_minute: f.per_minute,
        micros_per_tick,
    })
}

fn resolve_tea_house(
    building: &str,
    t: &RawTeaHouse,
    fuel: Option<&FuelDef>,
) -> Result<TeaHouseDef, DefsError> {
    let err =
        |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: tea_house {msg}")));
    if fuel.is_none_or(|f| f.per_minute.is_none()) {
        return err("needs a [building.fuel] with per_minute: the herbs it burns open it");
    }
    if !(t.extra_stay_minutes.is_finite() && t.extra_stay_minutes >= 0.0) {
        return err("extra_stay_minutes must be 0 or more");
    }
    if !(t.draw.is_finite() && (0.0..=1.0).contains(&t.draw)) {
        return err("draw must be between 0 and 1");
    }
    if t.extra_deals == 0 && t.extra_stay_minutes == 0.0 && t.draw == 0.0 {
        return err("must give something: extra_deals, extra_stay_minutes or draw");
    }
    Ok(TeaHouseDef {
        extra_deals: t.extra_deals,
        extra_stay_minutes: t.extra_stay_minutes,
        draw: t.draw,
    })
}

fn resolve_balloon(
    building: &str,
    r: &RawBalloon,
    paired: bool,
    fuel: Option<&FuelDef>,
) -> Result<BalloonDef, DefsError> {
    let err =
        |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: balloon {msg}")));
    if !paired {
        return err("needs a [building.pair]: it flies to its partner");
    }
    if r.load == 0 || r.hold < r.load {
        return err("load must be at least 1 and no more than hold");
    }
    // A carrier that burns fuel needs a bunker that holds a flight's worth; one that runs free
    // (fuel_per_flight 0) needs none.
    match fuel {
        Some(fuel) if r.fuel_per_flight > fuel.bunker => {
            return err("fuel_per_flight must fit the bunker");
        }
        None if r.fuel_per_flight > 0 => {
            return err("needs a [building.fuel] bunker to burn from");
        }
        _ => {}
    }
    if !(r.wait_seconds.is_finite() && r.wait_seconds > 0.0) {
        return err("wait_seconds must be above 0");
    }
    if !(r.tiles_per_second.is_finite() && r.tiles_per_second > 0.0) {
        return err("tiles_per_second must be above 0");
    }
    Ok(BalloonDef {
        load: r.load,
        hold: r.hold,
        wait_ticks: (f64::from(r.wait_seconds) * f64::from(crate::world::TICKS_PER_SECOND)).round()
            as u64,
        tiles_per_second: r.tiles_per_second,
        fuel_per_flight: r.fuel_per_flight,
        light_only: r.light_only,
    })
}

/// Checks a `[building.airship]` (#758): a bunker to burn from, a crew of at least 1, a hold
/// above 0, between 1 and `MAX_VOYAGE_DEALS` deals, a positive trip time, and a
/// `fuel_per_voyage` the bunker can hold.
fn resolve_airship(
    building: &str,
    r: &RawAirship,
    fuel: Option<&FuelDef>,
) -> Result<AirshipDef, DefsError> {
    let err =
        |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: airship {msg}")));
    let Some(fuel) = fuel else { return err("needs a [building.fuel] bunker to burn from") };
    if r.crew == 0 {
        return err("crew must be at least 1");
    }
    if r.hold == 0 {
        return err("hold must be above 0");
    }
    if r.deals == 0 || usize::from(r.deals) > MAX_VOYAGE_DEALS {
        return err(&format!("deals must be from 1 to {MAX_VOYAGE_DEALS}"));
    }
    if !(r.away_minutes.is_finite() && r.away_minutes > 0.0 && r.away_minutes <= 600.0) {
        return err("away_minutes must be in (0, 600]");
    }
    if r.fuel_per_voyage == 0 || r.fuel_per_voyage > fuel.bunker {
        return err("fuel_per_voyage must be at least 1 and fit the bunker");
    }
    let ticks = f64::from(r.away_minutes) * 60.0 * f64::from(crate::world::TICKS_PER_SECOND);
    Ok(AirshipDef {
        crew: r.crew,
        hold: r.hold,
        deals: r.deals,
        away_ticks: (ticks.round() as u64).max(1),
        fuel_per_voyage: r.fuel_per_voyage,
    })
}

fn resolve_outpost(
    building: &str,
    o: &RawOutpost,
    items: &[ItemDef],
) -> Result<OutpostDef, DefsError> {
    let err =
        |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: outpost {msg}")));
    let mut pantry_items: Vec<ItemId> = Vec::new();
    for name in &o.pantry_items {
        let Some(item) = items.iter().position(|d| &d.id == name) else {
            return err(&format!("names unknown item {name:?}"));
        };
        let item = ItemId(item as u16);
        if pantry_items.contains(&item) {
            return err(&format!("lists pantry item {name:?} twice"));
        }
        pantry_items.push(item);
    }
    if (o.pantry == 0) != pantry_items.is_empty() {
        return err("needs both a pantry size and pantry_items, or neither");
    }
    if o.far_from_stores == 0 && o.pantry == 0 && !o.barrel {
        return err("must set far_from_stores, a pantry or a barrel");
    }
    Ok(OutpostDef {
        far_from_stores: o.far_from_stores,
        pantry: o.pantry,
        pantry_items,
        barrel: o.barrel,
    })
}

fn resolve_recipe(
    building: &str,
    r: &RawRecipe,
    items: &[ItemDef],
) -> Result<RecipeDef, DefsError> {
    let err =
        |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: recipe {msg}")));
    // `input = []` is allowed (issue #373): a source recipe, like the Mine Shaft's stone cut
    // from the rock it's built against, with nothing to fetch.
    let mut inputs = Vec::new();
    for i in &r.input {
        let Some(item) = items.iter().position(|d| d.id == i.item) else {
            return err(&format!("unknown input item {:?}", i.item));
        };
        if i.count == 0 {
            return err("input count must be positive");
        }
        if inputs.iter().any(|existing: &CostItem| existing.item.0 as usize == item) {
            return err(&format!("input item {:?} listed twice", i.item));
        }
        inputs.push(CostItem { item: ItemId(item as u16), count: i.count });
    }
    let Some(output) = items.iter().position(|d| d.id == r.output) else {
        return err(&format!("unknown output item {:?}", r.output));
    };
    if r.output_count == 0 {
        return err("output_count must be positive");
    }
    if !(r.work.is_finite() && r.work > 0.0) {
        return err("work must be a positive number");
    }
    if let Some(m) = &r.modifier
        && !Modifiers::NAMES.contains(&m.as_str())
    {
        return err(&format!("unknown modifier {m:?}"));
    }
    Ok(RecipeDef {
        inputs,
        output: CostItem { item: ItemId(output as u16), count: r.output_count },
        work: r.work,
        modifier: r.modifier.clone(),
        stock_limit: r.stock_limit,
    })
}

/// Checks a `[building.farm]` and links its crop item.
fn resolve_farm(building: &str, f: &RawFarm, items: &[ItemDef]) -> Result<FarmDef, DefsError> {
    let err = |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: {msg}")));
    let Some(crop) = items.iter().position(|i| i.id == f.crop) else {
        return err(&format!("farm crop is unknown item {:?}", f.crop));
    };
    if f.harvest_count == 0 {
        return err("farm harvest_count must be at least 1");
    }
    let seconds_ok = |x: f32| x.is_finite() && x > 0.0;
    if !(seconds_ok(f.sow_seconds) && seconds_ok(f.grow_seconds) && seconds_ok(f.reap_seconds)) {
        return err("farm sow_seconds, grow_seconds and reap_seconds must be positive numbers");
    }
    if !(f.crop_growth.is_finite() && f.crop_growth > 0.0) {
        return err("farm crop_growth must be a positive number");
    }
    Ok(FarmDef {
        crop: ItemId(crop as u16),
        harvest_count: f.harvest_count,
        sow_seconds: f.sow_seconds,
        grow_seconds: f.grow_seconds,
        reap_seconds: f.reap_seconds,
        crop_growth: f.crop_growth,
    })
}

/// Checks a `[building.irrigation]`.
fn resolve_irrigation(building: &str, i: &RawIrrigation) -> Result<IrrigationDef, DefsError> {
    let err = |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: {msg}")));
    if i.radius == 0 {
        return err("irrigation needs radius > 0");
    }
    if !(i.growth_boost.is_finite() && i.growth_boost >= 1.0) {
        return err("irrigation growth_boost must be at least 1.0");
    }
    Ok(IrrigationDef { radius: i.radius, growth_boost: i.growth_boost })
}

/// Checks a `[building.aqueduct]` (#755): a passable 1x1 (a line of it never blocks a route),
/// at least one source terrain, each fresh water, a radius above 0 and a boost of at least 1.0.
fn resolve_aqueduct(
    building: &str,
    a: &RawAqueduct,
    passable: bool,
    footprint: [u8; 2],
) -> Result<AqueductDef, DefsError> {
    let err = |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: {msg}")));
    if !passable || footprint != [1, 1] {
        return err("aqueduct must be a passable 1x1 building");
    }
    if a.source.is_empty() {
        return err("aqueduct needs at least one source terrain");
    }
    if a.source.iter().any(|t| !t.is_fresh()) {
        return err("aqueduct source must be fresh water (river, lake, ford or canal)");
    }
    if a.irrigation_radius == 0 {
        return err("aqueduct needs irrigation_radius > 0");
    }
    if !(a.growth_boost.is_finite() && a.growth_boost >= 1.0) {
        return err("aqueduct growth_boost must be at least 1.0");
    }
    Ok(AqueductDef {
        source: a.source.clone(),
        irrigation_radius: a.irrigation_radius,
        growth_boost: a.growth_boost,
    })
}

/// Checks a `[building.power]` (issue #428): `radius` must be at least 1 tile, and `boost` must
/// be above 1.0 (otherwise it wouldn't be a power source at all) and at most
/// `research::MAX_MULTIPLIER`, the same ceiling a tech's own modifier multiplier has.
fn resolve_power(building: &str, p: &RawPower) -> Result<PowerDef, DefsError> {
    let err = |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: {msg}")));
    if p.radius == 0 {
        return err("power needs radius >= 1");
    }
    if !(p.boost.is_finite() && p.boost > 1.0 && p.boost <= MAX_MULTIPLIER) {
        return err(&format!("power boost must be in (1.0, {MAX_MULTIPLIER}]"));
    }
    Ok(PowerDef {
        radius: p.radius,
        boost: p.boost,
        boost_millis: (p.boost * 1000.0).round() as u32,
    })
}

/// Checks a `[building.chart]` (issue #402): every `finds` id must be a resource that is
/// actually `buried` (the same rule `Effect::Reveal` uses), and `minutes` and `range` must be
/// positive.
fn resolve_chart(
    building: &str,
    c: &RawChart,
    resources: &[ResourceDef],
) -> Result<ChartDef, DefsError> {
    let err =
        |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: chart {msg}")));
    if c.finds.is_empty() {
        return err("needs at least one resource to find");
    }
    let mut finds = Vec::with_capacity(c.finds.len());
    for n in &c.finds {
        let Some(i) = resources.iter().position(|r| r.id == *n) else {
            return err(&format!("unknown resource {n:?}"));
        };
        if !resources[i].buried {
            return err(&format!("finds {n:?}, which is never buried"));
        }
        finds.push(ResourceId(i as u16));
    }
    if !(c.minutes.is_finite() && c.minutes > 0.0) {
        return err("minutes must be a positive number");
    }
    if c.range == 0 {
        return err("range must be at least 1");
    }
    Ok(ChartDef { finds, minutes: c.minutes, range: c.range })
}

/// Checks a `[building.healing]` (issue #375): `seek_below` and `stop_at` must sit inside the
/// health meter in that order, `regen_per_minute` must beat the passive rate everyone already
/// gets (`needs.health.regen_per_minute`), and `modifier`, if named, must be a real nation
/// modifier.
fn resolve_healing(
    building: &str,
    h: &RawHealing,
    needs: &NeedsSettings,
    items: &[ItemDef],
) -> Result<HealingDef, DefsError> {
    let err = |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: {msg}")));
    let max = needs.health.max;
    if !(h.seek_below.is_finite() && h.seek_below > 0.0 && h.seek_below <= max) {
        return err(&format!("healing seek_below must be in (0, {max}]"));
    }
    if !(h.stop_at.is_finite() && h.stop_at > h.seek_below && h.stop_at <= max) {
        return err("healing stop_at must be above seek_below and at most health.max");
    }
    if !(h.regen_per_minute.is_finite() && h.regen_per_minute > needs.health.regen_per_minute) {
        return err(&format!(
            "healing regen_per_minute must be above needs.toml's base regen ({})",
            needs.health.regen_per_minute
        ));
    }
    if let Some(m) = &h.modifier
        && !Modifiers::NAMES.contains(&m.as_str())
    {
        return err(&format!("healing has an unknown modifier {m:?}"));
    }
    if !(h.sickness_rate.is_finite() && h.sickness_rate > 1.0) {
        return err("healing sickness_rate must be above 1");
    }
    let vial_item = match &h.vial_item {
        None => None,
        Some(id) => match items.iter().position(|i| i.id == *id) {
            Some(i) => Some(ItemId(i as u16)),
            None => return err(&format!("healing vial_item names unknown item {id:?}")),
        },
    };
    if vial_item.is_some() {
        if !(1..=20).contains(&h.vial_stock) {
            return err("healing vial_stock must be 1 to 20");
        }
        if !(h.revive_to.is_finite() && h.revive_to > 0.0 && h.revive_to <= max) {
            return err(&format!("healing revive_to must be in (0, {max}]"));
        }
        if h.vials_per_year > 4 {
            return err("healing vials_per_year must be 0 to 4");
        }
    } else if h.vials_per_year > 0 || h.vial_stock > 0 || h.revive_to != 0.0 {
        return err("healing vials_per_year, vial_stock and revive_to need a vial_item");
    }
    Ok(HealingDef {
        seek_below: h.seek_below,
        regen_per_minute: h.regen_per_minute,
        stop_at: h.stop_at,
        modifier: h.modifier.clone(),
        sickness_rate: h.sickness_rate,
        vials_per_year: h.vials_per_year,
        vial_item,
        vial_stock: h.vial_stock,
        revive_to: h.revive_to,
    })
}

/// Checks a `[building.drink]` (#431): a capacity of at least 1, and refill rates that are
/// finite and not negative (whose season ids `Defs` checks once seasons load).
fn resolve_drink(building: &str, d: &RawDrink) -> Result<DrinkDef, DefsError> {
    let err = |msg: &str| Err(DefsError(format!("building {building}: {msg}")));
    if d.capacity == 0 {
        return err("drink capacity must be at least 1");
    }
    if d.refill_per_minute.values().any(|r| !(r.is_finite() && *r >= 0.0)) {
        return err("drink refill_per_minute rates must be 0 or more");
    }
    Ok(DrinkDef {
        fresh: d.fresh,
        capacity: d.capacity,
        refill_per_minute: d.refill_per_minute.clone(),
    })
}

/// Checks a `[building.chi_regen]` (#741): radius 1 to 12, factor above 1 and at most
/// `MAX_AURA`, and at least one season (whose ids `Defs` checks once seasons load).
fn resolve_chi_regen(building: &str, c: &RawChiRegen) -> Result<ChiRegenDef, DefsError> {
    let err = |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: {msg}")));
    if !(1..=12).contains(&c.radius) {
        return err("chi_regen radius must be 1 to 12");
    }
    if !(c.factor.is_finite() && c.factor > 1.0 && c.factor <= MAX_AURA) {
        return err(&format!("chi_regen factor must be above 1 and at most {MAX_AURA}"));
    }
    if c.seasons.is_empty() {
        return err("chi_regen needs at least one season");
    }
    Ok(ChiRegenDef { radius: c.radius, factor: c.factor, seasons: c.seasons.clone() })
}

/// Checks a `[building.bath]` (#741): the threshold inside the energy meter, and every time
/// positive.
fn resolve_bath(building: &str, b: &RawBath, needs: &NeedsSettings) -> Result<BathDef, DefsError> {
    let err = |msg: &str| Err(DefsError(format!("buildings.toml: building {building}: {msg}")));
    if !(b.seek_energy_below.is_finite()
        && b.seek_energy_below > 0.0
        && b.seek_energy_below <= needs.max())
    {
        return err("bath seek_energy_below must be inside the energy meter");
    }
    if !(1..=100).contains(&b.seek_tiles) {
        return err("bath seek_tiles must be 1 to 100");
    }
    for (name, v) in [
        ("minutes", b.minutes),
        ("warm_minutes", b.warm_minutes),
        ("cooldown_minutes", b.cooldown_minutes),
    ] {
        if !(v.is_finite() && v > 0.0) {
            return err(&format!("bath {name} must be positive"));
        }
    }
    Ok(BathDef {
        seek_energy_below: b.seek_energy_below,
        seek_tiles: b.seek_tiles,
        minutes: b.minutes,
        warm_minutes: b.warm_minutes,
        cooldown_minutes: b.cooldown_minutes,
    })
}

/// Resolves every tech's `unlocks.buildings` into `BuildingDef::unlocked_by`: the building must
/// exist and be unlocked by no other tech. Unlike abilities, a building isn't owned by one
/// nation, so any tech (shared or a nation's own) may unlock any building.
fn link_unlocks(buildings: &mut [BuildingDef], techs: &[TechDef]) -> Result<(), DefsError> {
    for (t, tech) in techs.iter().enumerate() {
        let err =
            |msg: String| Err(DefsError(format!("tech {}: unlocks.buildings: {msg}", tech.id)));
        for name in &tech.unlocks.buildings {
            let Some(b) = buildings.iter_mut().find(|b| b.id == *name) else {
                return err(format!("unknown building {name:?}"));
            };
            if b.endeavor {
                return err(format!("{name:?} is the endeavor's; the signs open it, not a tech"));
            }
            if let Some(other) = b.unlocked_by {
                return if other == TechId(t as u16) {
                    err(format!("{name:?} listed twice"))
                } else {
                    err(format!(
                        "{name:?} is already unlocked by {:?}; a building has one tech",
                        techs[other.0 as usize].id
                    ))
                };
            }
            b.unlocked_by = Some(TechId(t as u16));
        }
    }
    Ok(())
}

/// Resolves every tech's `unlocks.upgrades` into `BuildingDef::seat_upgrades` and
/// `AltRecipe::unlocked_by`. Runs after `link_unlocks`, so a building's `unlocked_by` is known: a
/// nation tech may only upgrade a building its own nation can reach. Each upgrade names exactly
/// one property, the building must already have it, and each (building, property) pair has at
/// most one tech.
fn link_upgrades(buildings: &mut [BuildingDef], techs: &[TechDef]) -> Result<(), DefsError> {
    for (t, tech) in techs.iter().enumerate() {
        let err =
            |msg: String| Err(DefsError(format!("tech {}: unlocks.upgrades: {msg}", tech.id)));
        for up in &tech.unlocks.upgrades {
            if up.item.is_some() {
                // An item upgrade: `jobs::resolve_item_upgrades` checks it.
                if !up.building.is_empty() {
                    return err(format!(
                        "{:?} names both an item and a building; give one",
                        up.building
                    ));
                }
                continue;
            }
            if up.stands_for.is_some() {
                return err("`stands_for` is an item upgrade's property".into());
            }
            let name = &up.building;
            let Some(b) = buildings.iter_mut().find(|b| b.id == *name) else {
                return err(format!("unknown building {name:?}"));
            };
            let named = [up.seats, up.recipe.as_ref().map(|_| 0), up.free.map(|_| 0), up.shelter]
                .iter()
                .filter(|n| n.is_some())
                .count()
                + [up.boost.is_some(), up.aura.is_some(), up.fuel_free.is_some()]
                    .iter()
                    .filter(|&&n| n)
                    .count()
                + usize::from(up.automate.is_some())
                + usize::from(up.bank.is_some())
                + usize::from(up.spirit_seats.is_some())
                + usize::from(up.vials_per_year.is_some());
            if named != 1 {
                return err(format!(
                    "{name:?} must name exactly one property: seats, recipe, free, shelter, \
                     boost, aura, fuel_free, automate, bank, spirit_seats or \
                     vials_per_year"
                ));
            }
            if let Some(n) = tech.nation {
                let reach = b.unlocked_by.map(|u| techs[u.0 as usize].nation);
                if matches!(reach, Some(Some(other)) if other != n) {
                    return err(format!("{name:?} is another nation's building"));
                }
            }
            if let Some(seats) = up.seats {
                if b.seats == 0 {
                    return err(format!("{name:?} has no seats to add to"));
                }
                if !(1..=8).contains(&seats) {
                    return err(format!("seats = {seats} must be 1 to 8"));
                }
                if let Some(&(other, _)) = b.seat_upgrades.first() {
                    return err(format!(
                        "{name:?} seats are already upgraded by {:?}; a property has one tech",
                        techs[other.0 as usize].id
                    ));
                }
                b.seat_upgrades.push((TechId(t as u16), seats));
            }
            let taken = |other: TechId, what: &str| {
                err(format!(
                    "{name:?} {what} is already upgraded by {:?}; a property has one tech",
                    techs[other.0 as usize].id
                ))
            };
            if let Some(free) = up.free {
                if !free {
                    return err(format!("{name:?}: free can only be true"));
                }
                if b.cost.is_empty() {
                    return err(format!("{name:?} has no cost to make free"));
                }
                if let Some(other) = b.free_upgrade {
                    return taken(other, "free");
                }
                b.free_upgrade = Some(TechId(t as u16));
            }
            if let Some(a) = up.aura {
                if b.heat.is_none() {
                    return err(format!("{name:?} is no heat source; aura needs [building.heat]"));
                }
                let what = format!("tech {}: unlocks.upgrades: {name:?}", tech.id);
                let aura = resolve_aura(&what, 1, a.heal, a.chi_regen, a.study)?;
                if let Some((other, _)) = b.heat_aura_upgrade {
                    return taken(other, "aura");
                }
                b.heat_aura_upgrade = Some((TechId(t as u16), aura));
            }
            if let Some(free) = up.fuel_free {
                if !free {
                    return err(format!("{name:?}: fuel_free can only be true"));
                }
                if b.fuel.is_none() {
                    return err(format!("{name:?} has no [building.fuel] to make free"));
                }
                if b.heat.is_some() {
                    return err(format!("{name:?}: fuel_free can't go on a heat source"));
                }
                if let Some(other) = b.fuel_free_upgrade {
                    return taken(other, "fuel_free");
                }
                b.fuel_free_upgrade = Some(TechId(t as u16));
            }
            if let Some(a) = &up.automate {
                if b.power.is_none() {
                    return err(format!(
                        "{name:?} is no power source; automate needs [building.power]"
                    ));
                }
                if !(a.rate.is_finite() && (0.1..=1.0).contains(&a.rate)) {
                    return err(format!("automate rate = {} must be 0.1 to 1.0", a.rate));
                }
                if !(1..=8).contains(&a.radius) {
                    return err(format!("automate radius = {} must be 1 to 8", a.radius));
                }
                if let Some((other, _)) = &b.automate_upgrade {
                    return taken(*other, "automate");
                }
                if a.crew > 8 || (a.crew > 0) != (a.per_crew > 0) {
                    return err(format!(
                        "automate crew = {} and per_crew = {} must both be set (crew at most 8)",
                        a.crew, a.per_crew
                    ));
                }
                if a.crew > 0 && a.capacity == 0 {
                    return err("a crewed automate yard needs a capacity".to_owned());
                }
                let def = AutomateDef {
                    rate: a.rate,
                    radius: a.radius,
                    beside: a.beside.clone(),
                    capacity: a.capacity,
                    crew: a.crew,
                    per_crew: a.per_crew,
                    crew_tier: a.crew_tier,
                };
                b.automate_upgrade = Some((TechId(t as u16), def));
            }
            if let Some(bank) = &up.bank {
                if b.power.is_none() {
                    return err(format!(
                        "{name:?} is no power source; bank needs [building.power]"
                    ));
                }
                if bank.beside.is_empty() {
                    return err(format!("{name:?}: bank beside must name at least one terrain"));
                }
                if !(1..=12).contains(&bank.radius) {
                    return err(format!("bank radius = {} must be 1 to 12", bank.radius));
                }
                if let Some((other, _)) = b.bank_upgrade {
                    return taken(other, "bank");
                }
                b.bank_upgrade = Some((
                    TechId(t as u16),
                    BankDef { beside: bank.beside.clone(), radius: bank.radius },
                ));
            }
            if let Some(boost) = up.boost {
                if b.power.is_none() {
                    return err(format!(
                        "{name:?} is no power source; boost needs [building.power]"
                    ));
                }
                if !(boost.is_finite() && (1.0..=4.0).contains(&boost)) {
                    return err(format!("boost = {boost} must be 1.0 to 4"));
                }
                if let Some((other, ..)) = b.boost_upgrade {
                    return taken(other, "boost");
                }
                b.boost_upgrade = Some((TechId(t as u16), boost, (boost * 1000.0).round() as u32));
            }
            if let Some(n) = up.spirit_seats {
                if b.seats == 0 || b.chart.is_some() {
                    return err(format!("{name:?} has no study seats for a fox spirit"));
                }
                if !(1..=4).contains(&n) || b.spirit_seats + n > b.seats {
                    return err(format!(
                        "spirit_seats = {n} must be 1 to 4, and with the building's own at most \
                         its seats"
                    ));
                }
                if let Some((other, _)) = b.spirit_upgrade {
                    return taken(other, "spirit_seats");
                }
                b.spirit_upgrade = Some((TechId(t as u16), n));
            }
            if let Some(n) = up.vials_per_year {
                if !b.healing.as_ref().is_some_and(|h| h.vial_item.is_some()) {
                    return err(format!("{name:?} has no vial_item to fill"));
                }
                if !(1..=4).contains(&n) {
                    return err(format!("vials_per_year = {n} must be 1 to 4"));
                }
                if let Some((other, _)) = b.vial_upgrade {
                    return taken(other, "vials_per_year");
                }
                b.vial_upgrade = Some((TechId(t as u16), n));
            }
            if let Some(radius) = up.shelter {
                if !(1..=12).contains(&radius) {
                    return err(format!("shelter = {radius} must be 1 to 12"));
                }
                if let Some((other, _)) = b.shelter_upgrade {
                    return taken(other, "shelter");
                }
                b.shelter_upgrade = Some((TechId(t as u16), radius));
            }
            if let Some(id) = &up.recipe {
                let Some(alt) = b.alt_recipes.iter_mut().find(|a| a.id == *id) else {
                    return err(format!("{name:?} has no alt_recipe {id:?}"));
                };
                if let Some(other) = alt.unlocked_by {
                    return err(format!(
                        "{name:?} recipe {id:?} is already upgraded by {:?}; a property has one \
                         tech",
                        techs[other.0 as usize].id
                    ));
                }
                alt.unlocked_by = Some(TechId(t as u16));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::defs::{Defs, DefsError, Terrain};
    use crate::nation::Nation;

    use super::{BuildingDef, BuildingsFile};

    #[test]
    fn bundled_buildings_are_valid() {
        let defs = Defs::bundled();
        assert!(!defs.buildings.is_empty());
        let bed = defs.building_id("bed").expect("starter building");
        let def = defs.building(bed);
        assert!(def.work > 0.0);
        assert!(!def.cost.is_empty());
    }

    #[test]
    fn study_hall_has_seats_and_a_name_per_nation() {
        let defs = Defs::bundled();
        let hall = defs.building_id("study_hall").expect("study hall");
        let def = defs.building(hall);
        assert!(def.seats > 0);
        // Capacity defaults to seats (#226): places inside are the hall's seats.
        assert_eq!(def.capacity, def.seats);
        for n in Nation::ALL {
            assert_ne!(def.display_name(n), def.name, "{n:?} should have its own name");
        }
    }

    #[test]
    fn capacity_defaults_to_seats_but_may_be_set_on_its_own() {
        let one = |extra: &str| {
            format!(
                "[[building]]\nid = \"hall\"\nname = \"Hall\"\nverb = \"Build\"\nwork = 1.0\n\
                 passable = false\nseats = 2\n{extra}\n"
            )
        };
        assert_eq!(resolve(&one("")).unwrap()[0].capacity, 2, "defaults to seats");
        assert_eq!(resolve(&one("capacity = 5")).unwrap()[0].capacity, 5, "an explicit value wins");
        assert_eq!(resolve(&one("capacity = 0")).unwrap()[0].capacity, 0);
        // A building with no seats at all has no capacity either, by default.
        let defs = Defs::bundled();
        let bed = defs.building(defs.building_id("bed").unwrap());
        assert_eq!(bed.capacity, 0);
    }

    #[test]
    fn a_building_without_nation_names_falls_back_to_its_plain_name() {
        let defs = Defs::bundled();
        let bed = defs.building_id("bed").unwrap();
        let def = defs.building(bed);
        assert_eq!(def.seats, 0);
        for n in Nation::ALL {
            assert_eq!(def.display_name(n), def.name);
        }
    }

    #[test]
    fn beds_and_campfires_are_data() {
        let defs = Defs::bundled();
        let bed = defs.building(defs.building_id("bed").unwrap());
        let bedding = bed.bed.expect("a bed is a bed");
        assert!(bed.passable, "a unit lies on its bed");
        assert!(bedding.sleep_bonus > 1.0 && bedding.seek_tiles > 0);
        assert!(bed.heat.is_none());
        let fire = defs.building(defs.building_id("campfire").unwrap());
        let heat = fire.heat.expect("a campfire keeps a fire");
        assert!(fire.bed.is_none() && heat.sleep_bonus > 1.0);
        // The nation's `heating` modifier scales the reach, never below one tile.
        assert_eq!(heat.radius_for(1.0), heat.radius);
        assert!(heat.radius_for(2.5) > heat.radius);
        assert_eq!(heat.radius_for(0.01), 1);
    }

    #[test]
    fn bed_and_heat_numbers_are_validated() {
        let one = |extra: &str| {
            format!(
                "[[building]]\nid = \"hut\"\nname = \"Hut\"\nverb = \"Build\"\nwork = 1.0\n\
                 passable = true\n{extra}\n\
                 [[building]]\nid = \"campfire\"\nname = \"Campfire\"\nverb = \"Build\"\n\
                 work = 1.0\npassable = true\n"
            )
        };
        resolve(&one("[building.bed]\nsleep_bonus = 1.2\nseek_tiles = 5")).unwrap();
        let weak = resolve(&one("[building.bed]\nsleep_bonus = 0.5\nseek_tiles = 5"));
        assert!(weak.unwrap_err().0.contains("bed needs"));
        let none = resolve(&one("[building.bed]\nsleep_bonus = 1.2\nseek_tiles = 0"));
        assert!(none.unwrap_err().0.contains("bed needs"));
        let tiny = resolve(&one("[building.heat]\nradius = 0\nsleep_bonus = 1.2\nseek_tiles = 5"));
        assert!(tiny.unwrap_err().0.contains("heat needs"));
    }

    #[test]
    fn footprints_default_to_one_tile_and_are_validated() {
        let defs = Defs::bundled();
        // #214 turns sizes on for these; the rest stay 1x1.
        let big = [
            "study_hall",
            "orchard",
            "windmill",
            "bison_stable",
            "forge",
            "brick_kiln",
            "smelter",
            "steam_engine",
            "lightning_station",
        ];
        for id in big {
            let def = defs.building(defs.building_id(id).unwrap());
            assert_eq!(def.footprint, (2, 2), "{id}");
        }
        for id in ["bed", "campfire", "earth_wall", "rail", "wind_turbine", "igloo"] {
            let def = defs.building(defs.building_id(id).unwrap());
            assert_eq!(def.footprint, (1, 1), "{id}");
        }
        // The endeavor's gate (#236) is the one building already full size.
        let gate = defs.building(defs.building_id("harmony_gate").unwrap());
        assert_eq!(gate.footprint, (4, 4));
        let one = |extra: &str| {
            format!(
                "[[building]]\nid = \"hall\"\nname = \"Hall\"\nverb = \"Build\"\nwork = 1.0\n\
                 passable = false\n{extra}\n"
            )
        };
        assert_eq!(resolve(&one("footprint = [2, 3]")).unwrap()[0].footprint, (2, 3));
        assert_eq!(resolve(&one("footprint = [4, 1]")).unwrap()[0].footprint, (4, 1));
        for bad in ["[0, 1]", "[1, 0]", "[5, 2]", "[2, 5]"] {
            let r = resolve(&one(&format!("footprint = {bad}")));
            assert!(r.unwrap_err().0.contains("footprint sides"), "{bad}");
        }
        let bed = "[building.bed]\nsleep_bonus = 1.2\nseek_tiles = 5";
        resolve(&one(&format!("footprint = [1, 1]\n{bed}"))).unwrap();
        // Bigger than 1x1 needs a capacity (#227): the number of sleeping places inside it.
        let big_bed = resolve(&one(&format!("footprint = [2, 1]\n{bed}")));
        assert!(big_bed.unwrap_err().0.contains("needs a capacity"));
        let big_bed_with_capacity =
            resolve(&one(&format!("footprint = [2, 1]\ncapacity = 2\n{bed}"))).unwrap();
        assert_eq!(big_bed_with_capacity[0].capacity, 2);
        assert_eq!(big_bed_with_capacity[0].footprint, (2, 1));
    }

    #[test]
    fn tracks_are_data_and_their_numbers_are_validated() {
        let defs = Defs::bundled();
        let rail = defs.building(defs.building_id("rail").expect("issue #135"));
        let track = rail.track.expect("rail is a track");
        assert!(track.speed > 1.0 && rail.passable, "a cart must be able to use it");
        assert_eq!(track.step_cost(), 5, "speed 2.0 halves a straight step");
        assert_eq!(track.index, 1, "the first track in the file");
        assert_eq!(rail.unlocked_by, defs.tech_id("earth_rail"));
        let road = defs.building(defs.building_id("paved_road").expect("paving"));
        let road_track = road.track.expect("the road is a track");
        assert_eq!((road_track.step_cost(), road_track.index), (6, 2), "1.6x is a step of 6");
        // The road runs diagonally too (#1066); rail never does.
        assert_eq!((road_track.diagonal_cost(), track.diagonal_cost()), (9, 0));
        assert_eq!(road.unlocked_by, defs.tech_id("paving"));
        assert_eq!(
            defs.cart_rules(crate::MoveRules::default()).track_steps(),
            [5, 6, 4],
            "metal rail (#722) steps 4"
        );
        assert_eq!(defs.cart_rules(crate::MoveRules::default()).track_diagonals(), [0, 9, 0]);

        let one = |extra: &str, passable: bool| {
            format!(
                "[[building]]\nid = \"track\"\nname = \"Track\"\nverb = \"Lay\"\nwork = 1.0\n\
                 passable = {passable}\n{extra}\n"
            )
        };
        resolve(&one("[building.track]\nspeed = 2.0", true)).unwrap();
        for bad in ["0.5", "1.0", "11.0", "nan"] {
            let r = resolve(&one(&format!("[building.track]\nspeed = {bad}"), true));
            assert!(r.unwrap_err().0.contains("track speed"), "{bad}");
        }
        let wall = resolve(&one("[building.track]\nspeed = 2.0", false));
        assert!(wall.unwrap_err().0.contains("must be passable"));
        // More than one building may be a track, each with its own index.
        let two = format!(
            "{}{}",
            one("[building.track]\nspeed = 2.0", true),
            one("[building.track]\nspeed = 3.0", true).replace("\"track\"", "\"track2\"")
        );
        let defs2 = resolve(&two).unwrap();
        assert_eq!(defs2.iter().map(|d| d.track.unwrap().index).collect::<Vec<_>>(), [1, 2]);
        // The old name is gone.
        assert!(
            toml::from_str::<BuildingsFile>(&one("[building.rail]\nspeed = 2.0", true)).is_err()
        );
    }

    #[test]
    fn the_orchard_is_data() {
        let defs = Defs::bundled();
        let def = defs.building(defs.building_id("orchard").unwrap());
        let o = def.orchard.expect("an orchard plants");
        assert_eq!(defs.resource(o.plants).id, "fruit_tree");
        assert!(o.max_trees > 0 && o.radius > 0 && o.tend_boost >= 1.0);
        assert!(o.plant_seconds > 0.0 && o.grow_seconds > 0.0);
        assert!(def.passable, "units walk through an orchard");
        // Only the orchard and the Fishing Dock (#374) plant anything.
        assert_eq!(defs.buildings.iter().filter(|b| b.orchard.is_some()).count(), 2);
    }

    /// #374: Water's orchard, on the water. The same mechanism as the Orchard, planting
    /// `fish_spot` instead of `fruit_tree`, and solid (units don't walk through a dock the way
    /// they do an orchard's canopy).
    #[test]
    fn the_fishing_dock_is_data() {
        let defs = Defs::bundled();
        let def = defs.building(defs.building_id("fishing_dock").unwrap());
        let o = def.orchard.expect("a fishing dock plants");
        assert_eq!(defs.resource(o.plants).id, "fish_spot");
        assert_eq!(o.max_trees, 3);
        assert!(o.radius > 0 && o.tend_boost > 1.0);
        assert!(o.plant_seconds > 0.0 && o.grow_seconds > 0.0);
        assert!(!def.passable, "a dock is solid");
        assert_eq!(
            def.beside.as_deref(),
            Some(&[Terrain::Water, Terrain::River, Terrain::Lake, Terrain::Canal][..])
        );
        assert_eq!(def.beside_word(), Some("water"));
    }

    #[test]
    fn orchard_numbers_are_validated() {
        let one = |extra: &str| {
            format!(
                "[[building]]\nid = \"grove\"\nname = \"Grove\"\nverb = \"Plant\"\nwork = 1.0\n\
                 passable = true\n[building.orchard]\nplants = \"fruit_tree\"\nradius = 4\n\
                 max_trees = 6\nplant_seconds = 90.0\ngrow_seconds = 480.0\ntend_boost = 1.5\n\
                 spacing = 2\nauto_pick = true\n{extra}"
            )
        };
        resolve(&one("")).unwrap();
        let bad = |from: &str, to: &str| resolve(&one("").replacen(from, to, 1)).unwrap_err().0;
        assert!(bad("radius = 4", "radius = 0").contains("radius > 0"));
        assert!(bad("max_trees = 6", "max_trees = 0").contains("max_trees > 0"));
        assert!(bad("plant_seconds = 90.0", "plant_seconds = 0.0").contains("positive"));
        assert!(bad("grow_seconds = 480.0", "grow_seconds = -1.0").contains("positive"));
        assert!(bad("tend_boost = 1.5", "tend_boost = 0.5").contains("tend_boost"));
        assert!(bad("spacing = 2", "spacing = 0").contains("spacing"));
        assert!(bad("spacing = 2", "spacing = 5").contains("spacing"));
        assert!(bad("\"fruit_tree\"", "\"nothing\"").contains("unknown resource"));
    }

    #[test]
    fn the_farm_plot_is_data() {
        let defs = Defs::bundled();
        let def = defs.building(defs.building_id("farm_plot").unwrap());
        let f = def.farm.expect("a farm plot grows a crop");
        assert_eq!(defs.item(f.crop).id, "cabbage");
        assert!(f.harvest_count > 0);
        assert!(f.sow_seconds > 0.0 && f.grow_seconds > 0.0 && f.reap_seconds > 0.0);
        assert_eq!(f.crop_growth, 1.0);
        assert!(def.passable, "units walk through a farm plot");
        // The farm plot and the Herb Garden (issue #390) grow a crop; nothing else does.
        assert_eq!(defs.buildings.iter().filter(|b| b.farm.is_some()).count(), 2);
    }

    #[test]
    fn the_herb_garden_is_data() {
        let defs = Defs::bundled();
        let def = defs.building(defs.building_id("herb_garden").unwrap());
        let f = def.farm.expect("the Herb Garden grows herbs");
        assert_eq!(defs.item(f.crop).id, "herbs");
        assert!(f.harvest_count > 0);
        assert!(f.sow_seconds > 0.0 && f.grow_seconds > 0.0 && f.reap_seconds > 0.0);
        assert!(def.passable, "units walk through an herb garden, like a farm plot");
    }

    #[test]
    fn farm_numbers_are_validated() {
        let one = |extra: &str| {
            format!(
                "[[building]]\nid = \"plot\"\nname = \"Plot\"\nverb = \"Till\"\nwork = 1.0\n\
                 passable = true\n[building.farm]\ncrop = \"cabbage\"\nharvest_count = 3\n\
                 sow_seconds = 6.0\ngrow_seconds = 300.0\nreap_seconds = 5.0\n\
                 crop_growth = 1.0\n{extra}"
            )
        };
        resolve(&one("")).unwrap();
        let bad = |from: &str, to: &str| resolve(&one("").replacen(from, to, 1)).unwrap_err().0;
        assert!(bad("harvest_count = 3", "harvest_count = 0").contains("harvest_count"));
        assert!(bad("sow_seconds = 6.0", "sow_seconds = 0.0").contains("positive"));
        assert!(bad("grow_seconds = 300.0", "grow_seconds = -1.0").contains("positive"));
        assert!(bad("reap_seconds = 5.0", "reap_seconds = 0.0").contains("positive"));
        assert!(bad("crop_growth = 1.0", "crop_growth = 0.0").contains("crop_growth"));
        assert!(bad("crop_growth = 1.0", "crop_growth = -1.0").contains("crop_growth"));
        assert!(bad("\"cabbage\"", "\"nothing\"").contains("unknown item"));
    }

    #[test]
    fn the_irrigation_channel_is_data() {
        let defs = Defs::bundled();
        let def = defs.building(defs.building_id("irrigation_channel").unwrap());
        let i = def.irrigation.expect("the channel speeds up farm plots");
        assert!(i.radius > 0);
        assert!(i.growth_boost >= 1.0);
        assert!(def.passable, "units walk through a channel");
        // The channel and Earth's terrace (#372) are the buildings that speed up plots.
        let irrigating: Vec<&str> = defs
            .buildings
            .iter()
            .filter(|b| b.irrigation.is_some())
            .map(|b| b.id.as_str())
            .collect();
        assert_eq!(irrigating, ["irrigation_channel", "terrace"]);
    }

    #[test]
    fn irrigation_numbers_are_validated() {
        let one = |extra: &str| {
            format!(
                "[[building]]\nid = \"channel\"\nname = \"Channel\"\nverb = \"Dig\"\nwork = 1.0\n\
                 passable = true\n[building.irrigation]\nradius = 3\ngrowth_boost = 1.5\n{extra}"
            )
        };
        resolve(&one("")).unwrap();
        let bad = |from: &str, to: &str| resolve(&one("").replacen(from, to, 1)).unwrap_err().0;
        assert!(bad("radius = 3", "radius = 0").contains("radius > 0"));
        assert!(bad("growth_boost = 1.5", "growth_boost = 0.5").contains("growth_boost"));
    }

    #[test]
    fn aqueduct_numbers_are_validated() {
        let one = |extra: &str| {
            format!(
                "[[building]]\nid = \"aq\"\nname = \"Aq\"\nverb = \"Raise\"\nwork = 1.0\n\
                 passable = true\n{extra}[building.aqueduct]\nsource = [\"river\", \"canal\"]\n\
                 irrigation_radius = 2\ngrowth_boost = 1.5\n"
            )
        };
        let ok = resolve(&one("")).unwrap();
        assert_eq!(ok[0].aqueduct.as_ref().unwrap().source.len(), 2);
        let bad = |from: &str, to: &str| resolve(&one("").replacen(from, to, 1)).unwrap_err().0;
        assert!(bad("source = [\"river\", \"canal\"]", "source = []").contains("source terrain"));
        assert!(bad("\"river\"", "\"water\"").contains("fresh water"));
        assert!(
            bad("irrigation_radius = 2", "irrigation_radius = 0").contains("irrigation_radius")
        );
        assert!(bad("growth_boost = 1.5", "growth_boost = 0.5").contains("growth_boost"));
        assert!(bad("passable = true", "passable = false").contains("passable 1x1"));
        let wide = one("footprint = [2, 1]\n");
        assert!(resolve(&wide).unwrap_err().0.contains("passable 1x1"));
    }

    #[test]
    fn uses_power_is_set_on_every_consumer_and_fire_has_its_two_sources() {
        let defs = Defs::bundled();
        for id in
            ["workshop", "forge", "brick_kiln", "smelter", "mine_shaft", "deep_mine", "study_hall"]
        {
            let def = defs.building(defs.building_id(id).unwrap());
            assert!(def.uses_power, "{id} should run faster when powered");
        }
        // Fire's two sources (#255, docs/design/late-tree.md, "Power"); Water's Tide Mill (#200)
        // and Air's Wind Turbine (#204) are checked below.
        let steam_engine = defs.building(defs.building_id("steam_engine").unwrap());
        let power = steam_engine.power.expect("the Steam Engine is a power source");
        assert_eq!((power.radius, power.boost_millis), (3, 1500));

        let lightning_station = defs.building(defs.building_id("lightning_station").unwrap());
        let power = lightning_station.power.expect("the Lightning Station is a power source");
        assert_eq!((power.radius, power.boost_millis), (4, 2000));

        // Plus the Republic era's four plants (#1030).
        assert_eq!(defs.buildings.iter().filter(|b| b.power.is_some()).count(), 9);
    }

    #[test]
    fn the_tide_mill_is_waters_power_source_and_must_touch_water() {
        let defs = Defs::bundled();
        let tide_mill = defs.building(defs.building_id("tide_mill").unwrap());
        let power = tide_mill.power.expect("the Tide Mill is a power source");
        assert_eq!((power.radius, power.boost_millis), (4, 1500));
        assert_eq!(tide_mill.beside_word(), Some("water"));
        let tide_mills = defs.tech_id("tide_mills").unwrap();
        assert_eq!(tide_mill.unlocked_by, Some(tide_mills));
    }

    /// The Hot Spring Mill (issue #448, docs/design/power.md, "Earth's source (#446)"): Earth's
    /// weak source, which must touch rock and comes with Seismic Sense.
    #[test]
    fn the_hot_spring_mill_is_earths_weak_source_and_must_touch_rock() {
        let defs = Defs::bundled();
        let mill = defs.building(defs.building_id("hot_spring_mill").unwrap());
        let power = mill.power.expect("the Hot Spring Mill is a power source");
        assert_eq!((power.radius, power.boost_millis), (2, 1200));
        assert_eq!(mill.beside_word(), Some("rock"));
        assert_eq!(mill.footprint, (2, 2));
        let seismic_sense = defs.tech_id("seismic_sense").unwrap();
        assert_eq!(mill.unlocked_by, Some(seismic_sense));
    }

    /// The Wind Turbine (issue #204, docs/design/late-tree.md, "The sources"): Air's second
    /// power source, builds anywhere (no `beside` rule, unlike the Tide Mill).
    #[test]
    fn the_wind_turbine_is_airs_power_source_and_builds_anywhere() {
        let defs = Defs::bundled();
        let wind_turbine = defs.building(defs.building_id("wind_turbine").unwrap());
        let power = wind_turbine.power.expect("the Wind Turbine is a power source");
        assert_eq!((power.radius, power.boost_millis), (3, 1500));
        assert_eq!(wind_turbine.beside_word(), None);
        let wind_turbines = defs.tech_id("wind_turbines").unwrap();
        assert_eq!(wind_turbine.unlocked_by, Some(wind_turbines));
    }

    #[test]
    fn power_numbers_are_validated() {
        let one = |extra: &str| {
            format!(
                "[[building]]\nid = \"mill\"\nname = \"Mill\"\nverb = \"Build\"\nwork = 1.0\n\
                 passable = false\n[building.power]\nradius = 3\nboost = 1.5\n{extra}"
            )
        };
        let def = &resolve(&one("")).unwrap()[0];
        let power = def.power.expect("a mill is a power source");
        assert_eq!(power.boost_millis, 1500);
        let bad = |from: &str, to: &str| resolve(&one("").replacen(from, to, 1)).unwrap_err().0;
        assert!(bad("radius = 3", "radius = 0").contains("radius >= 1"));
        assert!(
            bad("boost = 1.5", "boost = 1.0").contains("boost must be"),
            "boost must be above 1.0"
        );
        assert!(bad("boost = 1.5", "boost = 0.5").contains("boost must be"));
        assert!(bad("boost = 1.5", "boost = 5.0").contains("boost must be"));
        resolve(&one("").replacen("boost = 1.5", "boost = 4.0", 1)).unwrap();
    }

    #[test]
    fn the_healing_hut_is_data() {
        let defs = Defs::bundled();
        let def = defs.building(defs.building_id("healing_hut").unwrap());
        let h = def.healing.as_ref().expect("the hut heals hurt settlers");
        assert!(h.seek_below > 0.0 && h.seek_below <= defs.needs.health.max);
        assert!(h.stop_at > h.seek_below && h.stop_at <= defs.needs.health.max);
        assert!(h.regen_per_minute > defs.needs.health.regen_per_minute);
        assert_eq!(h.modifier.as_deref(), Some("water_work"));
        assert!(def.capacity > 0, "healing needs a door, like a study seat");
        // Only the hut heals.
        assert_eq!(defs.buildings.iter().filter(|b| b.healing.is_some()).count(), 1);
    }

    #[test]
    fn healing_numbers_are_validated() {
        let one = |extra: &str| {
            format!(
                "[[building]]\nid = \"hut\"\nname = \"Hut\"\nverb = \"Build\"\nwork = 1.0\n\
                 passable = false\ncapacity = 2\n[building.healing]\nseek_below = 60.0\n\
                 regen_per_minute = 8.0\nstop_at = 90.0\nmodifier = \"water_work\"\n\
                 sickness_rate = 4.0\n{extra}"
            )
        };
        resolve(&one("")).unwrap();
        let bad = |from: &str, to: &str| resolve(&one("").replacen(from, to, 1)).unwrap_err().0;
        assert!(bad("seek_below = 60.0", "seek_below = 0.0").contains("seek_below"));
        assert!(bad("seek_below = 60.0", "seek_below = 150.0").contains("seek_below"));
        assert!(bad("stop_at = 90.0", "stop_at = 40.0").contains("stop_at"));
        assert!(bad("stop_at = 90.0", "stop_at = 150.0").contains("stop_at"));
        assert!(
            bad("regen_per_minute = 8.0", "regen_per_minute = 1.0").contains("regen_per_minute")
        );
        assert!(bad("modifier = \"water_work\"", "modifier = \"nope\"").contains("modifier"));
        assert!(bad("sickness_rate = 4.0", "sickness_rate = 1.0").contains("sickness_rate"));
        let no_capacity = one("").replacen("capacity = 2\n", "", 1);
        assert!(resolve(&no_capacity).unwrap_err().0.contains("healing needs a capacity"));
    }

    fn resolve(toml: &str) -> Result<Vec<BuildingDef>, DefsError> {
        let defs = Defs::bundled();
        // The bundled techs unlock and upgrade the bundled buildings, which these small fixtures
        // don't define, so resolve them against a tree that unlocks and upgrades none.
        let mut techs = defs.techs.clone();
        for t in &mut techs {
            t.unlocks.buildings.clear();
            t.unlocks.upgrades.clear();
        }
        toml::from_str::<BuildingsFile>(toml).unwrap().resolve(
            &defs.items,
            &techs,
            &defs.resources,
            &defs.needs,
        )
    }

    #[test]
    fn an_endeavor_building_has_no_cost_or_work_of_its_own() {
        let gate = |extra: &str| {
            format!(
                "[[building]]\nid = \"gate\"\nname = \"Gate\"\nverb = \"Raise\"\n\
                 passable = true\nendeavor = true\n{extra}\n"
            )
        };
        let def = &resolve(&gate("")).unwrap()[0];
        assert!(def.endeavor);
        assert_eq!(def.work, 0.0);
        assert!(resolve(&gate("work = 5.0")).unwrap_err().0.contains("stages"));
        let costed = gate("[[building.cost]]\nitem = \"stone\"\ncount = 1");
        assert!(resolve(&costed).unwrap_err().0.contains("stages"));
        // An ordinary building still needs its work.
        let plain = "[[building]]\nid = \"hut\"\nname = \"Hut\"\nverb = \"Build\"\n\
                     passable = false\n";
        assert!(resolve(plain).unwrap_err().0.contains("work must be a positive number"));
        let bundled = Defs::bundled();
        let gate = bundled.building(bundled.building_id("harmony_gate").unwrap());
        assert!(gate.endeavor && gate.passable && gate.cost.is_empty());
    }

    #[test]
    fn names_must_cover_every_nation_or_none() {
        let toml = r#"
            [[building]]
            id = "hut"
            name = "Hut"
            verb = "Build"
            work = 1.0
            passable = false
            [building.names]
            air = "Shelter"
        "#;
        let err = resolve(toml).unwrap_err();
        assert!(err.0.contains("all four nations"), "{err}");
    }

    #[test]
    fn a_blank_nation_name_is_rejected() {
        let toml = r#"
            [[building]]
            id = "hut"
            name = "Hut"
            verb = "Build"
            work = 1.0
            passable = false
            [building.names]
            air = "  "
            water = "W"
            earth = "E"
            fire = "F"
        "#;
        let err = resolve(toml).unwrap_err();
        assert!(err.0.contains("must not be empty"), "{err}");
    }

    const BIOMES: &str = include_str!("../../../data/biomes.toml");
    const RESOURCES: &str = include_str!("../../../data/resources.toml");
    const NATIONS: &str = include_str!("../../../data/nations.toml");
    const RESEARCH: &str = include_str!("../../../data/research.toml");
    const NEEDS: &str = include_str!("../../../data/needs.toml");
    const JOBS: &str = include_str!("../../../data/jobs.toml");
    const BENDING: &str = include_str!("../../../data/bending.toml");
    const BUILDINGS: &str = include_str!("../../../data/buildings.toml");

    /// The bundled data, with `tech` appended to `data/research.toml`.
    fn load(tech: &str) -> Result<Defs, DefsError> {
        Defs::from_toml(
            BIOMES,
            RESOURCES,
            NATIONS,
            &format!("{RESEARCH}\n{tech}"),
            NEEDS,
            JOBS,
            BENDING,
            BUILDINGS,
        )
    }

    /// A tech named `id` that unlocks `buildings` (a TOML array literal, e.g. `"['bed']"`).
    fn tech(id: &str, buildings: &str) -> String {
        format!(
            "[[tech]]\nid = '{id}'\nname = 'T'\ndescription = ''\ncost = 1\n\
             [tech.unlocks]\nbuildings = {buildings}\n"
        )
    }

    #[test]
    fn a_tech_records_the_building_it_unlocks() {
        let defs = Defs::bundled();
        let fire_making = defs.tech_id("fire_making").unwrap();
        let campfire = defs.building_id("campfire").expect("added by issue #22");
        assert_eq!(defs.building(campfire).unlocked_by, Some(fire_making));
        let bed = defs.building_id("bed").unwrap();
        assert_eq!(defs.building(bed).unlocked_by, None);
    }

    #[test]
    fn a_tech_may_only_unlock_buildings_that_exist() {
        let err = load(&tech("a", "['nope']")).unwrap_err();
        assert!(err.0.contains("unknown building \"nope\""), "{err}");
    }

    #[test]
    fn a_building_has_at_most_one_tech() {
        let two = load(&format!("{}{}", tech("a", "['bed']"), tech("b", "['bed']")));
        assert!(two.unwrap_err().0.contains("one tech"));
        let twice = load(&tech("a", "['bed', 'bed']"));
        assert!(twice.unwrap_err().0.contains("listed twice"));
    }
    /// The bundled files with `[[tech.unlocks.upgrades]]` `entry` on a new tech, appended
    /// (`nation` set or not), and `writing`'s own upgrade removed so it can't collide.
    fn with_upgrade(nation: Option<&str>, entry: &str) -> Result<Defs, DefsError> {
        let mut files = crate::defs::BUNDLED_FILES;
        let base =
            files[3].replace("[[tech.unlocks.upgrades]]\nbuilding = \"study_hall\"\nseats = 2", "");
        let nation = nation.map(|n| format!("nation = \"{n}\"\n")).unwrap_or_default();
        let research = format!(
            "{base}\n[[tech]]\nid = \"t\"\nname = \"T\"\ndescription = \"\"\n{nation}cost = 10\n\
             [[tech.unlocks.upgrades]]\n{entry}\n"
        );
        files[3] = &research;
        Defs::from_files(files)
    }

    /// The bundled buildings file with `from` replaced by `to` (once, and it must be there).
    fn with_buildings(from: &str, to: &str) -> Result<Defs, DefsError> {
        let mut files = crate::defs::BUNDLED_FILES;
        assert!(files[7].contains(from), "{from}");
        let buildings = files[7].replacen(from, to, 1);
        files[7] = &buildings;
        Defs::from_files(files)
    }

    #[test]
    fn the_bundled_archive_reaches_the_study_hall() {
        let defs = Defs::bundled();
        let a = defs.building(defs.building_id("archive").unwrap());
        let a = a.archive.expect("the archive section");
        assert_eq!(defs.building(a.hall).id, "study_hall");
        assert_eq!(defs.item(a.copy_item).id, "scroll_copy");
        assert_eq!((a.seats, a.radius, a.copy_points, a.stock_limit), (2, 6, 150, 12));
        assert_eq!(defs.buildings.iter().filter(|b| b.archive.is_some()).count(), 1, "one archive");
    }

    #[test]
    fn a_bad_archive_fails_to_load() {
        let fails = |from: &str, to: &str, why: &str| {
            let e = with_buildings(from, to).expect_err(to).0;
            assert!(e.contains(why), "{to}: {e}");
        };
        fails("hall = \"study_hall\"", "hall = \"nope\"", "unknown building");
        fails("hall = \"study_hall\"", "hall = \"bed\"", "no seats");
        fails("copy_item = \"scroll_copy\"", "copy_item = \"nope\"", "unknown item");
        fails("copy_item = \"scroll_copy\"", "copy_item = \"ancient_scroll\"", "readable");
        fails("copy_points = 150", "copy_points = 0", "above 0");
        fails("stock_limit = 12", "stock_limit = 0", "above 0");
        fails("radius = 6", "radius = 0", "above 0");
        fails("seats = 2\nradius = 6", "seats = 9\nradius = 6", "1 to 8");
    }

    #[test]
    fn an_upgrade_adds_seats_to_a_building_that_has_them() {
        let defs = with_upgrade(None, "building = \"study_hall\"\nseats = 3").unwrap();
        let hall = defs.building(defs.building_id("study_hall").unwrap());
        assert_eq!(hall.seat_upgrades, [(defs.tech_id("t").unwrap(), 3)]);
        // The bundled data: writing gives the hall +2, and nothing else is upgraded.
        let defs = Defs::bundled();
        let writing = defs.tech_id("writing").unwrap();
        let hall = defs.building(defs.building_id("study_hall").unwrap());
        assert_eq!(hall.seat_upgrades, [(writing, 2)]);
        let upgraded = defs.buildings.iter().filter(|b| !b.seat_upgrades.is_empty()).count();
        assert_eq!(upgraded, 1);
    }

    #[test]
    fn bad_upgrades_fail_to_load() {
        let fails = |nation: Option<&str>, entry: &str, why: &str| {
            let e = with_upgrade(nation, entry).expect_err(entry).0;
            assert!(e.contains(why), "{entry}: {e}");
        };
        fails(None, "building = \"nope\"\nseats = 2", "unknown building");
        fails(None, "building = \"bed\"\nseats = 2", "no seats");
        fails(None, "building = \"study_hall\"\nseats = 0", "1 to 8");
        fails(None, "building = \"study_hall\"\nseats = 9", "1 to 8");
        fails(None, "building = \"study_hall\"\ncapacity = 2", "capacity");
        fails(None, "building = \"study_hall\"", "seats");
        // Each (building, property) pair has one tech: writing's own upgrade is back here.
        let mut files = crate::defs::BUNDLED_FILES;
        let research = format!(
            "{}\n[[tech]]\nid = \"t\"\nname = \"T\"\ndescription = \"\"\ncost = 10\n\
             [[tech.unlocks.upgrades]]\nbuilding = \"study_hall\"\nseats = 1\n",
            files[3]
        );
        files[3] = &research;
        let e = Defs::from_files(files).expect_err("two techs").0;
        assert!(e.contains("already upgraded by \"writing\""), "{e}");
    }

    #[test]
    fn a_nation_tech_only_upgrades_a_building_its_nation_reaches() {
        // A seated building on Fire's branch, upgraded by an Air tech.
        let mut files = crate::defs::BUNDLED_FILES;
        let buildings = format!(
            "{}\n[[building]]\nid = \"fire_hall\"\nname = \"F\"\nverb = \"Build\"\n\
             work = 1.0\npassable = false\nseats = 1\n",
            files[7]
        );
        let research = format!(
            "{}\n[[tech]]\nid = \"f\"\nname = \"F\"\ndescription = \"\"\nnation = \"fire\"\n\
             cost = 10\n[tech.unlocks]\nbuildings = [\"fire_hall\"]\n\
             [[tech]]\nid = \"a\"\nname = \"A\"\ndescription = \"\"\nnation = \"{{n}}\"\n\
             cost = 10\n[[tech.unlocks.upgrades]]\nbuilding = \"fire_hall\"\nseats = 1\n",
            files[3]
        );
        files[7] = &buildings;
        let air = research.replace("{n}", "air");
        files[3] = &air;
        let e = Defs::from_files(files).expect_err("air upgrades fire's").0;
        assert!(e.contains("another nation's building"), "{e}");
        let fire = research.replace("{n}", "fire");
        files[3] = &fire;
        Defs::from_files(files).expect("fire upgrades its own");
        // A shared building is everyone's.
        with_upgrade(Some("air"), "building = \"study_hall\"\nseats = 1").unwrap();
    }

    /// A building with a first recipe (wood to tools) and `extra` appended, for the alt recipe
    /// checks.
    fn with_recipe(extra: &str) -> Result<Vec<BuildingDef>, DefsError> {
        resolve(&format!(
            "[[building]]\nid = \"w\"\nname = \"W\"\nverb = \"Build\"\nwork = 1.0\n\
             passable = false\ncapacity = 1\n\
             [building.recipe]\noutput = \"tool\"\noutput_count = 1\nwork = 5.0\n\
             input = [{{ item = \"wood\", count = 3 }}]\n{extra}"
        ))
    }

    const ALT: &str = "[[building.alt_recipe]]\nid = \"wares\"\noutput = \"wares\"\n\
                       output_count = 2\nwork = 3.0\ninput = [{ item = \"wood\", count = 4 }]\n";

    #[test]
    fn alt_recipes_are_checked_like_the_first_recipe() {
        let defs = with_recipe(ALT).unwrap();
        let alts = &defs[0].alt_recipes;
        assert_eq!(alts.len(), 1);
        assert_eq!((alts[0].id.as_str(), alts[0].recipe.output.count), ("wares", 2));
        assert_eq!(alts[0].unlocked_by, None, "no tech names it: there from the start");

        let fails = |extra: &str, why: &str| {
            let e = with_recipe(extra).expect_err(extra).0;
            assert!(e.contains(why), "{extra}: {e}");
        };
        fails(&format!("{ALT}{ALT}"), "listed twice");
        fails(&ALT.replace("id = \"wares\"", "id = \"\""), "must not be empty");
        fails(&ALT.replace("output = \"wares\"", "output = \"nope\""), "unknown output item");
        fails(&ALT.replace("count = 4", "count = 0"), "input count must be positive");
        fails(&ALT.replace("work = 3.0", "work = 0.0"), "work must be");
    }

    #[test]
    fn an_alt_recipe_needs_the_buildings_first_recipe_and_known_keys() {
        let no_first = "[[building]]\nid = \"w\"\nname = \"W\"\nverb = \"Build\"\nwork = 1.0\n\
                        passable = false\ncapacity = 1\n";
        let e = resolve(&format!("{no_first}{ALT}")).unwrap_err().0;
        assert!(e.contains("needs a [building.recipe]"), "{e}");
        let parse = toml::from_str::<BuildingsFile>(&format!(
            "[[building]]\nid = \"w\"\nname = \"W\"\nverb = \"Build\"\nwork = 1.0\n\
             passable = false\n{ALT}foo = 1\n"
        ));
        assert!(parse.err().expect("fails to parse").to_string().contains("unknown field"));
    }

    #[test]
    fn the_workshops_wares_are_unlocked_by_trade_wares() {
        let defs = Defs::bundled();
        let workshop = defs.building(defs.building_id("workshop").unwrap());
        let wares = &workshop.alt_recipes[0];
        assert_eq!(wares.id, "wares", "wares stays the first alt recipe");
        assert_eq!(wares.unlocked_by, defs.tech_id("trade_wares"));
        assert_eq!(defs.item(wares.recipe.output.item).id, "wares");
        // The Republic era's goods (#1027) added alt recipes to the Forge, the Steelworks, the
        // Smokehouse and the Tea Works too, the Herb House and the six fusion machines (#1030).
        let others = defs.buildings.iter().filter(|b| !b.alt_recipes.is_empty()).count();
        assert_eq!(others, 12);
        assert!(!defs.tech(defs.tech_id("trade_wares").unwrap()).core);
    }

    /// The bundled files with `[[tech.unlocks.upgrades]]` `entry` on a new tech, appended.
    fn with_recipe_upgrade(entry: &str) -> Result<Defs, DefsError> {
        let mut files = crate::defs::BUNDLED_FILES;
        let research = format!(
            "{}\n[[tech]]\nid = \"t\"\nname = \"T\"\ndescription = \"\"\ncost = 10\n\
             [[tech.unlocks.upgrades]]\n{entry}\n",
            files[3]
        );
        files[3] = &research;
        Defs::from_files(files)
    }

    #[test]
    fn a_recipe_upgrade_names_one_alt_recipe_of_the_building() {
        let fails = |entry: &str, why: &str| {
            let e = with_recipe_upgrade(entry).expect_err(entry).0;
            assert!(e.contains(why), "{entry}: {e}");
        };
        fails("building = \"workshop\"\nrecipe = \"nope\"", "no alt_recipe \"nope\"");
        fails("building = \"bed\"\nrecipe = \"wares\"", "no alt_recipe");
        fails("building = \"workshop\"", "exactly one property");
        fails("building = \"workshop\"\nrecipe = \"wares\"\nseats = 1", "exactly one property");
        // trade_wares already unlocks it: one tech per (building, recipe) pair.
        fails("building = \"workshop\"\nrecipe = \"wares\"", "already upgraded by \"trade_wares\"");
    }
}

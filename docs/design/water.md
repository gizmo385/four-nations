# Drinkable water

Issue #422. This is a design pass on managing drinking water. #407 and #410 removed the small
inland ponds that gave almost every site a drinking spot. The owner accepted that trade
(2026-11-06): water access becomes something the player plans around, not a free given.

**Status: proposed.** The owner questions are filed as `decision` issues. Each one is linked
below with a recommended answer, and the follow-ups each one gates are blocked by it.

## What exists today

A settler drinks when thirsty. They walk to the nearest drinking place, preferring fresh water,
and drink there (`world/work.rs`, `Task::Drink`). Today those places are:

| Source | Who | Where | Notes |
|---|---|---|---|
| River, lake, ford, canal | everyone | stand beside it | fresh, unlimited |
| Sea | everyone | stand beside it | each drink carries a chance of **sickness** (#389, docs/design/harm.md) |
| Draw Water | Water | a land tile within 4 of fresh water | a temporary ford pool, so it is fresh and drinkable while it lasts |
| Carve Canal | Water | cut from a river | a permanent canal; fresh (#695) |
| Cistern | everyone, `pottery` | anywhere | 10 drinks, refills 0.5 a minute outside winter, frozen in winter (#431) |
| Waystation barrel | `waystations` | a far outpost | for outposts, not a base (#688) |
| Aqueduct | `aqueducts` fusion, late | a line from a river or lake | flowing tiles are drinking places (#755) |

The embark report counts far water against a site: `water_far = 15` steps, and `water_weight =
2` outlook points, doubled with no water inside the 40-step walk (`data/embark.toml`).

So the early game has one real gap. A site away from rivers and lakes has a long walk to water,
and its only fix before the late game is the Cistern, which is small on purpose: it serves three
or four settlers through spring to autumn and runs dry in winter.

## The proposal

Fill that gap with one cheap, shared, early building, the **Well**, and give each nation one
data-first twist on water. There is no water item and no hauling of water (see decision D1).
Water stays a matter of where you drink.

### The ladder

1. **Start:** the river or lake you settled by. The embark report already warns when it is far.
2. **Early (shared): the Well.** Where there is groundwater, it is an unlimited fresh drinking
   place, so a dry inland site can stay dry-footed.
3. **Mid (shared): the Cistern** (exists). It works anywhere, but it is small and seasonal: a
   remote quarry's drinking spot, or a backup in a dry spot.
4. **Late: the Aqueduct** (exists). It brings a river's water across the map for a big city, and
   irrigates as it goes.

### The Well

- **Unlock:** `stoneworking` (shared, tier 1). The Well isn't a capstone; it's what an inland
  start needs in its first season.
- **Shape:** 1x1, solid, 8 stone, 25 s. A drinking place exactly like a Cistern, but with
  **no capacity**: it never runs dry and never freezes.
- **Where:** only on a tile with groundwater, meaning mapgen `moisture` of at least
  `min_moisture` (0.45, the boundary where the bundled biomes stop being arid). Deserts, dry
  plains and tundra can't have one. The build tool refuses elsewhere with "No groundwater here",
  and the hover shows "Groundwater" or "Dry ground" on bare land.
- **Data:** `[building.drink] unlimited = true` beside the existing `capacity` and
  `refill_per_minute`, plus a placement rule `[building.site] min_moisture = 0.45`. Both are
  read by the existing `cistern.rs` path and `build_blocker_on`.

### Nations, through data

Each twist is a row in data (an `upgrades` entry on a nation tech, or an ability already in
place), never an `if nation ==` in the sim.

- **Earth digs deeper.** `earth_shaping` adds an upgrade on the Well: `min_moisture = 0.0` (a new
  upgrade property).
  Earth can sink a well anywhere, deserts included. That fits Earth's control of the ground and
  its desert teachings (`sandbending`).
- **Water already has the most.** Draw Water and Carve Canal are drinking places today, and
  `water_travel` (#201) opens lakes to canoes. No new Water rule is proposed. The only addition
  is a hover hint on a Draw Water pool ("Fresh water: drinkable while it lasts"), so players see
  that it is a drinking place.
- **Air catches the rain.** `gliders`, Air's first tech of the sky, adds an upgrade on the
  Cistern: `refill_per_minute` ×2 in every season it refills (a new `refill` upgrade property). An Air
  Cistern serves six to eight settlers. That fits the nomads' temples on dry peaks, where wells
  can't reach.
- **Fire boils the sea.** The **Sea Still** (decision D2) is a 2x1 building on the coast that
  turns sea water into fresh drinks while it burns wood: 4 drinks a minute for 1 wood a minute,
  through the existing `[building.fuel]` bunker and Refuel haul. It's shared under `pottery`, and
  Fire's `brickmaking` (kilns and steady fires) adds an upgrade that makes it `fuel_free`, the
  way Sun Warriors does for the Steam Engine (#433). A coastal Fire start never has to risk sickness.

### Sea water

Sea water stays a risk, not a ban: the sickness chance from #389 is unchanged. The fixes are to
avoid it (a Well inland, a Cistern on the coast) or to boil it (the Sea Still). Desalting by
bending is out of scope.

### Seasons

The Well and running water never freeze. The Cistern stays frozen in winter, as today, which
already makes winter a little thirstier for a site that relies on one. Freezing lakes and rivers
in the polar and cool bands is decision D3: recommended **no** for v1.

The bundled calendar has no dry season. If seasons later gain one, the Cistern's
`refill_per_minute` per season is already the knob for it.

### The embark outlook

Far water should still count against a site, since walking is the real cost in the first
minutes. Decision D4 recommends one change. When the site's ground has groundwater near the
start (any tile within 6 of the start with `moisture >= min_moisture`), the report adds "A well
would fix this" after the far-water line, and the far-water points drop by half (rounded up).
Earth, whose wells go anywhere, always gets the hint. Numbers live in `[outlook]` as
`well_discount = 0.5` and `well_radius = 6`.

## Open questions for the owner

| # | Question | Recommended |
|---|---|---|
| D1 (#1131) | Should water become an item (jugs, a water stockpile) that settlers haul? | **No.** Water stays a matter of where people drink. Hauling it doubles the logistics of food for little new play. |
| D2 (#1132) | How should sea water be made safe: a shared Sea Still that Fire runs without fuel, a Fire-only building, or not at all? | **Shared Sea Still under `pottery`, `fuel_free` for Fire.** Every coastal start gets a fix, and Fire's is the best. |
| D3 (#1133) | Should lakes and rivers in cold bands freeze (undrinkable) in winter? | **No, not in v1.** Winter already presses through food and cold. Thirst on top would make polar starts brutal, with no early answer. |
| D4 (#1134) | Should the embark outlook discount far water when a well could fix it? | **Yes: half the far-water points, plus a hint line.** It stays honest about the first walk, and stops scaring players off good inland sites. |

## Follow-up work

Each one is filed as `area:sim` / `area:data` without `ready`, and blocked by #422.

- #1135: the Well (`stoneworking`), `[building.drink] unlimited`, `[building.site]
  min_moisture`, hover lines, and Earth's `earth_shaping` upgrade.
- #1136: Air's Cistern upgrade under `gliders`, refill ×2.
- #1137: the Sea Still. Blocked by D2 (#1132).
- #1138: the embark outlook's well discount and hint. Blocked by D4 (#1134).

D1 and D3 gate no work if answered as recommended. If either is answered the other way, it gets
its own follow-up.

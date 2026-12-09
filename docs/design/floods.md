# Floods

Issue #199. Floods are what Earth's flood barrier (#136) holds back. Until now, rivers and lakes
were static terrain.

**Owner decision (2026-10-25):** floods are non-destructive, rare and seeded-random, with **no
advance warning**. Low tiles go wet and impassable for a few minutes, and crops pause. No items
or crops are lost.

The numbers live in `[flood]` in `data/seasons.toml`. The sim is `crates/sim/src/world/floods.rs`.

## What triggers a flood

Floods are **spring floods**: snowmelt in the season after winter. They come only when the
difficulty preset has `seasons` on (`normal` and `hard`; `sandbox` never floods), since that is
when the calendar is part of play.

- **At most one flood a year,** and only in `[flood].season` (spring).
- **`chance` = 0.35:** each year from `first_year` on floods with this chance.
- **`first_year` = 2:** a new settlement always gets its first year dry. At the bundled 15-minute
  seasons, that also means no 60-minute balance run ever sees one.
- **When in spring:** a uniform tick in the season, early enough that the water is gone before
  summer begins.

Whether a year floods, and on which tick, is a pure function of the world seed and the year. It
has its own RNG stream per year, `rng::stream(seed ^ year * K, "floods")`. So the same seed
floods on the same ticks with the same water, and none of it needs saving. There is no warning:
no alert comes before the water, and the Almanac doesn't list floods.

## Which tiles it reaches

1. **The start.** The same stream picks one river or lake tile within `range` (24) tiles,
   Chebyshev, of the middle of the settlement's people. With no river or lake in range, that
   year's flood doesn't happen. Floods far from anyone would be invisible, so they aren't
   simulated.
2. **The rising water.** Every river and lake tile within `radius` (8) of the start rises.
3. **The spread.** From each of those, the water spreads 4-way over land and coast tiles for up
   to `spread` (3) steps. A tile floods only if its elevation is at most `rise` (3) units above
   the water it spread from (elevation is 0-255 over the whole map). In bundled maps, most river
   and lake banks are 0 to 3 units above the water, so a flood takes the banks and the low flats
   behind them and stops at any rise.
4. **What never floods:** mountains, fords, tunnels, ice, canals and the sea. A tile holding a
   resource (a tree or a rock) stays dry, but the water passes around and beyond it.

## What it does

Each flooded tile's terrain becomes **`Terrain::Flooded`** for `minutes` (3). Its own terrain
(land or coast) is kept in `World::flood`, which is saved, and comes back when the water
recedes.

- **Impassable.** Flooded land costs `None` in the walking `MoveRules` (its own
  `flooded_cost` field, so older saves still load). Routes, the region cache and job searches
  all go around it, as they do around a lake. A unit standing on a tile as it floods wades out:
  it is never trapped in place.
- **Crops pause.** A farm plot under the water doesn't grow (`crop_growth_rate` is 0). It loses
  nothing and picks up where it left off when the water goes down.
- **Nothing is lost.** Items on the ground, stockpiled goods, buildings and plots stay where they
  are. They can't be reached until the water recedes, so jobs on them wait like any other
  unreachable job. Nothing is built on flooded land, since it isn't open ground.
- **Not water.** Flooded land doesn't count as water for drinking, fishing or Water the Land.
  Water's canoes (#201) don't cross it either: it is shallow, muddy and full of debris.
  Opening it to them would be one `terrain_cost` entry (`flooded = 3`) if that ever feels right.

When the water recedes, every tile that is still flooded gets its own terrain back. A tile that
something else changed in the meantime is left as it is.

## How a barrier blocks it

The spread never enters, and so never passes, a tile holding:

- **A finished solid building** (an earth wall, a house). Water flows around buildings.
- **A finished building listed in `[flood].barriers`.** This is for #136's flood barrier, a
  levee settlers can walk over that still holds the water. The list is empty until #136.

A building site doesn't block anything until it is finished. A line of barriers between the
river and a field keeps the field dry, as long as the water can't reach around its ends within
`spread` steps.

## What the player sees

- **The map.** The TUI draws flooded land as `≈` (ASCII `%`), a pale wave on a dull blue-brown,
  so it reads apart from the river or lake it came from.
- **The inspector.** It titles the tile `Flooded` and says "Under the flood: the water goes down
  in 2:40".
- **The alert log.** As the water rises: "Flood! The water rises over 41 tiles for 3 minutes."
  As it recedes: "The floodwater goes down." Both are season lines.

## Out of scope

- The flood barrier building itself (#136).
- Seasons and weather as a system, rain, and dry seasons.
- Destructive floods, which the owner decided against.

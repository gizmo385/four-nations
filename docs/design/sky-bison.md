# Sky bison, v2: flight and carrying

Issue #254, split from #205 by owner decision (2026-10-25). v1 bison only speed up hauling
(`data/beasts.toml`, `world/beast.rs`). v2 adds what the design promised: **bison fly over
impassable terrain** and **carry settlers** for fast travel.

**Status:** flight is built (this doc's first half). Carrying waits on one owner decision
(#1141), and its design below is the recommended answer.

## Flight

### Rules

- **What it flies over:** a beast row with a `[beast.flight]` section flies. Every terrain its
  `over` list names costs what open ground does. The sky bison lists mountains, sea, lakes,
  rivers, canals and flooded land (#199), so it goes straight across what settlers walk around.
- **What still blocks it:** trees and rocks never block a flier (`resources_block = false`), but
  finished solid buildings still do. That keeps every stand-and-work rule as it is, and a bison
  never lands inside a wall.
- **Speed:** unchanged. The bison moves at the nation's own `move_speed` (or the row's `speed`).
  Flight makes routes shorter, not steps faster. It ignores rail and roads, since it isn't on the
  ground.
- **Landing tiles:** it lands wherever its job is. Every job a hauling beast takes (a haul, a
  refuel) has its pickup and drop on open ground, and it rests at its stable's door. So the only
  time it stops over water or rock is mid-flight, when its stable comes down. Then it sets its
  load down where the stable stood, so settlers can walk to it, and returns to the wild.

### Where it lives

`[beast.flight] over = [...]` in data/beasts.toml is resolved into the row's own `MoveRules`
(`BeastDef::flight`). `World` keeps those rules per row (`fly_rules`, rebuilt on load, not
saved), and `rules_for`, the one place a unit's move rules are decided, hands them to a flying
beast. Routes, job floods and the client's smooth stride (#194, `stride.rs`) all ask
`rules_for`, so they agree. The region cache stays the walkers'. A flier skips its
"any job in my region" shortcut and lets the flood decide.

Nothing in the sim asks which nation or beast is flying: the herd beasts and the badgermole
have no `[beast.flight]` and walk.

### What the player sees

The bison draws on the map wherever it is, over water and mountains included, in its own colour
(`ß` / `b`). Its inspector says "Flying over lake" or "Flying over mountain" in place of
"Standing on ..." while it is in the air (`World::is_flying`).

## Carrying settlers (proposed; decision #1141)

The game has no direct orders for settlers, so carrying has to fit indirect control. The
recommendation is an **automatic ferry**:

- **When:** a settler about to set off for a job at least `min_ride` (40) walking steps away, or
  one walkers can't reach at all, rides instead of walking. This happens only if a ferrying bison
  is idle at its stable and the ride is faster: the walk to the stable door plus the flight beats
  walking.
- **How:** the settler walks to the stable door. Bison and rider fly together to a landing tile
  beside the job, and the rider steps off and works. The bison flies home. It carries up to
  `passengers` (2) settlers whose jobs land within 6 tiles of each other.
- **Control:** a per-stable "Ferry settlers: on/off" toggle on the stable's inspector, on by
  default. A stable with ferrying off only hauls.
- **Data:** `[beast.ferry] min_ride = 40, passengers = 2` in data/beasts.toml.
- **Sim shape:** a ride job ties the rider to the bison for one flight. The rider is drawn on
  the bison's tile, inside it like a unit in a building (`Unit::inside`), so the client shows one
  flying bison with a rider count, and smooth movement needs nothing new.
- **Costs:** none beyond the stable (the owner scoped bison as food-free in v1). The cost is the
  bison's time: a ferrying bison isn't hauling.

The alternatives are in #1141: flights the player orders to a picked tile, or no carrying at all.

## Tests (flight)

`crates/sim/src/world/beast/flight_tests.rs` covers:

- the data and its validation
- walkers can't cross a mountain, sea or lake column, but the bison's route goes straight over
- a bison hauls a stack over a ridge no settler can cross, then flies home
- a bison caught over a lake when its stable falls sets the load down on walkable ground
- flight survives a save and load

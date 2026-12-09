//! Master techniques (#366, docs/design/bending.md, "More abilities and the route to mastery"):
//! Eternal Flame, Whirlwind, Causeway and Ice Bridge, each nation's grand version of what its
//! novices do.

use super::*;
use crate::geom::Grid;
use crate::mapgen::Tile;
use crate::needs::Needs;

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

/// A 21x9 plains field, each column's terrain given by `terrain(x)`.
fn field(defs: &Defs, terrain: impl Fn(i32) -> Terrain) -> TileMap {
    let plains = BiomeId(defs.biomes.iter().position(|b| b.id == "plains").unwrap() as u8);
    Grid::from_fn(21, 9, |p| Tile {
        elevation: 100,
        temperature: 128,
        moisture: 128,
        terrain: terrain(p.x),
        biome: plains,
        resource: None,
        building: None,
    })
}

/// Makes unit `i` a master of its own nation: enough bends in enough forms.
fn make_master(w: &mut World, defs: &Defs, i: usize) {
    let nation = w.nation_of(&w.units[i]);
    w.units[i].bends = defs.mastery.master_bends_for(nation);
    w.units[i].bends_by.clear();
    let forms: Vec<AbilityId> = defs
        .abilities
        .iter()
        .enumerate()
        .filter(|(_, a)| !a.is_joint() && a.nation == nation && a.rank.is_none())
        .take(defs.mastery.master_forms as usize)
        .map(|(n, _)| AbilityId(n as u16))
        .collect();
    for f in forms {
        w.units[i].bends_by.insert(f, 1);
    }
    assert_eq!(w.rank_of(&w.units[i], defs).rank, Rank::Master);
}

/// A settlement of `nation` on `map` with units at `spawns`, the first of them a master.
fn world(defs: &Defs, map: TileMap, nation: Nation, spawns: &[Pos]) -> World {
    let mut w = World::with_map(1, map, nation, spawns, defs);
    make_master(&mut w, defs, 0);
    w
}

fn id(defs: &Defs, ability: &str) -> AbilityId {
    defs.ability_id(ability).unwrap()
}

/// Bends `ability` on `pos` and runs until it finishes, keeping everyone fed and full of chi,
/// returning the outcome.
fn bend(w: &mut World, defs: &Defs, ability: &str, pos: Pos) -> BendOutcome {
    w.apply(Command::Bend { ability: id(defs, ability), pos }, defs).unwrap();
    let events = w.bend_events().count();
    for _ in 0..5_000 {
        if w.bend_events().count() > events {
            return w.bend_events().next_back().unwrap().outcome;
        }
        for u in &mut w.units {
            u.needs = Needs::full(&defs.needs);
            u.chi = defs.chi.max;
        }
        w.tick(defs);
    }
    panic!("the bend never finished");
}

fn refused(why: &'static str) -> Result<(), CommandError> {
    Err(CommandError::Bend(BendError::InvalidTarget(why)))
}

// ---- Eternal Flame ----

#[test]
fn the_eternal_flame_outlives_its_timer_and_moves_when_kindled_again() {
    let defs = Defs::bundled();
    let map = field(&defs, |_| Terrain::Land);
    let mut w = world(&defs, map, Nation::Fire, &[at(10, 4), at(2, 2)]);
    let keeper = w.units[0].id;
    assert_eq!(bend(&mut w, &defs, "eternal_flame", at(12, 4)), BendOutcome::Done);
    let flames = w.flames();
    assert_eq!(flames.len(), 1);
    assert_eq!((flames[0].pos, w.flame_keeper(at(12, 4))), (at(12, 4), Some(keeper)));
    assert!(flames[0].seconds_left.is_infinite());
    assert_eq!(w.eternal_flame_of(keeper), Some(at(12, 4)));

    // Far past any Hearthflame's burn, it is still lit.
    w.tick += 1_000_000;
    w.tick(&defs);
    assert!(w.is_lit(at(12, 4)) && w.is_cooking(at(12, 6)));

    // Kindling another moves it: one keeper, one flame.
    assert_eq!(bend(&mut w, &defs, "eternal_flame", at(15, 4)), BendOutcome::Done);
    assert_eq!(w.flames().iter().map(|f| f.pos).collect::<Vec<_>>(), [at(15, 4)]);
}

#[test]
fn the_eternal_flame_dies_with_its_keeper() {
    let defs = Defs::bundled();
    let map = field(&defs, |_| Terrain::Land);
    let mut w = world(&defs, map, Nation::Fire, &[at(10, 4), at(2, 2)]);
    assert_eq!(bend(&mut w, &defs, "eternal_flame", at(12, 4)), BendOutcome::Done);
    w.units[0].needs.hunger = 0.0;
    w.units[0].needs.health = 0.001;
    w.tick(&defs);
    assert_eq!(w.units.len(), 1);
    assert!(w.flames().is_empty() && !w.is_heated(at(12, 4)));
}

#[test]
fn an_eternal_flame_is_saved_with_its_keeper() {
    let defs = Defs::bundled();
    let map = field(&defs, |_| Terrain::Land);
    let mut w = world(&defs, map, Nation::Fire, &[at(10, 4), at(2, 2)]);
    assert_eq!(bend(&mut w, &defs, "eternal_flame", at(12, 4)), BendOutcome::Done);
    let flame = w.heat[&at(12, 4)];
    let json = serde_json::to_string(&flame).unwrap();
    assert!(json.contains("keeper"), "{json}");
    assert_eq!(serde_json::from_str::<HeatSource>(&json).unwrap(), flame);
    // A timed flame writes no keeper, so saves without eternal flames read as before.
    let timed = HeatSource { keeper: None, until: 10, ..flame };
    assert!(!serde_json::to_string(&timed).unwrap().contains("keeper"));
}

// ---- Whirlwind ----

#[test]
fn a_whirlwind_blows_every_stack_in_reach_in_one_bend() {
    let defs = Defs::bundled();
    let map = field(&defs, |_| Terrain::Land);
    let mut w = world(&defs, map, Nation::Air, &[at(10, 4)]);
    let cabbage = defs.item_id("cabbage").unwrap();
    for z in [at(4, 4), at(4, 5)] {
        w.zones.insert(z);
    }
    for (p, n) in [(at(9, 3), 3), (at(12, 5), 4), (at(11, 7), 2)] {
        w.place_ground(p, Stack { item: cabbage, count: n });
    }
    // Out of the whirlwind's radius: it stays.
    w.place_ground(at(18, 4), Stack { item: cabbage, count: 5 });
    assert_eq!(bend(&mut w, &defs, "whirlwind", at(10, 4)), BendOutcome::Done);
    assert_eq!(w.stored_total(cabbage), 9, "all three stacks in reach went to the stockpile");
    let ground: Vec<Pos> = w.ground.keys().copied().collect();
    assert_eq!(ground, [at(18, 4)]);
    assert!(
        !w.jobs().iter().any(|j| matches!(j.kind, JobKind::Haul { pos } if pos != at(18, 4))),
        "the blown stacks took their haul jobs with them"
    );
}

#[test]
fn a_whirlwind_needs_a_stack_nearby_and_room_for_it() {
    let defs = Defs::bundled();
    let map = field(&defs, |_| Terrain::Land);
    let mut w = world(&defs, map, Nation::Air, &[at(10, 4)]);
    let whirl = id(&defs, "whirlwind");
    let bend_cmd = |pos| Command::Bend { ability: whirl, pos };
    assert_eq!(w.apply(bend_cmd(at(10, 4)), &defs), refused("no stacks nearby to blow"));
    let cabbage = defs.item_id("cabbage").unwrap();
    w.place_ground(at(11, 4), Stack { item: cabbage, count: 3 });
    assert_eq!(w.apply(bend_cmd(at(10, 4)), &defs), refused("no stockpile with room in reach"));
    w.zones.insert(at(4, 4));
    assert_eq!(w.apply(bend_cmd(at(10, 4)), &defs), Ok(()));
}

// ---- Causeway ----

/// An Earth settlement with a river (or lake) in columns 5 to `last`, its master on the west
/// bank.
fn river_world(defs: &Defs, water: Terrain, last: i32) -> World {
    let map = field(defs, |x| if (5..=last).contains(&x) { water } else { Terrain::Land });
    world(defs, map, Nation::Earth, &[at(3, 3)])
}

#[test]
fn a_causeway_raises_a_line_from_the_bank_and_stops_at_land() {
    let defs = Defs::bundled();
    let mut w = river_world(&defs, Terrain::River, 7);
    let far = at(15, 3);
    assert_ne!(w.regions().region(at(3, 3)), w.regions().region(far));
    assert_eq!(bend(&mut w, &defs, "causeway", at(5, 3)), BendOutcome::Done);
    for x in 5..=7 {
        assert_eq!(w.map[at(x, 3)].terrain, Terrain::Ford, "x = {x}");
    }
    assert_eq!(w.map[at(8, 3)].terrain, Terrain::Land, "the line stops at the far bank");
    assert_eq!(w.map[at(5, 2)].terrain, Terrain::River, "only the one line");
    assert_eq!(w.bend_events().next_back().unwrap().end, Some(at(7, 3)));
    assert_eq!(w.regions().region(at(3, 3)), w.regions().region(far), "regions recomputed");
}

#[test]
fn a_causeway_is_at_most_five_tiles_long() {
    let defs = Defs::bundled();
    let mut w = river_world(&defs, Terrain::Lake, 11);
    assert_eq!(bend(&mut w, &defs, "causeway", at(5, 3)), BendOutcome::Done);
    let fords = (5..=11).filter(|&x| w.map[at(x, 3)].terrain == Terrain::Ford).count();
    assert_eq!(fords, 5);
    assert_eq!(w.map[at(10, 3)].terrain, Terrain::Lake);
}

#[test]
fn a_causeway_needs_a_real_bank() {
    let defs = Defs::bundled();
    let mut w = river_world(&defs, Terrain::River, 9);
    let causeway = id(&defs, "causeway");
    let cmd = Command::Bend { ability: causeway, pos: at(7, 3) };
    assert_eq!(w.apply(cmd, &defs), refused("needs dry ground beside it"));
}

// ---- Ice Bridge ----

#[test]
fn ice_is_walkable_but_not_water_or_open_ground() {
    assert!(Terrain::Ice.is_walkable());
    assert!(!Terrain::Ice.is_water() && !Terrain::Ice.is_fresh());
}

#[test]
fn an_ice_bridge_reaches_a_second_island() {
    let defs = Defs::bundled();
    // Land in columns 0 to 3, six tiles of sea, then a second island from column 10.
    let map = field(&defs, |x| if (4..=9).contains(&x) { Terrain::Water } else { Terrain::Land });
    let mut w = world(&defs, map, Nation::Water, &[at(2, 3)]);
    let island = at(15, 3);
    assert_ne!(w.regions().region(at(2, 3)), w.regions().region(island));
    assert_eq!(bend(&mut w, &defs, "ice_bridge", at(4, 3)), BendOutcome::Done);
    for x in 4..=9 {
        assert_eq!(w.map[at(x, 3)].terrain, Terrain::Ice, "x = {x}");
    }
    assert_eq!(w.regions().region(at(2, 3)), w.regions().region(island));
    // Permanent, like a ford: nothing is queued to thaw it.
    assert!(w.reverts.is_empty());
    let cmd = Command::Bend { ability: id(&defs, "ice_bridge"), pos: at(4, 3) };
    assert_eq!(w.apply(cmd, &defs), refused("already ice"));
}

#[test]
fn an_ice_bridge_stops_at_land() {
    let defs = Defs::bundled();
    let map = field(&defs, |x| if (4..=6).contains(&x) { Terrain::Lake } else { Terrain::Land });
    let mut w = world(&defs, map, Nation::Water, &[at(2, 3)]);
    assert_eq!(bend(&mut w, &defs, "ice_bridge", at(4, 3)), BendOutcome::Done);
    assert_eq!(w.map[at(6, 3)].terrain, Terrain::Ice);
    assert_eq!(w.map[at(7, 3)].terrain, Terrain::Land);
}

#[test]
fn a_novice_cannot_bend_a_master_technique() {
    let defs = Defs::bundled();
    let map = field(&defs, |x| if (4..=9).contains(&x) { Terrain::Water } else { Terrain::Land });
    let mut w = World::with_map(1, map, Nation::Water, &[at(2, 3)], &defs);
    let cmd = Command::Bend { ability: id(&defs, "ice_bridge"), pos: at(4, 3) };
    assert!(w.apply(cmd, &defs).is_err());
}

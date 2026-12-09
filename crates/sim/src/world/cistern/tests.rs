use super::*;
use crate::defs::{BiomeId, Terrain};
use crate::geom::{Footprint, Grid};
use crate::mapgen::Tile;
use crate::world::Task;

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

/// A 50x12 field of land, with `water` in the columns `cols`.
fn field(water: Terrain, cols: std::ops::RangeInclusive<i32>) -> TileMap {
    Grid::from_fn(50, 12, |p| Tile {
        elevation: 100,
        temperature: 128,
        moisture: 128,
        terrain: if cols.contains(&p.x) { water } else { Terrain::Land },
        biome: BiomeId(0),
        resource: None,
        building: None,
    })
}

/// Where the Cistern stands.
const CISTERN: Pos = Pos::new(20, 5);

fn setup(map: TileMap, units: &[Pos]) -> (World, Defs) {
    let defs = Defs::bundled();
    let mut w = World::with_map(1, map, Nation::Earth, units, &defs);
    w.raise(Footprint::single(CISTERN), defs.building_id("cistern").unwrap(), &defs);
    (w, defs)
}

fn drinks(w: &World, defs: &Defs) -> u32 {
    w.cistern_water(CISTERN, defs).unwrap().0
}

fn run_until(w: &mut World, defs: &Defs, limit: u64, mut done: impl FnMut(&World) -> bool) {
    for _ in 0..limit {
        if done(w) {
            return;
        }
        w.tick(defs);
    }
    panic!("not done after {limit} ticks");
}

#[test]
fn a_finished_cistern_starts_full() {
    let (w, defs) = setup(field(Terrain::River, 99..=99), &[at(0, 0)]);
    assert_eq!(w.cistern_water(CISTERN, &defs), Some((10, 10)));
    assert_eq!(w.cistern_water(at(0, 0), &defs), None);
}

#[test]
fn a_thirsty_unit_far_from_water_drinks_at_the_cistern() {
    // The only river is 25 tiles off, at the far east edge.
    let (mut w, defs) = setup(field(Terrain::River, 45..=49), &[at(23, 5)]);
    w.units[0].needs.thirst = defs.needs.thirst.low - 1.0;
    w.tick(&defs);
    assert_eq!(w.units[0].task(), Some(Task::Drink));
    let stand = *w.units[0].route.as_ref().and_then(|r| r.first()).unwrap();
    assert_eq!(Footprint::single(CISTERN).distance(stand), 1, "beside the cistern: {stand:?}");
    run_until(&mut w, &defs, 500, |w| w.units[0].task().is_none());
    assert!(w.units[0].needs.thirst > defs.needs.thirst.low + 10.0);
    assert_eq!(drinks(&w, &defs), 9, "the drink spent one");
}

#[test]
fn on_a_sea_coast_a_near_cistern_is_preferred_and_makes_nobody_sick() {
    // The sea is right beside the unit; the cistern is a short walk inland.
    let (mut w, defs) = setup(field(Terrain::Water, 25..=49), &[at(24, 5)]);
    w.difficulty = Some("normal".into());
    assert!(w.knobs(&defs).harm > 0.0);
    w.units[0].needs.thirst = defs.needs.thirst.low - 1.0;
    w.tick(&defs);
    assert_eq!(w.units[0].task(), Some(Task::Drink));
    let stand = *w.units[0].route.as_ref().and_then(|r| r.first()).unwrap();
    assert_eq!(Footprint::single(CISTERN).distance(stand), 1, "the fresh cistern: {stand:?}");
    run_until(&mut w, &defs, 500, |w| w.units[0].task().is_none());
    assert_eq!(drinks(&w, &defs), 9);
    assert_eq!(w.units[0].sick_until, None);
}

#[test]
fn a_drinker_beside_a_river_drinks_the_river_and_the_cistern_keeps() {
    let (mut w, defs) = setup(field(Terrain::River, 22..=22), &[at(21, 5)]);
    w.units[0].needs.thirst = defs.needs.thirst.low - 1.0;
    run_until(&mut w, &defs, 500, |w| w.units[0].task() == Some(Task::Drink));
    run_until(&mut w, &defs, 500, |w| w.units[0].task().is_none());
    assert!(w.units[0].needs.thirst > defs.needs.thirst.low + 10.0);
    assert_eq!(drinks(&w, &defs), 10);
}

#[test]
fn a_crowd_drains_it_and_the_rest_walk_to_the_river() {
    let units: Vec<Pos> = (0..5).map(|n| at(18 + n, 7)).collect();
    let (mut w, defs) = setup(field(Terrain::River, 45..=49), &units);
    w.anchored_mut(CISTERN).unwrap().water = Some(2 * MILLI);
    for u in &mut w.units {
        u.needs.thirst = defs.needs.thirst.low - 1.0;
    }
    run_until(&mut w, &defs, 20_000, |w| {
        w.units.iter().all(|u| u.needs.thirst > defs.needs.thirst.low + 10.0)
    });
    assert_eq!(drinks(&w, &defs), 0, "drained");
    let at_river = w.units.iter().filter(|u| u.pos.x >= 43).count();
    assert!(at_river >= 3, "the rest went to the river: {:?}", w.units.iter().map(|u| u.pos));
    // Empty, it is no spot to drink at.
    assert!(w.cistern_spots(&defs).0.is_empty());
}

#[test]
fn it_refills_outside_winter_and_not_in_winter() {
    let (mut w, defs) = setup(field(Terrain::River, 99..=99), &[at(0, 0)]);
    let minute = 60 * TICKS_PER_SECOND as u64;
    w.anchored_mut(CISTERN).unwrap().water = Some(0);
    assert_eq!(w.season(&defs).id, "spring");
    for m in 1..=4 {
        w.tick = m * minute;
        w.tick_cisterns(&defs);
    }
    assert_eq!(w.anchored(CISTERN).unwrap().water, Some(2 * MILLI), "half a drink a minute");
    // Not between whole minutes.
    w.tick += 1;
    w.tick_cisterns(&defs);
    assert_eq!(drinks(&w, &defs), 2);
    // Never past capacity.
    for m in 5..=40 {
        w.tick = m * minute;
        w.tick_cisterns(&defs);
    }
    assert_eq!(drinks(&w, &defs), 10);

    // Winter: frozen, nothing.
    let season = (defs.seasons.calendar.season_minutes * 60.0) as u64 * TICKS_PER_SECOND as u64;
    w.anchored_mut(CISTERN).unwrap().water = Some(0);
    let winter = 3 * season;
    for m in 0..10 {
        w.tick = winter + m * minute;
        assert_eq!(w.season(&defs).id, "winter");
        w.tick_cisterns(&defs);
    }
    assert_eq!(w.anchored(CISTERN).unwrap().water, Some(0));
}

#[test]
fn the_water_is_saved_and_a_save_without_it_reads_as_none() {
    let (w, _) = setup(field(Terrain::River, 99..=99), &[at(0, 0)]);
    let b = w.anchored(CISTERN).unwrap();
    let json = serde_json::to_string(b).unwrap();
    assert!(json.contains("\"water\":10000"), "{json}");
    let back: crate::world::buildings::Building = serde_json::from_str(&json).unwrap();
    assert_eq!(back.water, Some(10 * MILLI));
}

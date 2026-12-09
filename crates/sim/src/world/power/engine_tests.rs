//! The Steam Engine burns wood (#433, docs/design/late-tree.md, owner question 4): no power while
//! its bunker is empty, and wood burns only while a powered building in its reach is worked.

use super::*;
use crate::defs::{BiomeId, Terrain};
use crate::geom::{Footprint, Grid};
use crate::jobs::{JobKind, Stack};
use crate::mapgen::Tile;
use crate::needs::Needs;
use crate::world::{Command, Task};

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

fn field() -> TileMap {
    Grid::from_fn(24, 16, |_| Tile {
        elevation: 100,
        temperature: 128,
        moisture: 128,
        terrain: Terrain::Land,
        biome: BiomeId(0),
        resource: None,
        building: None,
    })
}

const ENGINE: Pos = Pos::new(4, 4);
const HALL: Pos = Pos::new(8, 4);

/// A Fire settlement with a finished Steam Engine at `ENGINE` and a study hall beside it, in its
/// reach, seats open.
fn setup(units: &[Pos], defs: &Defs) -> World {
    let mut w = World::with_map(1, field(), Nation::Fire, units, defs);
    let engine = defs.building_id("steam_engine").unwrap();
    w.put_building(Footprint::new(ENGINE, 2, 2), engine, defs);
    let hall = defs.building_id("study_hall").unwrap();
    let def = defs.building(hall);
    let (width, height) = def.footprint;
    w.put_building(Footprint::new(HALL, width, height), hall, defs);
    w.open_study_seats(HALL, def.seats);
    w
}

fn fill(w: &mut World, count: u32) {
    w.anchored_mut(ENGINE).unwrap().fuel.as_mut().unwrap().count = count;
}

fn wood_in_bunker(w: &World) -> u32 {
    w.anchored(ENGINE).unwrap().fuel.unwrap().count
}

fn minutes(w: &mut World, defs: &Defs, n: u64) {
    for _ in 0..n * 60 * TICKS_PER_SECOND as u64 {
        for u in &mut w.units {
            u.needs = Needs::full(&defs.needs);
        }
        w.tick(defs);
    }
}

fn hall_footprint(w: &World) -> Footprint {
    w.footprint_at(HALL).unwrap()
}

#[test]
fn an_engine_with_an_empty_bunker_powers_nothing() {
    let defs = Defs::bundled();
    let mut w = setup(&[at(0, 0)], &defs);
    assert_eq!(wood_in_bunker(&w), 0, "it finishes empty");
    assert_eq!(w.power_for(hall_footprint(&w), &defs), None);
    assert_eq!(w.power_boost_millis(hall_footprint(&w), &defs), 1000);
    fill(&mut w, 3);
    let powered = w.power_for(hall_footprint(&w), &defs).expect("lit once fuelled");
    assert_eq!(powered.source, ENGINE);
}

#[test]
fn haulers_fill_the_bunker_from_stores() {
    let defs = Defs::bundled();
    let mut w = setup(&[at(1, 10)], &defs);
    let wood = defs.item_id("wood").unwrap();
    w.designate_stockpile(at(1, 12)).unwrap();
    w.stored.insert(at(1, 12), Stack { item: wood, count: 30 });
    w.tick(&defs);
    assert!(w.jobs.iter().any(|j| j.kind == JobKind::Refuel { pos: ENGINE }), "a Refuel opens");
    minutes(&mut w, &defs, 3);
    assert!(wood_in_bunker(&w) > 0, "a hauler tipped wood in");
    assert!(w.stored_total(wood) < 30, "out of stores");
}

#[test]
fn it_burns_only_while_a_powered_building_in_reach_is_worked() {
    let defs = Defs::bundled();
    let mut w = setup(&[at(12, 12)], &defs);
    fill(&mut w, 10);
    // Nobody studying: the engine idles and its wood keeps.
    minutes(&mut w, &defs, 3);
    assert_eq!(wood_in_bunker(&w), 10);
    assert_eq!(w.anchored(ENGINE).unwrap().fuel.unwrap().burned, 0);

    // A seat taken: it burns a log a minute.
    w.apply(Command::SetResearch { tech: defs.tech_id("pottery").unwrap() }, &defs).unwrap();
    let mut seated = false;
    for _ in 0..3_000 {
        w.units[0].needs = Needs::full(&defs.needs);
        w.tick(&defs);
        if matches!(w.units[0].task(), Some(Task::Study(_))) && w.units[0].inside().is_some() {
            seated = true;
            break;
        }
    }
    assert!(seated, "the settler took a seat");
    assert!(w.powering_work(ENGINE, &defs));
    minutes(&mut w, &defs, 3);
    let left = wood_in_bunker(&w);
    assert!((6..=8).contains(&left), "about a log a minute: {left} left");
}

#[test]
fn a_lightning_station_never_needs_fuel() {
    let defs = Defs::bundled();
    let station = defs.building_id("lightning_station").unwrap();
    assert!(defs.building(station).fuel.is_none());
    let mut w = World::with_map(1, field(), Nation::Fire, &[at(0, 0)], &defs);
    let (width, height) = defs.building(station).footprint;
    w.put_building(Footprint::new(ENGINE, width, height), station, &defs);
    let hall = defs.building_id("study_hall").unwrap();
    let (hw, hh) = defs.building(hall).footprint;
    w.put_building(Footprint::new(HALL, hw, hh), hall, &defs);
    assert!(w.power_for(w.footprint_at(HALL).unwrap(), &defs).is_some());
    w.tick(&defs);
    assert!(!w.jobs.iter().any(|j| matches!(j.kind, JobKind::Refuel { .. })));
}

#[test]
fn sun_warriors_makes_the_engine_fuel_free() {
    let defs = Defs::bundled();
    let mut w = setup(&[at(0, 0)], &defs);
    assert!(w.power_for(hall_footprint(&w), &defs).is_none());
    w.research.grant(defs.tech_id("sun_warriors").unwrap());
    assert!(w.power_for(hall_footprint(&w), &defs).is_some(), "lit with an empty bunker");
    w.tick(&defs);
    assert!(!w.jobs.iter().any(|j| j.kind == JobKind::Refuel { pos: ENGINE }));
}

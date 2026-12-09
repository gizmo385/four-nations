//! Festivals (#365, docs/design/bending.md, "More abilities and the route to mastery"): each
//! nation's adept bend brings a newcomer now when growth's conditions hold, at most once per
//! `cooldown_minutes` across the settlement.

use super::*;
use crate::geom::Grid;
use crate::mapgen::Tile;
use crate::needs::Needs;

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

fn field() -> TileMap {
    Grid::from_fn(21, 9, |_| Tile {
        elevation: 100,
        temperature: 128,
        moisture: 128,
        terrain: Terrain::Land,
        biome: BiomeId(0),
        resource: None,
        building: None,
    })
}

/// Makes unit `i` an adept of its own nation: enough bends in enough forms.
fn make_adept(w: &mut World, defs: &Defs, i: usize) {
    let nation = w.nation_of(&w.units[i]);
    w.units[i].bends = defs.mastery.adept_bends_for(nation);
    w.units[i].bends_by.clear();
    let forms: Vec<AbilityId> = defs
        .abilities
        .iter()
        .enumerate()
        .filter(|(_, a)| !a.is_joint() && a.nation == nation && a.rank.is_none())
        .take(defs.mastery.adept_forms as usize)
        .map(|(n, _)| AbilityId(n as u16))
        .collect();
    for f in forms {
        w.units[i].bends_by.insert(f, 1);
    }
    assert_eq!(w.rank_of(&w.units[i], defs).rank, Rank::Adept);
}

/// An Earth settlement of one adept at (10, 4), with two beds and food enough for a newcomer.
fn world(defs: &Defs) -> World {
    let mut w = World::with_map(1, field(), Nation::Earth, &[at(10, 4)], defs);
    w.units[0].needs = Needs::full(&defs.needs);
    make_adept(&mut w, defs, 0);
    let bed = defs.building_id("bed").unwrap();
    for x in [3, 4] {
        w.put_building(crate::geom::Footprint::single(at(x, 1)), bed, defs);
    }
    let fish = defs.item_id("fish").unwrap();
    let count = defs.needs.growth.food_per_newcomer + 10;
    w.stored.insert(at(0, 4), Stack { item: fish, count });
    w
}

fn lanterns(defs: &Defs) -> AbilityId {
    defs.ability_id("stone_lanterns").unwrap()
}

fn festival(w: &mut World, defs: &Defs, pos: Pos) -> Result<(), CommandError> {
    w.apply(Command::Bend { ability: lanterns(defs), pos }, defs)
}

/// Runs until the latest bend finishes, keeping everyone fed, and returns its outcome.
fn finish(w: &mut World, defs: &Defs) -> BendOutcome {
    let events = w.bend_events().count();
    for _ in 0..3_000 {
        if w.bend_events().count() > events {
            return w.bend_events().next_back().unwrap().outcome.clone();
        }
        for u in &mut w.units {
            u.needs = Needs::full(&defs.needs);
            u.chi = defs.chi.max;
        }
        w.tick(defs);
    }
    panic!("the festival never finished");
}

#[test]
fn every_nation_has_one_adept_festival() {
    let defs = Defs::bundled();
    for (id, nation) in [
        ("fire_days", Nation::Fire),
        ("moon_festival", Nation::Water),
        ("stone_lanterns", Nation::Earth),
        ("airball", Nation::Air),
    ] {
        let a = defs.ability(defs.ability_id(id).unwrap());
        assert_eq!(a.nation, nation, "{id}");
        assert_eq!(a.rank, Some(Rank::Adept), "{id}");
        assert_eq!(a.unlocked_by, None, "{id}");
        assert_eq!((a.chi, a.work), (50.0, 20.0), "{id}");
        assert_eq!(a.effect, Effect::Festival { cooldown_minutes: 30.0 }, "{id}");
    }
}

#[test]
fn a_festival_brings_a_newcomer_when_the_conditions_hold() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    let draw = w.draw;
    festival(&mut w, &defs, at(10, 6)).unwrap();
    assert_eq!(finish(&mut w, &defs), BendOutcome::Done);
    assert_eq!(w.units.len(), 2, "one newcomer joined");
    assert!(w.units[1].homeward, "it walks in like any newcomer");
    // Draw and its own arrival clock are untouched.
    assert_eq!(w.last_arrival, None);
    assert!(w.draw >= draw);
}

#[test]
fn a_second_festival_inside_the_cooldown_is_refused() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    // A third bed, so the second festival would otherwise have room.
    let bed = defs.building_id("bed").unwrap();
    w.put_building(crate::geom::Footprint::single(at(5, 1)), bed, &defs);
    festival(&mut w, &defs, at(10, 6)).unwrap();
    assert_eq!(finish(&mut w, &defs), BendOutcome::Done);
    let chi = w.units[0].chi;
    let refused = festival(&mut w, &defs, at(10, 6));
    assert_eq!(
        refused,
        Err(CommandError::Bend(BendError::InvalidTarget("a festival was held too recently")))
    );
    assert_eq!(w.units[0].chi, chi, "no chi spent");
    // Once the cooldown has passed it can be held again.
    w.tick += minutes_to_ticks_min1(30.0);
    festival(&mut w, &defs, at(10, 6)).unwrap();
}

#[test]
fn no_free_bed_or_no_food_refuses_a_festival() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    w.stored.clear();
    assert_eq!(
        festival(&mut w, &defs, at(10, 6)),
        Err(CommandError::Bend(BendError::InvalidTarget(
            "not enough food in stores for a newcomer"
        )))
    );
    let mut w = world(&defs);
    // A second settler fills the second bed.
    assert!(w.spawn_newcomer(&defs));
    assert_eq!(
        festival(&mut w, &defs, at(10, 6)),
        Err(CommandError::Bend(BendError::InvalidTarget("no free bed for a newcomer")))
    );
    assert_eq!(w.bend_events().count(), 0);
}

#[test]
fn a_novice_cannot_claim_a_festival() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    w.units[0].bends = 0;
    w.units[0].bends_by.clear();
    assert!(!w.can_cast(&w.units[0], lanterns(&defs), &defs));
    make_adept(&mut w, &defs, 0);
    assert!(w.can_cast(&w.units[0], lanterns(&defs), &defs));
}

//! Healing Water (#392, docs/design/harm.md): the `heal` effect mends everyone hurt within its
//! radius at once and cures sickness, and it can't be designated with nobody hurt or sick.

use super::*;
use crate::geom::Grid;
use crate::mapgen::Tile;
use crate::needs::Needs;

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

/// A 12x8 temperate field.
fn field() -> TileMap {
    Grid::from_fn(12, 8, |_| Tile {
        elevation: 100,
        temperature: 128,
        moisture: 128,
        terrain: Terrain::Land,
        biome: BiomeId(0),
        resource: None,
        building: None,
    })
}

/// Water settlers at (3, 3), (4, 4) and a bender at (9, 3), every need full, `spirit_water` known.
fn world(defs: &Defs) -> World {
    let mut w = World::with_map(1, field(), Nation::Water, &[at(3, 3), at(4, 4), at(9, 3)], defs);
    w.research.grant(defs.tech_id("healing").unwrap());
    w.research.grant(defs.tech_id("spirit_water").unwrap());
    w.refresh_modifiers(defs);
    for u in &mut w.units {
        u.needs = Needs::full(&defs.needs);
    }
    w
}

fn healing_water(defs: &Defs) -> AbilityId {
    defs.ability_id("healing_water").unwrap()
}

/// Keeps units 0 and 1 asleep where they lie, so idle wandering never takes them out of reach.
fn hold_still(w: &mut World) {
    for u in &mut w.units[..2] {
        u.needs.energy = 10.0;
        u.need_task = Some(Task::Sleep);
        u.route = None;
    }
}

/// Designates Healing Water on `pos` and runs until the bend finishes, which it should.
fn heal(w: &mut World, defs: &Defs, pos: Pos) {
    w.units[2].chi = defs.chi.max;
    w.apply(Command::Bend { ability: healing_water(defs), pos }, defs).unwrap();
    let events = w.bend_events().count();
    for _ in 0..2_000 {
        if w.bend_events().count() > events {
            break;
        }
        hold_still(w);
        w.tick(defs);
    }
    assert_eq!(w.bend_events().next_back().map(|e| &e.outcome), Some(&BendOutcome::Done));
}

#[test]
fn healing_water_is_data_and_comes_with_spirit_water() {
    let defs = Defs::bundled();
    let def = defs.ability(healing_water(&defs));
    assert_eq!(def.nation, Nation::Water);
    assert_eq!(def.chi, 40.0);
    assert_eq!(def.unlocked_by, defs.tech_id("spirit_water"));
    assert_eq!(def.effect, Effect::Heal { radius: 2, health: 30.0, cures_sickness: true });
}

#[test]
fn two_hurt_units_in_range_both_heal() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    w.units[0].needs.health = 20.0;
    w.units[1].needs.health = 20.0;
    heal(&mut w, &defs, at(3, 4));
    let gain = 30.0 * w.modifiers().get("water_work").unwrap();
    for u in &w.units[..2] {
        // Passive regen while they waited adds a little on top; the bend itself is the jump.
        assert!(
            u.needs.health >= 20.0 + gain,
            "health {}, want at least {}",
            u.needs.health,
            20.0 + gain
        );
        assert!(u.needs.health < 20.0 + gain + 5.0, "health {}", u.needs.health);
    }
}

#[test]
fn a_sick_unit_is_cured() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    w.units[0].sick_until = Some(w.tick + 1_000_000);
    heal(&mut w, &defs, at(3, 4));
    assert_eq!(w.units[0].sick_until, None);
    assert!(w.harm_events().any(|e| e.kind == HarmEventKind::Recovered));
}

#[test]
fn designating_with_nobody_hurt_or_sick_fails_without_spending_chi() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    w.units[2].chi = defs.chi.max;
    // Someone hurt, but out of reach: still nobody here.
    w.units[2].needs.health = 20.0;
    let refused = w.apply(Command::Bend { ability: healing_water(&defs), pos: at(3, 4) }, &defs);
    assert_eq!(
        refused,
        Err(CommandError::Bend(BendError::InvalidTarget("nobody here is hurt or sick")))
    );
    assert_eq!(w.units[2].chi, defs.chi.max);
    assert_eq!(w.bend_events().count(), 0);
}

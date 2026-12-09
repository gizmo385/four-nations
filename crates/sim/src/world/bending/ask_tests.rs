//! Asking one bender (#367, `Command::BendFor`): a reserved bend is claimed only by the unit it
//! was asked of, waits for that unit's chi, opens to everyone once that unit is gone, and replays
//! the same from a log.

use super::*;
use crate::geom::Grid;
use crate::mapgen::Tile;
use crate::needs::Needs;

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

/// A 13x7 plains field with a river in column 5.
fn field(defs: &Defs) -> TileMap {
    let plains = BiomeId(defs.biomes.iter().position(|b| b.id == "plains").unwrap() as u8);
    Grid::from_fn(13, 7, |p| Tile {
        elevation: 100,
        temperature: 128,
        moisture: 128,
        terrain: if p.x == 5 { Terrain::River } else { Terrain::Land },
        biome: plains,
        resource: None,
        building: None,
    })
}

/// Two Earth settlers: unit 0 right beside the river, unit 1 far from it, both full of chi.
fn world(defs: &Defs) -> World {
    let mut w = World::with_map(1, field(defs), Nation::Earth, &[at(4, 3), at(0, 0)], defs);
    for u in &mut w.units {
        u.chi = defs.chi.max;
    }
    w
}

fn raise(defs: &Defs) -> AbilityId {
    defs.ability_id("raise_earth").unwrap()
}

/// Ticks `w`, keeping everyone fed so no need interrupts.
fn step(w: &mut World, defs: &Defs) {
    for u in &mut w.units {
        u.needs = Needs::full(&defs.needs);
    }
    w.tick(defs);
}

fn claimant(w: &World) -> Option<UnitId> {
    w.jobs().iter().find(|j| matches!(j.kind, JobKind::Bend { .. })).and_then(|j| j.claimed_by)
}

#[test]
fn only_the_named_unit_claims_a_reserved_bend() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    let far = w.units[1].id;
    w.apply(Command::BendFor { ability: raise(&defs), pos: at(5, 3), caster: far }, &defs).unwrap();
    assert_eq!(w.bend_caster_at(at(5, 3)), Some(far));
    // Unit 0 stands right beside it, but it isn't theirs; unit 1 walks over and does it.
    let events = w.bend_events().count();
    for _ in 0..3_000 {
        if w.bend_events().count() > events {
            break;
        }
        if let Some(c) = claimant(&w) {
            assert_eq!(c, far, "only the named unit claims it");
        }
        step(&mut w, &defs);
    }
    let done = w.bend_events().next_back().unwrap();
    assert_eq!((done.unit, done.outcome), (far, BendOutcome::Done));
}

#[test]
fn a_reserved_bend_waits_for_its_caster_s_chi() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    let near = w.units[0].id;
    w.units[0].chi = 0.0;
    w.apply(Command::BendFor { ability: raise(&defs), pos: at(5, 3), caster: near }, &defs)
        .unwrap();
    // Unit 1 has the chi but isn't asked; unit 0 is asked but has none: nobody claims it yet.
    for _ in 0..200 {
        w.units[0].chi = 0.0;
        step(&mut w, &defs);
        assert_eq!(claimant(&w), None);
    }
    // Once unit 0's chi covers the cost, it claims the bend.
    w.units[0].chi = defs.chi.max;
    for _ in 0..200 {
        step(&mut w, &defs);
    }
    assert!(claimant(&w) == Some(near) || w.bend_events().any(|e| e.unit == near));
}

#[test]
fn a_reserved_bend_opens_to_everyone_once_its_caster_is_gone() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    let far = w.units[1].id;
    w.units[1].chi = 0.0;
    w.apply(Command::BendFor { ability: raise(&defs), pos: at(5, 3), caster: far }, &defs).unwrap();
    for _ in 0..100 {
        w.units[1].chi = 0.0;
        step(&mut w, &defs);
    }
    assert_eq!(claimant(&w), None);
    w.units.retain(|u| u.id != far);
    assert_eq!(w.bend_caster_at(at(5, 3)), None);
    let near = w.units[0].id;
    let events = w.bend_events().count();
    for _ in 0..3_000 {
        if w.bend_events().count() > events {
            break;
        }
        step(&mut w, &defs);
    }
    assert_eq!(w.bend_events().next_back().unwrap().unit, near);
}

#[test]
fn asking_someone_who_cant_cast_it_is_refused() {
    let defs = Defs::bundled();
    let mut w = world(&defs);
    let nobody = UnitId(999);
    let bore = defs.ability_id("bore_tunnel").unwrap();
    let near = w.units[0].id;
    // Bore Tunnel needs Tunneling: refused as locked before the caster is even weighed.
    assert!(matches!(
        w.apply(Command::BendFor { ability: bore, pos: at(5, 3), caster: near }, &defs),
        Err(CommandError::Bend(BendError::Locked { .. }))
    ));
    assert_eq!(
        w.apply(Command::BendFor { ability: raise(&defs), pos: at(5, 3), caster: nobody }, &defs),
        Err(CommandError::Bend(BendError::CantCast { caster: nobody, ability: raise(&defs) }))
    );
    assert!(w.bend_designations().next().is_none());
}

#[test]
fn a_game_with_reservations_replays_the_same() {
    let defs = Defs::bundled();
    let run = || {
        let mut w = world(&defs);
        let far = w.units[1].id;
        w.apply(Command::BendFor { ability: raise(&defs), pos: at(5, 3), caster: far }, &defs)
            .unwrap();
        w.apply(Command::Bend { ability: raise(&defs), pos: at(5, 5) }, &defs).unwrap();
        for _ in 0..2_000 {
            step(&mut w, &defs);
        }
        let events: Vec<_> = w.bend_events().map(|e| (e.tick, e.unit, e.pos)).collect();
        (events, w.units.iter().map(|u| u.pos).collect::<Vec<_>>())
    };
    let a = run();
    assert_eq!(a.0.len(), 2, "both bends finished");
    assert_eq!(a, run());
}

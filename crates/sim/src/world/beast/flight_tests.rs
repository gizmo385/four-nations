//! #254: the sky bison flies over mountains, water and trees (`[beast.flight]`).

use super::*;
use crate::defs::Terrain;
use crate::geom::Grid;
use crate::mapgen::Tile;
use crate::path::{self, path_cost};

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

/// The stable's anchor: its door is (4, 8).
const STABLE: Pos = Pos::new(4, 6);

/// A 40x12 field of land cut top to bottom at column 20 by `wall`.
fn field(defs: &Defs, wall: Terrain) -> TileMap {
    let plains = defs.biome_id("plains").unwrap();
    Grid::from_fn(40, 12, |p| Tile {
        elevation: 100,
        temperature: 128,
        moisture: 128,
        terrain: if p.x == 20 { wall } else { Terrain::Land },
        biome: plains,
        resource: None,
        building: None,
    })
}

/// An Air world over `field(wall)` with a stockpile at (2..=5, 2), a finished Bison Stable and
/// no settlers, ticked once so the bison stands at its door.
fn setup(wall: Terrain, defs: &Defs) -> World {
    let mut w = World::with_map(1, field(defs, wall), Nation::Air, &[], defs);
    for x in 2..=5 {
        w.designate_stockpile(at(x, 2)).unwrap();
    }
    w.raise(Footprint::new(STABLE, 2, 2), defs.building_id("bison_stable").unwrap(), defs);
    w.tick(defs);
    w
}

fn bison(w: &World) -> &Unit {
    w.beasts().next().expect("the bison")
}

#[test]
fn the_sky_bison_flies_by_its_row_s_rules() {
    let defs = Defs::bundled();
    let row = defs.beast(defs.beast_id("sky_bison").unwrap());
    let fly = row.flight.as_ref().expect("the bison flies");
    for t in [Terrain::Mountain, Terrain::Water, Terrain::Lake, Terrain::River, Terrain::Land] {
        assert_eq!(fly.terrain_cost(t), Some(1), "{t:?}");
    }
    assert!(!fly.resources_block, "over the trees");
    // The herd beasts and the badgermole walk.
    for id in ["ostrich_horse", "komodo_rhino", "badgermole"] {
        if let Some(b) = defs.beast_id(id) {
            assert!(defs.beast(b).flight.is_none(), "{id}");
        }
    }
}

#[test]
fn bad_flight_data_is_refused() {
    let beasts = crate::defs::BEASTS_FILE;
    let lava = beasts.replacen("over = [\"mountain\",", "over = [\"lava\",", 1);
    assert_ne!(lava, beasts);
    let e = Defs::bundled().with_beasts(&lava).expect_err("lava").0;
    assert!(e.contains("unknown terrain \"lava\""), "{e}");
    let empty = beasts.replacen(
        "over = [\"mountain\", \"water\", \"lake\", \"river\", \"canal\", \"flooded\"]",
        "over = []",
        1,
    );
    let e = Defs::bundled().with_beasts(&empty).expect_err("empty").0;
    assert!(e.contains("at least one terrain"), "{e}");
}

#[test]
fn a_flying_bison_crosses_what_settlers_walk_around() {
    let defs = Defs::bundled();
    for wall in [Terrain::Mountain, Terrain::Water, Terrain::Lake] {
        let w = setup(wall, &defs);
        let b = bison(&w);
        let (west, east) = (at(10, 5), at(30, 5));
        assert!(path::find(&w.map, west, east, &w.rules).is_none(), "{wall:?}: walkers can't");
        let route = path::find(&w.map, west, east, w.rules_for(b)).expect("the bison can");
        assert_eq!(path_cost(&w.map, &route, w.rules_for(b)), 20 * path::STRAIGHT, "straight");
    }
}

#[test]
fn a_bison_hauls_across_a_mountain_no_settler_can_cross() {
    let defs = Defs::bundled();
    let mut w = setup(Terrain::Mountain, &defs);
    let wood = defs.item_id("wood").unwrap();
    w.place_ground(at(32, 5), Stack { item: wood, count: 20 });
    for _ in 0..3_000 {
        w.tick(&defs);
        if w.stored_total(wood) == 20 {
            break;
        }
    }
    assert_eq!(w.stored_total(wood), 20, "flown back over the ridge");
    // Then it flies home and stands at its door.
    for _ in 0..1_000 {
        w.tick(&defs);
    }
    assert_eq!(bison(&w).pos, at(4, 8));
}

#[test]
fn a_bison_whose_stable_falls_over_water_sets_its_load_down_on_land() {
    let defs = Defs::bundled();
    let mut w = setup(Terrain::Lake, &defs);
    let wood = defs.item_id("wood").unwrap();
    w.place_ground(at(32, 5), Stack { item: wood, count: 20 });
    // Fly until it's over the lake with the load.
    let mut over = false;
    for _ in 0..3_000 {
        w.tick(&defs);
        let b = bison(&w);
        if b.carrying.is_some() && w.map[b.pos].terrain == Terrain::Lake {
            over = true;
            break;
        }
    }
    assert!(over, "it crossed the lake carrying the wood");
    assert!(w.is_flying(bison(&w)), "over the lake it is in the air");
    let door = w.units.iter().find(|u| u.is_beast()).map(|u| u.beast.unwrap().home).unwrap();
    assert!(w.map[door].terrain == Terrain::Land);
    let anchor = w.building_record(STABLE).unwrap().anchor;
    let key = w.map[anchor].building.unwrap().key();
    w.remove_building(key, &defs).expect("it stood");
    w.tick(&defs);
    assert_eq!(w.beasts().count(), 0);
    let landed: Vec<Pos> = w.ground.keys().copied().collect();
    assert!(
        landed.iter().all(|&p| w.rules.passable(&w.map[p])),
        "the wood is where settlers can walk: {landed:?}"
    );
}

#[test]
fn flight_survives_a_save_round_trip() {
    let defs = Defs::bundled();
    let w = setup(Terrain::Mountain, &defs);
    let back = World::load(&w.save(&defs).unwrap(), &defs).unwrap();
    let b = bison(&back);
    assert!(!back.is_flying(b), "at its door, on the ground");
    assert_eq!(back.rules_for(b), defs.beast(b.beast.unwrap().id).flight.as_ref().unwrap());
}

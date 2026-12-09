//! #201: `water_travel`'s canoes. The tech's `terrain_cost` opens lakes, rivers and canals to
//! the settlement's move rules, so routes and regions cross them; the open sea stays shut.

use super::*;
use crate::defs::Terrain;
use crate::geom::Grid;
use crate::mapgen::Tile;
use crate::path::{self, MoveRules, path_cost};

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

/// A 12x6 field of land cut top to bottom by `water` in column 6.
fn field(defs: &Defs, water: Terrain) -> TileMap {
    let plains = defs.biome_id("plains").unwrap();
    Grid::from_fn(12, 6, |p| Tile {
        elevation: 100,
        temperature: 128,
        moisture: 128,
        terrain: if p.x == 6 { water } else { Terrain::Land },
        biome: plains,
        resource: None,
        building: None,
    })
}

fn world(water: Terrain, techs: &[&str], defs: &Defs) -> World {
    let mut w = World::with_map(1, field(defs, water), Nation::Water, &[at(2, 2)], defs);
    for t in techs {
        w.research.grant(defs.tech_id(t).unwrap());
    }
    w.refresh_modifiers(defs);
    w
}

fn crosses(w: &mut World, from: Pos, to: Pos) -> bool {
    let rules = w.rules_for(&w.units[0]).clone();
    let found = path::find(&w.map, from, to, &rules).is_some();
    assert_eq!(found, w.regions().connected(from, to), "regions agree with the search");
    found
}

fn with_research(extra: &str) -> Result<Defs, crate::defs::DefsError> {
    let mut files = crate::defs::BUNDLED_FILES;
    let research = format!("{}\n{extra}\n", files[3]);
    files[3] = &research;
    Defs::from_files(files)
}

#[test]
fn water_travel_is_data() {
    let defs = Defs::bundled();
    let t = defs.tech(defs.tech_id("water_travel").unwrap());
    assert_eq!(t.nation, Some(Nation::Water));
    let costs: Vec<(&str, u32)> =
        t.unlocks.terrain_cost.iter().map(|(k, &v)| (k.as_str(), v)).collect();
    assert_eq!(costs, [("canal", 2), ("lake", 3), ("river", 3)]);
    // No other tech opens terrain, so no other nation crosses water.
    let others: Vec<&str> = defs
        .techs
        .iter()
        .filter(|t| !t.unlocks.terrain_cost.is_empty() && t.id != "water_travel")
        .map(|t| t.id.as_str())
        .collect();
    assert!(others.is_empty(), "{others:?}");
}

#[test]
fn terrain_cost_is_validated() {
    let tech = |cost: &str| {
        format!(
            "[[tech]]\nid = \"t\"\nname = \"T\"\ndescription = \"\"\ncost = 10\n\
             [tech.unlocks]\nterrain_cost = {{ {cost} }}"
        )
    };
    for (cost, why) in [
        ("lava = 2", "unknown terrain \"lava\""),
        ("lake = 0", "must be in 1..=10"),
        ("lake = 11", "must be in 1..=10"),
    ] {
        let e = with_research(&tech(cost)).expect_err(cost).0;
        assert!(e.contains(why), "{cost}: {e}");
    }
    assert!(with_research(&tech("mountain = 4")).is_ok(), "any terrain may be opened");
}

#[test]
fn canoes_cross_a_lake_only_after_water_travel() {
    let defs = Defs::bundled();
    let (west, east) = (at(4, 2), at(9, 2));
    let mut w = world(Terrain::Lake, &[], &defs);
    assert!(!crosses(&mut w, west, east), "no way over the lake on foot");
    w.research.grant(defs.tech_id("water_travel").unwrap());
    w.refresh_modifiers(&defs);
    assert!(crosses(&mut w, west, east), "canoes cross it");
    // Paddling a lake tile is three times a step on land.
    let rules = w.rules_for(&w.units[0]).clone();
    let onto_land = path_cost(&w.map, &[at(4, 2), at(5, 2)], &rules);
    assert_eq!(path_cost(&w.map, &[at(5, 2), at(6, 2)], &rules), onto_land * 3);
    // It survives a save and load.
    let saved = w.save(&defs).unwrap();
    let mut back = World::load(&saved, &defs).unwrap();
    assert_eq!(back.rules_for(&back.units[0]), &rules);
    assert!(crosses(&mut back, west, east));
}

#[test]
fn canoes_cross_rivers_and_canals_but_not_the_sea() {
    let defs = Defs::bundled();
    let (west, east) = (at(4, 2), at(9, 2));
    for (water, open) in [(Terrain::River, true), (Terrain::Canal, true), (Terrain::Water, false)] {
        let mut w = world(water, &["water_travel"], &defs);
        assert_eq!(crosses(&mut w, west, east), open, "{water:?}");
    }
}

#[test]
fn terrain_costs_drop_back_to_walking_without_the_tech() {
    // Plain walking rules are what a world without `water_travel` has.
    let defs = Defs::bundled();
    let w = world(Terrain::Lake, &[], &defs);
    assert_eq!(
        w.rules.terrain_cost(Terrain::Lake),
        MoveRules::default().terrain_cost(Terrain::Lake)
    );
    assert_eq!(w.rules.terrain_cost(Terrain::Lake), None);
}

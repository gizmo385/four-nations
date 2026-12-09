//! #199: spring floods.

use super::*;
use crate::geom::{Footprint, Grid};
use crate::mapgen::Tile;
use crate::path;

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

/// A 16x8 field with a river down column 4 at elevation 100. Land rises one unit a column
/// away from it, east and west, so with `rise = 3` the water reaches three columns each way
/// when `spread` allows.
fn field(defs: &Defs) -> TileMap {
    let plains = defs.biome_id("plains").unwrap();
    Grid::from_fn(16, 8, |p| Tile {
        elevation: 100 + (p.x - 4).unsigned_abs().min(20) as u8,
        temperature: 128,
        moisture: 128,
        terrain: if p.x == 4 { Terrain::River } else { Terrain::Land },
        biome: plains,
        resource: None,
        building: None,
    })
}

fn world(seed: u64, defs: &Defs) -> World {
    let mut w = World::with_map(seed, field(defs), Nation::Earth, &[at(10, 4)], defs);
    w.difficulty = Some("normal".to_owned());
    w
}

fn def(defs: &Defs) -> FloodDef {
    defs.seasons.flood.clone().expect("bundled data has [flood]")
}

fn columns(tiles: &[Pos]) -> Vec<i32> {
    let mut xs: Vec<i32> = tiles.iter().map(|p| p.x).collect();
    xs.sort();
    xs.dedup();
    xs
}

/// A seed whose year 2 floods, and the tick it does.
fn flooding_seed(defs: &Defs) -> (u64, u64) {
    (1..200)
        .find_map(|seed| world(seed, defs).flood_plan(2, defs).map(|(at, _)| (seed, at)))
        .expect("some seed floods in year 2")
}

#[test]
fn the_bundled_flood_is_spring_rare_and_short() {
    let defs = Defs::bundled();
    let f = def(&defs);
    assert_eq!(defs.seasons.seasons[f.season].id, "spring");
    assert!(f.chance > 0.0 && f.chance < 0.5, "rare: {}", f.chance);
    assert_eq!(f.first_year, 2, "a new settlement gets a year");
    assert!(f.minutes <= 5.0, "a few minutes: {}", f.minutes);
    let barrier = defs.building_id("flood_barrier").unwrap();
    assert_eq!(f.barriers, [barrier], "#136's flood barrier");
}

#[test]
fn bad_flood_data_is_refused() {
    let seasons = include_str!("../../../../../data/seasons.toml");
    for (from, to, why) in [
        ("season = \"spring\"\nchance", "season = \"monsoon\"\nchance", "unknown season"),
        ("chance = 0.35", "chance = 1.5", "chance must be 0 to 1"),
        ("first_year = 2", "first_year = 0", "first_year"),
        ("minutes = 3.0\nrange", "minutes = 30.0\nrange", "flood.minutes"),
        ("barriers = [\"flood_barrier\"]", "barriers = [\"moat\"]", "unknown building"),
    ] {
        let bad = seasons.replacen(from, to, 1);
        assert_ne!(bad, seasons, "{from}");
        let e = Defs::bundled().with_seasons(&bad).expect_err(from).0;
        assert!(e.contains(why), "{from}: {e}");
    }
}

#[test]
fn the_water_spreads_over_low_land_up_to_its_reach() {
    let defs = Defs::bundled();
    let w = world(1, &defs);
    let f = FloodDef { spread: 3, rise: 3, radius: 8, ..def(&defs) };
    let tiles = w.flood_reach(at(4, 4), &f);
    // Columns 1-3 and 5-7 are 1 to 3 units above the river; column 8 is 4 up, too high.
    assert_eq!(columns(&tiles), [1, 2, 3, 5, 6, 7]);
    assert_eq!(tiles.len(), 6 * 8, "every row of those columns");
    // A shorter spread stops sooner, and a lower rise does too.
    assert_eq!(columns(&w.flood_reach(at(4, 4), &FloodDef { spread: 1, ..f.clone() })), [3, 5]);
    assert_eq!(columns(&w.flood_reach(at(4, 4), &FloodDef { rise: 2, ..f })), [2, 3, 5, 6]);
}

#[test]
fn a_solid_wall_or_a_barrier_keeps_the_land_behind_it_dry() {
    let defs = Defs::bundled();
    let mut w = world(1, &defs);
    let f = def(&defs);
    // A solid earth wall all along column 6.
    let wall = defs.building_id("earth_wall").unwrap();
    for y in 0..8 {
        w.put_building(Footprint::single(at(6, y)), wall, &defs);
    }
    assert_eq!(columns(&w.flood_reach(at(4, 4), &f)), [1, 2, 3, 5], "6 and 7 stay dry");
    // A passable building is flooded over, unless it's listed as a barrier.
    let mut w = world(1, &defs);
    let bed = defs.building_id("bed").unwrap();
    for y in 0..8 {
        w.put_building(Footprint::single(at(6, y)), bed, &defs);
    }
    assert_eq!(columns(&w.flood_reach(at(4, 4), &f)), [1, 2, 3, 5, 6, 7]);
    let barrier = FloodDef { barriers: vec![bed], ..f };
    assert_eq!(columns(&w.flood_reach(at(4, 4), &barrier)), [1, 2, 3, 5]);
}

#[test]
fn a_flood_rises_on_its_tick_blocks_the_way_and_recedes() {
    let defs = Defs::bundled();
    let (seed, tick) = flooding_seed(&defs);
    let mut w = world(seed, &defs);
    let rules = w.rules.clone();
    assert!(path::find(&w.map, at(10, 4), at(6, 4), &rules).is_some());
    w.tick = tick - 1;
    w.tick(&defs);
    let flood = w.flood().cloned().expect("it floods on its tick");
    assert!(!flood.tiles.is_empty());
    assert!(w.is_flooded(at(6, 4)) && !w.is_flooded(at(10, 4)));
    assert_eq!(flood.tiles[&at(6, 4)], Terrain::Land, "its own terrain is kept");
    assert!(path::find(&w.map, at(10, 4), at(6, 4), &rules).is_none(), "nobody walks it");
    assert_eq!(w.flooded_for(at(6, 4)), Some(flood.until - w.tick));
    let rose = w.season_events().last().unwrap().kind;
    assert!(
        matches!(rose, SeasonEventKind::FloodRose { tiles, .. } if tiles as usize == flood.tiles.len())
    );
    // It survives a save and load.
    let back = World::load(&w.save(&defs).unwrap(), &defs).unwrap();
    assert_eq!(back.flood(), Some(&flood));
    // On its last tick the water goes down and the land is back as it was.
    while w.tick < flood.until {
        w.tick(&defs);
    }
    assert!(w.flood().is_none());
    assert_eq!(w.map, world(seed, &defs).map, "nothing about the land changed");
    assert_eq!(w.season_events().last().unwrap().kind, SeasonEventKind::FloodReceded);
}

#[test]
fn the_same_seed_floods_the_same_way() {
    let defs = Defs::bundled();
    let (seed, tick) = flooding_seed(&defs);
    let run = || {
        let mut w = world(seed, &defs);
        w.tick = tick - 1;
        w.tick(&defs);
        w.flood().cloned()
    };
    assert_eq!(run(), run());
    // Over many years, some flood and some don't: it's a chance, not a schedule.
    let w = world(seed, &defs);
    let years: Vec<bool> = (2..40).map(|y| w.flood_plan(y, &defs).is_some()).collect();
    assert!(years.contains(&true) && years.contains(&false), "{years:?}");
    // Every flood falls in spring, with room to recede before summer.
    let season = defs.seasons.season_ticks();
    for y in 2..40 {
        if let Some((at, _)) = w.flood_plan(y, &defs) {
            let into = at % defs.seasons.year_ticks();
            assert!(into + defs.seasons.flood_ticks(&def(&defs)) <= season, "year {y}");
        }
    }
}

#[test]
fn no_flood_without_seasons_or_in_the_first_year() {
    let defs = Defs::bundled();
    let (seed, tick) = flooding_seed(&defs);
    let mut w = world(seed, &defs);
    w.difficulty = Some("sandbox".to_owned());
    w.tick = tick - 1;
    w.tick(&defs);
    assert!(w.flood().is_none(), "sandbox has no seasons");
    assert!(world(seed, &defs).flood_plan(1, &defs).is_none(), "never in year 1");
}

#[test]
fn crops_on_flooded_land_wait() {
    let defs = Defs::bundled();
    let mut w = world(1, &defs);
    let plot = defs.building_id("farm_plot").unwrap();
    w.put_building(Footprint::single(at(6, 4)), plot, &defs);
    assert!(w.crop_growth_rate(at(6, 4), &defs) > 0.0);
    let mut rng = rng::stream(1, "test");
    w.rise(&FloodDef { range: 10, radius: 0, ..def(&defs) }, &mut rng, &defs);
    assert!(w.is_flooded(at(6, 4)));
    assert_eq!(w.crop_growth_rate(at(6, 4), &defs), 0.0);
}

/// #136: a line of Flood Barriers, which settlers walk over, keeps the land behind it dry.
#[test]
fn a_line_of_flood_barriers_keeps_the_fields_behind_it_dry() {
    let defs = Defs::bundled();
    let id = defs.building_id("flood_barrier").unwrap();
    let b = defs.building(id);
    assert!(b.passable, "a levee, not a wall");
    assert_eq!((b.footprint, b.unlocked_by), ((1, 1), defs.tech_id("earthen_walls")));
    let mut w = world(1, &defs);
    for y in 0..8 {
        w.put_building(Footprint::single(at(6, y)), id, &defs);
    }
    assert_eq!(columns(&w.flood_reach(at(4, 4), &def(&defs))), [1, 2, 3, 5], "6 and 7 dry");
    let rules = w.rules.clone();
    assert!(path::find(&w.map, at(10, 4), at(5, 4), &rules).is_some(), "people still cross it");
}

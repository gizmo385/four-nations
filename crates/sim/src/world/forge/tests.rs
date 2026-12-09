use std::collections::HashMap;

use super::*;
use crate::building::{BuildingDef, BuildingId, PowerDef};
use crate::defs::{BiomeId, Terrain};
use crate::geom::{Footprint, Grid};
use crate::mapgen::Tile;
use crate::world::Task;

/// A map of plain, walkable land.
fn arena(rows: &[&str]) -> TileMap {
    Grid::from_fn(rows[0].len() as i32, rows.len() as i32, |_| Tile {
        elevation: 100,
        temperature: 128,
        moisture: 128,
        terrain: Terrain::Land,
        biome: BiomeId(0),
        resource: None,
        building: None,
    })
}

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

fn setup(rows: &[&str], units: &[Pos]) -> (World, Defs) {
    let defs = Defs::bundled();
    let map = arena(rows);
    (World::with_map(1, map, Nation::Fire, units, &defs), defs)
}

fn run_until(w: &mut World, defs: &Defs, limit: u64, mut done: impl FnMut(&World) -> bool) -> u64 {
    for n in 0..limit {
        if done(w) {
            return n;
        }
        w.tick(defs);
    }
    panic!("not done after {limit} ticks");
}

/// Puts a finished building of `id` at `anchor` (skipping the construction job), covering its
/// real footprint, and opens its craft jobs the way `run_build` does the moment one completes.
fn place_building(w: &mut World, defs: &Defs, id: BuildingId, anchor: Pos) {
    let def = defs.building(id);
    let (width, height) = def.footprint;
    w.put_building(Footprint::new(anchor, width, height), id, defs);
    w.open_craft_jobs(anchor, def);
}

#[test]
fn a_finished_production_building_opens_one_craft_job_per_capacity() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1)]);
    let smelter = defs.building_id("smelter").unwrap();
    let def = defs.building(smelter);
    place_building(&mut w, &defs, smelter, at(4, 4));
    assert_eq!(w.jobs().len(), def.capacity as usize);
    assert!(w.jobs().iter().all(|j| j.kind == crate::jobs::JobKind::Craft { pos: at(4, 4) }));
}

/// Places a finished `building`, stocks three batches' worth of every one of its recipe's
/// inputs right beside it, and checks the output appears and every input was spent: the shared
/// check behind the smelter (ore and wood to metal), the brick kiln (stone and wood to bricks)
/// and the forge's smith job (metal to tools).
fn runs_one_batch(building: &str) {
    let (mut w, defs) = setup(&grid(), &[at(1, 1)]);
    let id = defs.building_id(building).unwrap();
    let recipe =
        defs.building(id).recipe.clone().unwrap_or_else(|| panic!("{building} has a recipe"));
    let anchor = at(4, 4);
    place_building(&mut w, &defs, id, anchor);

    // Plenty of every input, right on the stockpile, for more than one batch.
    let before: Vec<(ItemId, u32)> = recipe
        .inputs
        .iter()
        .enumerate()
        .map(|(n, input)| {
            let zone = at(n as i32, 0);
            w.designate_stockpile(zone).unwrap();
            let count = input.count * 3;
            w.stored.insert(zone, Stack { item: input.item, count });
            (input.item, count)
        })
        .collect();

    run_until(&mut w, &defs, 6000, |w| w.ground_items().any(|(_, s)| s.item == recipe.output.item));
    let (_, out) = w.ground_items().find(|(_, s)| s.item == recipe.output.item).unwrap();
    assert_eq!(out.count, recipe.output.count, "{building}: one batch's worth");
    for (item, count) in before {
        assert!(w.stored_total(item) < count, "{building}: the input was spent");
    }
}

#[test]
fn the_smelter_turns_ore_into_metal() {
    runs_one_batch("smelter");
}

#[test]
fn the_brick_kiln_turns_stone_into_bricks() {
    runs_one_batch("brick_kiln");
}

#[test]
fn the_forges_smith_job_turns_metal_into_tools() {
    runs_one_batch("forge");
}

/// The shared Workshop (`carpentry`, issue #369): everyone's route to tools, from wood instead
/// of the forge's metal.
#[test]
fn the_workshops_job_turns_wood_into_tools() {
    runs_one_batch("workshop");
}

#[test]
fn a_craft_waits_on_missing_inputs_instead_of_failing() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1)]);
    let smelter = defs.building_id("smelter").unwrap();
    let anchor = at(4, 4);
    place_building(&mut w, &defs, smelter, anchor);
    // No ore anywhere: the job waits rather than erroring out or vanishing.
    for _ in 0..500 {
        w.tick(&defs);
    }
    assert_eq!(w.jobs().len(), 1);
    assert!(w.ground_items().next().is_none());
}

#[test]
fn a_crafter_works_inside_the_building() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1)]);
    let smelter = defs.building_id("smelter").unwrap();
    let recipe = defs.building(smelter).recipe.clone().unwrap();
    let anchor = at(4, 4);
    place_building(&mut w, &defs, smelter, anchor);
    for (n, input) in recipe.inputs.iter().enumerate() {
        let zone = at(n as i32, 0);
        w.designate_stockpile(zone).unwrap();
        w.stored.insert(zone, Stack { item: input.item, count: input.count });
    }

    run_until(&mut w, &defs, 6000, |w| {
        matches!(w.units[0].task(), Some(Task::Craft(_))) && w.units[0].inside().is_some()
    });
}

/// A crafter never finishes a batch once stone and wood are gone (issue #350: with no hauler, no
/// output ever makes it into the stockpile, so `craft_idle` would otherwise go on forever).
/// Pre-stocking every input, one unit alone (the crafter) can only ever deliver one batch's
/// worth of output to the ground, where `craft_idle`'s `stored_total` doesn't see it: this
/// checks the crafter still idles once asked to start the next batch, with its inputs untouched.
#[test]
fn a_kiln_idles_at_its_stock_limit_instead_of_starting_a_batch() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1)]);
    let kiln = defs.building_id("brick_kiln").unwrap();
    let recipe = defs.building(kiln).recipe.clone().unwrap();
    let anchor = at(4, 4);
    place_building(&mut w, &defs, kiln, anchor);

    // Plenty of stone and wood for many more batches than the stock limit allows.
    for (n, input) in recipe.inputs.iter().enumerate() {
        let zone = at(n as i32, 0);
        w.designate_stockpile(zone).unwrap();
        w.stored.insert(zone, Stack { item: input.item, count: input.count * 10 });
    }
    // The output is already at the limit, as if it had all been hauled away already.
    let brick_zone = at(5, 0);
    w.designate_stockpile(brick_zone).unwrap();
    w.stored.insert(brick_zone, Stack { item: recipe.output.item, count: recipe.stock_limit });

    assert!(w.craft_idle(anchor, &defs), "idle from the start, with no batch under way");
    let stone_before = w.stored_total(recipe.inputs[0].item);
    for _ in 0..2000 {
        w.tick(&defs);
    }
    assert_eq!(w.stored_total(recipe.output.item), recipe.stock_limit, "no new bricks");
    assert_eq!(w.stored_total(recipe.inputs[0].item), stone_before, "no stone was spent idling");
    assert!(w.ground_items().next().is_none(), "nothing fetched for a batch that never starts");

    // Taking bricks below the limit lets it resume and spend stone again.
    w.stored.remove(&brick_zone);
    assert!(!w.craft_idle(anchor, &defs), "resumed once stock dropped below the limit");
    run_until(&mut w, &defs, 6000, |w| w.stored_total(recipe.inputs[0].item) < stone_before);
}

/// A smelter with gold ore and wood stocked well past its needs never eats more than the stock
/// limit's worth, plus at most one batch already under way when the hauler's delivery first
/// brings the stockpile to the limit (issue #350, raised to 6 by #369; `craft_idle` only sees
/// what's *stockpiled*, not what's on the ground waiting for a haul, so one extra batch can
/// already be committed the instant the limit is reached): 6 metal (plus at most one more) at
/// 2 ore a batch, however long it runs with a hauler to carry the metal into the stockpile.
#[test]
fn a_smelter_never_eats_more_ore_than_its_stock_limit_allows() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1), at(2, 1)]);
    let smelter = defs.building_id("smelter").unwrap();
    let recipe = defs.building(smelter).recipe.clone().unwrap();
    let ore = defs.item_id("gold_ore").unwrap();
    let anchor = at(4, 4);
    place_building(&mut w, &defs, smelter, anchor);

    // Plenty of ore and wood, well past what the stock limit allows the smelter to use.
    for (n, input) in recipe.inputs.iter().enumerate() {
        let zone = at(n as i32, 0);
        w.designate_stockpile(zone).unwrap();
        w.stored.insert(zone, Stack { item: input.item, count: input.count * 20 });
    }
    let ore_count = recipe.inputs.iter().find(|c| c.item == ore).unwrap().count;
    let ore_before = ore_count * 20;
    // Somewhere for the second unit to haul metal to, so `stored_total` ever sees it.
    w.designate_stockpile(at(5, 0)).unwrap();

    run_until(&mut w, &defs, 40_000, |w| w.stored_total(recipe.output.item) >= recipe.stock_limit);
    // Give any batch already committed when the limit was first reached time to finish and be
    // hauled in, then settle: no more ore is spent however long we keep ticking after that.
    for _ in 0..3000 {
        w.tick(&defs);
    }
    let settled = w.stored_total(recipe.output.item);
    let ceiling = recipe.stock_limit + recipe.output.count;
    assert!(settled <= ceiling, "at most one batch past the limit, got {settled}");
    for _ in 0..3000 {
        w.tick(&defs);
    }
    assert_eq!(w.stored_total(recipe.output.item), settled, "settled, no further batches");
    let ore_spent = ore_before - w.stored_total(ore);
    let max_spend = ore_count * ceiling;
    assert!(
        ore_spent <= max_spend,
        "never eats more ore than the stock limit (plus one batch) allows"
    );
}

/// The shared Workshop (#369) makes tools from wood and stops once about 6 are stored, the same
/// way the forge and the smelter stop at their own limits (#350). As with the smelter below,
/// `craft_idle` only sees what's stockpiled, not what's on the ground waiting for a haul, so one
/// extra batch can already be committed the instant the limit is reached.
#[test]
fn a_workshop_makes_tools_from_wood_and_stops_at_its_stock_limit() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1), at(2, 1)]);
    let workshop = defs.building_id("workshop").unwrap();
    let recipe = defs.building(workshop).recipe.clone().unwrap();
    let wood = defs.item_id("wood").unwrap();
    let anchor = at(4, 4);
    place_building(&mut w, &defs, workshop, anchor);

    // Plenty of wood, well past what the stock limit allows the Workshop to use.
    for (n, input) in recipe.inputs.iter().enumerate() {
        let zone = at(n as i32, 0);
        w.designate_stockpile(zone).unwrap();
        w.stored.insert(zone, Stack { item: input.item, count: input.count * 20 });
    }
    let wood_count = recipe.inputs.iter().find(|c| c.item == wood).unwrap().count;
    let wood_before = wood_count * 20;
    // Somewhere for the second unit to haul tools to, so `stored_total` ever sees them.
    w.designate_stockpile(at(5, 0)).unwrap();

    run_until(&mut w, &defs, 30_000, |w| w.stored_total(recipe.output.item) >= recipe.stock_limit);
    // Give any batch already committed when the limit was first reached time to finish and be
    // hauled in, then settle: no more wood is spent however long we keep ticking after that.
    for _ in 0..3000 {
        w.tick(&defs);
    }
    let settled = w.stored_total(recipe.output.item);
    let ceiling = recipe.stock_limit + recipe.output.count;
    assert!(settled <= ceiling, "at most one batch past the limit, got {settled}");
    for _ in 0..3000 {
        w.tick(&defs);
    }
    assert_eq!(w.stored_total(recipe.output.item), settled, "settled, no further batches");
    let wood_spent = wood_before - w.stored_total(wood);
    assert!(wood_spent <= wood_count * ceiling, "never spends more wood than the limit allows");
}

/// The Steelworks works metal into steel (#1023, docs/design/factory-endgame.md, "Steel and other
/// goods"): with metal and wood in stores it makes steel, counts it on the `steel_made` tally,
/// and stops at its stock limit of steel however much metal is left (#968: before steel was its
/// own item, an Earth city's metal glut held it idle).
#[test]
fn a_steelworks_makes_steel_from_metal_and_stops_at_its_stock_limit() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1), at(2, 1)]);
    let works = defs.building_id("steelworks").unwrap();
    let recipe = defs.building(works).recipe.clone().unwrap();
    let steel = defs.item_id("steel").unwrap();
    let metal = defs.item_id("metal").unwrap();
    assert_eq!(recipe.output.item, steel);
    place_building(&mut w, &defs, works, at(4, 4));
    for (n, input) in recipe.inputs.iter().enumerate() {
        let zone = at(n as i32, 0);
        w.designate_stockpile(zone).unwrap();
        w.stored.insert(zone, Stack { item: input.item, count: input.count * 20 });
    }
    w.designate_stockpile(at(5, 0)).unwrap();

    run_until(&mut w, &defs, 60_000, |w| w.stored_total(steel) >= recipe.stock_limit);
    for _ in 0..4000 {
        w.tick(&defs);
    }
    let settled = w.stored_total(steel);
    assert!(settled <= recipe.stock_limit + recipe.output.count, "got {settled}");
    let metal_left = w.stored_total(metal);
    for _ in 0..4000 {
        w.tick(&defs);
    }
    assert_eq!(w.stored_total(steel), settled, "settled at the limit");
    assert_eq!(w.stored_total(metal), metal_left, "no metal spent once settled");
    assert!(metal_left > recipe.stock_limit, "idle with metal to spare: {metal_left}");
    assert_eq!(w.tallies().school("steel_made"), settled);
}

/// The Republic era's goods buildings (#1027) make their goods like any recipe building.
#[test]
fn the_smokehouse_smokes_fish_and_the_tea_works_dries_tea() {
    runs_one_batch("smokehouse");
    runs_one_batch("tea_works");
}

/// Every goods recipe (#1027) is an alt recipe its nation's goods tech unlocks, and each goods
/// tech opens only once the gate stands (`requires.united`) and can be borrowed.
#[test]
fn the_goods_recipes_are_unlocked_by_gated_teachable_techs() {
    let defs = Defs::bundled();
    for (building, recipe, tech) in [
        ("forge", "lanterns", "lanterncraft"),
        ("steelworks", "steelware", "lanterncraft"),
        ("steelworks", "fittings", "steelworks"),
        ("workshop", "furniture", "joinery"),
        ("workshop", "jewellery", "joinery"),
        ("workshop", "parkas", "smokehouses"),
        ("smokehouse", "hide", "smokehouses"),
        ("tea_works", "incense", "tea_works"),
    ] {
        let b = defs.building(defs.building_id(building).unwrap());
        let alt = b.alt_recipes.iter().find(|a| a.id == recipe).expect(recipe);
        let unlock = alt.unlocked_by.or(b.unlocked_by);
        assert_eq!(unlock, defs.tech_id(tech), "{building}/{recipe}");
    }
    for tech in ["lanterncraft", "smokehouses", "joinery", "tea_works"] {
        let t = defs.tech(defs.tech_id(tech).unwrap());
        assert!(t.requires.united && t.teachable, "{tech}");
    }
}

/// Earth's Mine Shaft (issue #373): a source recipe (`input = []`) still needs a worker inside,
/// and still takes `work` seconds -- it just has nothing to fetch first.
#[test]
fn a_mine_shaft_cuts_stone_with_no_input_to_fetch() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1)]);
    let shaft = defs.building_id("mine_shaft").unwrap();
    let recipe = defs.building(shaft).recipe.clone().unwrap();
    assert!(recipe.inputs.is_empty(), "a source recipe: nothing to fetch");
    let anchor = at(4, 4);
    place_building(&mut w, &defs, shaft, anchor);

    // The crafter heads straight inside: there's no input trip to make first.
    run_until(&mut w, &defs, 200, |w| w.units[0].inside().is_some());
    run_until(&mut w, &defs, 6000, |w| w.ground_items().any(|(_, s)| s.item == recipe.output.item));
    let (_, out) = w.ground_items().find(|(_, s)| s.item == recipe.output.item).unwrap();
    assert_eq!(out.count, recipe.output.count);
}

/// A no-input recipe idles at its `stock_limit` exactly like any other (#350): the mechanic
/// doesn't care whether there was anything to fetch, only whether a batch is already under way
/// and how much output is already stored. Earth's data leaves the Mine Shaft's limit unset (it
/// never runs out on its own), so this sets one for the test.
#[test]
fn a_mine_shafts_source_recipe_idles_at_its_stock_limit_like_any_other() {
    let (mut w, mut defs) = setup(&grid(), &[at(1, 1)]);
    let shaft = defs.building_id("mine_shaft").unwrap();
    defs.buildings[shaft.0 as usize].recipe.as_mut().unwrap().stock_limit = 3;
    let recipe = defs.building(shaft).recipe.clone().unwrap();
    let anchor = at(4, 4);
    place_building(&mut w, &defs, shaft, anchor);

    // The output is already at the limit, as if it had all been hauled away already.
    let zone = at(5, 0);
    w.designate_stockpile(zone).unwrap();
    w.stored.insert(zone, Stack { item: recipe.output.item, count: recipe.stock_limit });
    assert!(w.craft_idle(anchor, &defs), "idle from the start, with no batch under way");
    for _ in 0..2000 {
        w.tick(&defs);
    }
    assert_eq!(w.stored_total(recipe.output.item), recipe.stock_limit, "no new stone");
    assert!(w.ground_items().next().is_none(), "nothing worked for a batch that never starts");

    // Below the limit, a batch resumes: the crafter still has to walk in and spend the work.
    w.stored.remove(&zone);
    assert!(!w.craft_idle(anchor, &defs));
    run_until(&mut w, &defs, 6000, |w| w.ground_items().any(|(_, s)| s.item == recipe.output.item));
}

/// Earth's Deep Mine (issue #373): its gold ore comes from a recipe, not a harvest, so it never
/// touches the "Ore mined" tally (`data/endeavor.toml`) -- the same way Metalbend's own metal
/// doesn't (`World::tallies`, `world/work.rs`'s `count_harvest`).
#[test]
fn a_deep_mines_ore_does_not_add_to_the_ore_mined_tally() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1)]);
    let mine = defs.building_id("deep_mine").unwrap();
    let recipe = defs.building(mine).recipe.clone().unwrap();
    let ore = defs.item_id("gold_ore").unwrap();
    assert_eq!(recipe.output.item, ore);
    let anchor = at(4, 4);
    place_building(&mut w, &defs, mine, anchor);

    run_until(&mut w, &defs, 12_000, |w| w.ground_items().any(|(_, s)| s.item == ore));
    assert_eq!(w.tallies().harvested(ore), 0, "a recipe output isn't a harvest");
}

/// A 1x1, passable building whose only trait is `[building.power]` (issue #428): which real
/// buildings are sources is out of scope here (#255, #204, #200), so this is a test-only one.
fn test_source(defs: &mut Defs, radius: u32, boost: f32) -> BuildingId {
    let id = BuildingId(defs.buildings.len() as u16);
    defs.buildings.push(BuildingDef {
        id: "test_power_source".into(),
        name: "Test Power Source".into(),
        verb: "Build".into(),
        cost: Vec::new(),
        work: 1.0,
        passable: true,
        footprint: (1, 1),
        seats: 0,
        spirit_seats: 0,
        capacity: 0,
        bed: None,
        heat: None,
        track: None,
        orchard: None,
        recipe: None,
        alt_recipes: Vec::new(),
        farm: None,
        irrigation: None,
        aqueduct: None,
        airship: None,
        healing: None,
        chi_regen: None,
        bath: None,
        drink: None,
        power: Some(PowerDef { radius, boost, boost_millis: (boost * 1000.0).round() as u32 }),
        chart: None,
        archive: None,
        uses_power: false,
        draw: 1,
        council: false,
        spirit_garden: false,
        spirit_portal: false,
        names: HashMap::new(),
        fuel: None,
        outpost: None,
        houses_beast: false,
        pickers: None,
        hothouse: None,
        tea_house: None,
        pai_sho: None,
        chute: None,
        pair: None,
        glide: None,
        balloon: None,
        unlocked_by: None,
        seat_upgrades: Vec::new(),
        free_upgrade: None,
        shelter_upgrade: None,
        spirit_upgrade: None,
        vial_upgrade: None,
        endeavor: false,
        beside: None,
        on_biomes: Vec::new(),
        also_on: Vec::new(),
        boost_upgrade: None,
        heat_aura_upgrade: None,
        fuel_free_upgrade: None,
        automate_upgrade: None,
        bank_upgrade: None,
        aura: None,
        landmark: false,
    });
    id
}

/// A Workshop within a test source's reach finishes a batch in `work / boost` seconds, not
/// `work` (issue #428): the boost scales the recipe's work rate, while the haul before it
/// (fetching wood for the batch) is unaffected and identical between the two runs, so the *gap*
/// between a powered and an unpowered run isolates exactly the time the boost saved.
#[test]
fn a_powered_workshop_finishes_a_batch_faster_by_exactly_its_boost() {
    let run = |source: Option<(u32, f32)>| {
        let mut defs = Defs::bundled();
        let anchor = at(4, 4);
        let mut w = World::with_map(1, arena(&grid()), Nation::Water, &[at(1, 1)], &defs);
        let workshop = defs.building_id("workshop").unwrap();
        place_building(&mut w, &defs, workshop, anchor);
        let recipe = defs.building(workshop).recipe.clone().unwrap();
        for (n, input) in recipe.inputs.iter().enumerate() {
            let zone = at(n as i32, 0);
            w.designate_stockpile(zone).unwrap();
            w.stored.insert(zone, Stack { item: input.item, count: input.count * 3 });
        }
        if let Some((radius, boost)) = source {
            let id = test_source(&mut defs, radius, boost);
            w.put_building(Footprint::single(at(8, 8)), id, &defs);
        }
        let ticks = run_until(&mut w, &defs, 6000, |w| {
            w.ground_items().any(|(_, s)| s.item == recipe.output.item)
        });
        (ticks, recipe.work)
    };

    let (unpowered_ticks, work) = run(None);
    let boost = 2.0;
    let (powered_ticks, _) = run(Some((6, boost)));

    assert!(powered_ticks < unpowered_ticks, "the powered run finishes sooner");
    // Water's `construction` is 1.0, so the plain run's work takes exactly `work` seconds; the
    // haul beforehand is identical either way, so the gap between the two runs is exactly the
    // time the boost saved.
    let expected_gap = (work - work / boost) * TICKS_PER_SECOND as f32;
    let gap = (unpowered_ticks - powered_ticks) as f32;
    assert!((gap - expected_gap).abs() <= 2.0, "gap {gap}, expected close to {expected_gap}");
}

/// A finished Tide Mill (issue #200) in reach of a Workshop boosts its crafting by exactly the
/// mill's 1.5x `boost`, the same mechanism `a_powered_workshop_finishes_a_batch_faster_by_
/// exactly_its_boost` checks with a test-only source, now exercised through real data.
#[test]
fn a_tide_mill_speeds_up_a_workshop_in_its_reach_by_its_own_boost() {
    let run = |with_mill: bool| {
        let defs = Defs::bundled();
        let anchor = at(4, 4);
        let mut w = World::with_map(1, arena(&grid()), Nation::Water, &[at(1, 1)], &defs);
        let workshop = defs.building_id("workshop").unwrap();
        place_building(&mut w, &defs, workshop, anchor);
        let recipe = defs.building(workshop).recipe.clone().unwrap();
        for (n, input) in recipe.inputs.iter().enumerate() {
            let zone = at(n as i32, 0);
            w.designate_stockpile(zone).unwrap();
            w.stored.insert(zone, Stack { item: input.item, count: input.count * 3 });
        }
        if with_mill {
            let mill = defs.building_id("tide_mill").unwrap();
            place_building(&mut w, &defs, mill, at(8, 8));
        }
        let ticks = run_until(&mut w, &defs, 6000, |w| {
            w.ground_items().any(|(_, s)| s.item == recipe.output.item)
        });
        (ticks, recipe.work)
    };

    let (unpowered_ticks, work) = run(false);
    let (powered_ticks, _) = run(true);

    assert!(powered_ticks < unpowered_ticks, "the powered run finishes sooner");
    let boost = defs_bundled_tide_mill_boost();
    let expected_gap = (work - work / boost) * TICKS_PER_SECOND as f32;
    let gap = (unpowered_ticks - powered_ticks) as f32;
    assert!((gap - expected_gap).abs() <= 2.0, "gap {gap}, expected close to {expected_gap}");
}

/// Earth's Hot Spring Mill (issue #448): at Earth's 0.8 `power_generation` its radius of 2 still
/// reaches 2 tiles (round(1.6)), so a Mine Shaft with a footprint tile 2 tiles from the mill cuts
/// stone 1.2x as fast; one whose nearest tile is 3 away runs at its plain rate.
#[test]
fn a_hot_spring_mill_powers_a_mine_shaft_within_2_tiles_but_not_3() {
    // Ticks until the first stone, with the mill's anchor `mill_x` tiles right of the shaft's
    // (the shaft covers x 2..=3, the mill x mill_x..=mill_x+1), or no mill.
    let run = |mill_x: Option<i32>| {
        let defs = Defs::bundled();
        let mut w = World::with_map(1, arena(&grid()), Nation::Earth, &[at(1, 1)], &defs);
        assert_eq!(w.modifiers().power_generation, 0.8);
        let shaft = defs.building_id("mine_shaft").unwrap();
        place_building(&mut w, &defs, shaft, at(2, 4));
        if let Some(x) = mill_x {
            let mill = defs.building_id("hot_spring_mill").unwrap();
            place_building(&mut w, &defs, mill, at(x, 4));
        }
        let stone = defs.building(shaft).recipe.as_ref().unwrap().output.item;
        let ticks =
            run_until(&mut w, &defs, 20_000, |w| w.ground_items().any(|(_, s)| s.item == stone));
        let rate = w.modifiers().get("earthworks").unwrap_or(1.0);
        (ticks, rate)
    };

    // The shaft's nearest tile is x 3, so a mill anchored at x 5 is 2 tiles away and one at x 6
    // is 3.
    let (plain, rate) = run(None);
    let (two_away, _) = run(Some(5));
    let (three_away, _) = run(Some(6));
    assert_eq!(three_away, plain, "3 tiles away: out of reach");
    let work = defs_bundled_recipe_work("mine_shaft") / rate;
    let expected_gap = (work - work / 1.2) * TICKS_PER_SECOND as f32;
    let gap = (plain - two_away) as f32;
    assert!((gap - expected_gap).abs() <= 2.0, "gap {gap}, expected close to {expected_gap}");
}

fn defs_bundled_recipe_work(id: &str) -> f32 {
    let defs = Defs::bundled();
    defs.building(defs.building_id(id).unwrap()).recipe.as_ref().unwrap().work
}

/// The Tide Mill's `boost`, read from data instead of hard-coded, so this test keeps working if
/// #432's balance pass changes it.
fn defs_bundled_tide_mill_boost() -> f32 {
    let defs = Defs::bundled();
    let mill = defs.building_id("tide_mill").unwrap();
    defs.building(mill).power.unwrap().boost
}

/// A plain grid of land, big enough for a 2x2 building and a stockpile tile.
fn grid() -> [&'static str; 10] {
    [
        "..........",
        "..........",
        "..........",
        "..........",
        "..........",
        "..........",
        "..........",
        "..........",
        "..........",
        "..........",
    ]
}

// --- Alternate recipes: the Workshop's wares (#708, docs/design/horizons-phase-3.md) ---

/// A world with a finished Workshop at (4, 4), for the recipe tests.
fn workshop_world() -> (World, Defs, Pos) {
    let (mut w, defs) = setup(&grid(), &[at(1, 1)]);
    let workshop = defs.building_id("workshop").unwrap();
    let anchor = at(4, 4);
    place_building(&mut w, &defs, workshop, anchor);
    (w, defs, anchor)
}

fn learn_trade_wares(w: &mut World, defs: &Defs) {
    w.research.grant(defs.tech_id("trade_wares").unwrap());
}

#[test]
fn setting_a_recipe_is_refused_until_trade_wares_is_known() {
    let (mut w, defs, anchor) = workshop_world();
    let set = |w: &mut World, recipe| w.apply(Command::SetRecipe { pos: anchor, recipe }, &defs);

    let refused = set(&mut w, Some(0)).unwrap_err();
    assert_eq!(refused, CommandError::Recipe(RecipeError::Locked("Trade Wares".into())));
    assert_eq!(refused.to_string(), "needs Trade Wares");
    assert!(refused.is_routine());
    assert!(w.command_log().is_empty(), "a refusal isn't logged");

    learn_trade_wares(&mut w, &defs);
    set(&mut w, Some(0)).expect("known now");
    assert_eq!(w.command_log().len(), 1);
}

#[test]
fn setting_a_recipe_is_refused_on_a_site_off_a_building_and_for_a_missing_recipe() {
    let (mut w, defs, anchor) = workshop_world();
    learn_trade_wares(&mut w, &defs);
    let set = |w: &mut World, pos, recipe| w.apply(Command::SetRecipe { pos, recipe }, &defs);

    let past = defs.building(defs.building_id("workshop").unwrap()).alt_recipes.len() as u8;
    assert_eq!(
        set(&mut w, anchor, Some(past)),
        Err(CommandError::Recipe(RecipeError::NoSuchRecipe)),
        "one past the Workshop's last alt recipe"
    );
    assert_eq!(
        set(&mut w, at(8, 8), None),
        Err(CommandError::Recipe(RecipeError::NoBuilding)),
        "nothing there"
    );
    // A site keeps its default.
    let site = at(8, 1);
    let workshop = defs.building_id("workshop").unwrap();
    w.sites.insert(site, super::super::build::Site::gate(workshop, [2, 2]));
    assert_eq!(
        set(&mut w, site, Some(0)),
        Err(CommandError::Recipe(RecipeError::Site)),
        "a building site"
    );
    // A building with no alt recipes at all.
    let smelter = defs.building_id("smelter").unwrap();
    place_building(&mut w, &defs, smelter, at(0, 6));
    assert_eq!(
        set(&mut w, at(0, 6), Some(0)),
        Err(CommandError::Recipe(RecipeError::NoSuchRecipe)),
    );
    assert_eq!(set(&mut w, at(0, 6), None), Ok(()), "its own recipe is always there");
    assert_eq!(w.command_log().len(), 1);
}

#[test]
fn a_workshop_set_to_wares_makes_wares_and_back_to_tools() {
    let (mut w, defs, anchor) = workshop_world();
    learn_trade_wares(&mut w, &defs);
    let tool = defs.item_id("tool").unwrap();
    let wares = defs.item_id("wares").unwrap();
    let workshop = defs.building(defs.building_id("workshop").unwrap());
    assert_eq!(w.recipe_at(anchor, &defs), workshop.recipe.as_ref(), "tools to start with");
    assert_eq!(w.recipe_choice_at(anchor, &defs), None);

    w.apply(Command::SetRecipe { pos: anchor, recipe: Some(0) }, &defs).unwrap();
    let recipe = w.recipe_at(anchor, &defs).unwrap();
    assert_eq!(recipe.output.item, wares);
    assert_eq!((recipe.output.count, recipe.work, recipe.stock_limit), (2, 30.0, 30));
    assert_eq!(recipe.inputs.len(), 1);
    assert_eq!(recipe.inputs[0].count, 4);
    assert_eq!(w.recipe_choice_at(anchor, &defs), Some(0));

    let zone = at(0, 0);
    w.designate_stockpile(zone).unwrap();
    let wood = defs.item_id("wood").unwrap();
    w.stored.insert(zone, Stack { item: wood, count: 40 });
    run_until(&mut w, &defs, 6000, |w| w.ground_items().any(|(_, s)| s.item == wares));
    let made: u32 = w.ground_items().filter(|(_, s)| s.item == wares).map(|(_, s)| s.count).sum();
    assert_eq!(made, 2, "one batch: two wares");
    assert!(w.ground_items().all(|(_, s)| s.item != tool));

    // Back to tools: the first recipe again, with the same command.
    w.apply(Command::SetRecipe { pos: anchor, recipe: None }, &defs).unwrap();
    assert_eq!(w.recipe_at(anchor, &defs), workshop.recipe.as_ref());
    assert_eq!(w.recipe_choice_at(anchor, &defs), None);
}

#[test]
fn setting_the_recipe_it_already_has_changes_nothing() {
    let (mut w, defs, anchor) = workshop_world();
    learn_trade_wares(&mut w, &defs);
    let wood = defs.item_id("wood").unwrap();
    w.anchored_mut(anchor).unwrap().craft = Some(CraftState { delivered: vec![2], progress: 7.0 });
    let before = w.clone();
    w.apply(Command::SetRecipe { pos: anchor, recipe: None }, &defs).unwrap();
    assert_eq!(w.anchored(anchor), before.anchored(anchor), "the batch is untouched");
    assert!(w.ground_items().all(|(_, s)| s.item != wood));
}

#[test]
fn switching_mid_batch_drops_the_inputs_and_loses_the_work() {
    let (mut w, defs, anchor) = workshop_world();
    learn_trade_wares(&mut w, &defs);
    let wood = defs.item_id("wood").unwrap();
    w.anchored_mut(anchor).unwrap().craft = Some(CraftState { delivered: vec![3], progress: 12.0 });

    w.apply(Command::SetRecipe { pos: anchor, recipe: Some(0) }, &defs).unwrap();
    assert_eq!(w.anchored(anchor).unwrap().craft, None, "progress is gone");
    let dropped: u32 = w.ground_items().filter(|(_, s)| s.item == wood).map(|(_, s)| s.count).sum();
    assert_eq!(dropped, 3, "the delivered wood is on the ground, not lost");
    // The crafter still holds the job, and starts fetching for wares.
    let crafts =
        w.jobs().iter().filter(|j| j.kind == crate::jobs::JobKind::Craft { pos: anchor }).count();
    assert_eq!(crafts, 1);
}

#[test]
fn a_workshop_on_wares_idles_at_thirty_whatever_the_tools_count() {
    let (mut w, defs, anchor) = workshop_world();
    learn_trade_wares(&mut w, &defs);
    let tool = defs.item_id("tool").unwrap();
    let wares = defs.item_id("wares").unwrap();
    let zone = at(0, 0);
    w.designate_stockpile(zone).unwrap();

    // Six tools idle a Workshop on tools, and don't touch one on wares.
    w.stored.insert(zone, Stack { item: tool, count: 6 });
    assert!(w.craft_idle(anchor, &defs));
    w.apply(Command::SetRecipe { pos: anchor, recipe: Some(0) }, &defs).unwrap();
    assert!(!w.craft_idle(anchor, &defs), "tools don't count against wares");

    w.stored.insert(zone, Stack { item: wares, count: 29 });
    assert!(!w.craft_idle(anchor, &defs));
    w.stored.insert(zone, Stack { item: wares, count: 30 });
    assert!(w.craft_idle(anchor, &defs), "idle at 30 wares in stores");

    // And it stays idle: no wood is fetched while the stores are full.
    let wood = defs.item_id("wood").unwrap();
    w.designate_stockpile(at(1, 0)).unwrap();
    w.stored.insert(at(1, 0), Stack { item: wood, count: 20 });
    for _ in 0..600 {
        w.tick(&defs);
    }
    assert_eq!(w.stored_total(wood), 20);
    assert_eq!(w.anchored(anchor).unwrap().craft, None);
}

#[test]
fn the_chosen_recipe_survives_a_save_round_trip() {
    let (mut w, defs, anchor) = workshop_world();
    learn_trade_wares(&mut w, &defs);
    w.apply(Command::SetRecipe { pos: anchor, recipe: Some(0) }, &defs).unwrap();
    let saved = w.save(&defs).expect("saves");
    assert!(saved.contains("recipe:Some(\"wares\")"), "saved by id");
    let w2 = World::load(&saved, &defs).expect("loads");
    assert_eq!(w2.anchored(anchor).unwrap().recipe.as_deref(), Some("wares"));
    assert_eq!(w2.recipe_choice_at(anchor, &defs), Some(0));
    assert_eq!(w2.recipe_at(anchor, &defs).unwrap().output.item, defs.item_id("wares").unwrap());

    // A workshop left on tools writes nothing, so saves from before this still load the same.
    let (w, defs, anchor) = workshop_world();
    let saved = w.save(&defs).expect("saves");
    assert!(!saved.contains("recipe:"));
    assert_eq!(World::load(&saved, &defs).unwrap().anchored(anchor).unwrap().recipe, None);
}

#[test]
fn a_recipe_id_the_data_no_longer_has_falls_back_to_the_first_recipe() {
    let (mut w, defs, anchor) = workshop_world();
    w.anchored_mut(anchor).unwrap().recipe = Some("gone".into());
    let workshop = defs.building(defs.building_id("workshop").unwrap());
    assert_eq!(w.recipe_at(anchor, &defs), workshop.recipe.as_ref());
    assert_eq!(w.recipe_choice_at(anchor, &defs), None);

    let saved = w.save(&defs).expect("saves");
    let w2 = World::load(&saved, &defs).expect("loads");
    assert_eq!(w2.anchored(anchor).unwrap().recipe, None, "cleared on load");
}

/// #1094: a Smelter beside water whose nearest free tile is a pocket the water and the building
/// cut off. Its output goes to the nearest tile its door can reach, not into the pocket.
#[test]
fn output_skips_a_pocket_the_door_cannot_reach() {
    let (mut w, defs) = setup(&[".........."; 8], &[at(8, 7)]);
    // (2, 2) is land walled in by water on every side and the Smelter's top-left corner below
    // and right of it; it is the first tile `place_ground`'s ring search tries.
    for p in [at(2, 1), at(1, 2), at(3, 2), at(2, 3)] {
        w.map.get_mut(p).unwrap().terrain = Terrain::Water;
    }
    let smelter = defs.building_id("smelter").unwrap();
    place_building(&mut w, &defs, smelter, at(3, 3));
    let metal = defs.item_id("metal").unwrap();
    let reach = w.door_reach(at(3, 3));
    assert!(reach.contains(&at(3, 5)) && !reach.contains(&at(2, 2)));
    w.place_output(at(3, 3), Stack { item: metal, count: 1 });
    assert!(!w.ground.contains_key(&at(2, 2)), "not into the pocket");
    let (&dropped, _) = w.ground.iter().find(|(_, s)| s.item == metal).expect("dropped");
    assert!(reach.contains(&dropped), "{dropped:?} is reachable");
    // The plain search would have used the pocket.
    w.place_ground(at(3, 3), Stack { item: metal, count: 1 });
    assert!(w.ground.contains_key(&at(2, 2)));
}

/// A cap never sits below open demand (#1112): a Workshop idle at its 6 Tools keeps making them
/// once an unfinished build site still needs more than that.
#[test]
fn a_workshop_keeps_making_tools_past_its_limit_while_a_site_needs_more() {
    let (mut w, defs) = setup(&grid(), &[at(1, 1)]);
    let workshop = defs.building_id("workshop").unwrap();
    let recipe = defs.building(workshop).recipe.clone().unwrap();
    let tool = recipe.output.item;
    assert_eq!(tool, defs.item_id("tool").unwrap());
    place_building(&mut w, &defs, workshop, at(4, 4));
    w.designate_stockpile(at(0, 0)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: tool, count: recipe.stock_limit });
    assert!(w.craft_idle(at(4, 4), &defs), "idle at the limit with nothing needing more");
    assert_eq!(w.stock_cap(&recipe, &defs), Some(recipe.stock_limit));

    // A building whose cost asks 8 Tools, as an open site (the shipped costs top out lower; the
    // 8 come from Mechanisms and Airships bills in play).
    let need = 8;
    let big = defs
        .buildings
        .iter()
        .position(|d| d.cost.iter().any(|c| c.item == tool))
        .map(|i| BuildingId(i as u16))
        .expect("a building costs tools");
    let mut defs = defs;
    for c in defs.buildings[big.0 as usize].cost.iter_mut().filter(|c| c.item == tool) {
        c.count = need;
    }
    if let Some(tech) = defs.building(big).unlocked_by {
        w.grant_tech(tech);
    }
    w.designate_build(at(8, 8), big, &defs).unwrap();
    assert_eq!(w.site_demand(tool, &defs), need);
    assert_eq!(w.stock_cap(&recipe, &defs), Some(need));
    assert!(!w.craft_idle(at(4, 4), &defs), "the site needs more, so the Workshop goes on");
}

/// The Tool workshop never waits for a tool to make Tools (#1112): worn out at 0 Tools, it
/// would wait on itself for good.
#[test]
fn a_worn_tool_workshop_never_waits_for_a_tool() {
    let (mut w, mut defs) = setup(&grid(), &[at(1, 1)]);
    defs.jobs.tend_every = 1;
    let workshop = defs.building_id("workshop").unwrap();
    place_building(&mut w, &defs, workshop, at(4, 4));
    w.anchored_mut(at(4, 4)).unwrap().wear = 5;
    assert!(!w.needs_tending(at(4, 4), &defs));
    let smelter = defs.building_id("smelter").unwrap();
    place_building(&mut w, &defs, smelter, at(7, 7));
    w.anchored_mut(at(7, 7)).unwrap().wear = 5;
    assert!(w.needs_tending(at(7, 7), &defs), "other machines still do");
}

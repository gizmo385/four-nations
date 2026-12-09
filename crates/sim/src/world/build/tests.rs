use super::*;
use crate::defs::{BiomeId, Terrain};
use crate::geom::Grid;
use crate::mapgen::Tile;

/// A map from ASCII rows: `.` land, `~` water, `,` coast, `^` mountain, `=` ford, `t` tunnel, `T`
/// land with a clearable resource on it (ancient scroll: no tech gate, no `regrow`, so
/// `check_build` lets a footprint cover it, `docs/design/clearing.md`, issue #425); `Y` a fruit
/// tree (renewable, clearable through `[harvest.clear]`); `F` a fish spot (renewable with no
/// `[harvest.clear]`, and gated by a tech Earth hasn't researched -- can't be cleared, so it
/// still refuses a footprint); `B` a gold vein (non-renewable, but gated by `prospecting`, which
/// no nation starts with, Earth included -- same refusal, different reason).
fn arena(rows: &[&str], defs: &Defs) -> TileMap {
    let resource_of = |id: &str| defs.resource_id(id).expect("bundled");
    Grid::from_fn(rows[0].len() as i32, rows.len() as i32, |p| {
        let c = rows[p.y as usize].as_bytes()[p.x as usize];
        let terrain = match c {
            b'~' => Terrain::Water,
            b',' => Terrain::Coast,
            b'^' => Terrain::Mountain,
            b'=' => Terrain::Ford,
            b't' => Terrain::Tunnel,
            _ => Terrain::Land,
        };
        let resource = match c {
            b'T' => Some(crate::defs::ResourceId(0)),
            b'Y' => Some(resource_of("fruit_tree")),
            b'F' => Some(resource_of("fish_spot")),
            b'B' => Some(resource_of("gold_vein")),
            _ => None,
        };
        Tile {
            elevation: 100,
            temperature: 128,
            moisture: 128,
            terrain,
            biome: BiomeId(0),
            resource,
            building: None,
        }
    })
}

fn at(x: i32, y: i32) -> Pos {
    Pos::new(x, y)
}

fn setup(rows: &[&str], units: &[Pos]) -> (World, Defs) {
    setup_as(Nation::Earth, rows, units)
}

fn setup_as(nation: Nation, rows: &[&str], units: &[Pos]) -> (World, Defs) {
    let defs = Defs::bundled();
    let map = arena(rows, &defs);
    (World::with_map(1, map, nation, units, &defs), defs)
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

const GRID: [&str; 5] = [".........", ".........", ".........", ".........", "........."];

#[test]
fn designating_is_checked() {
    let (mut w, defs) = setup(&GRID, &[at(1, 1)]);
    let bed = defs.building_id("bed").unwrap();
    assert_eq!(
        w.designate_build(at(99, 0), bed, &defs),
        Err(BuildError::CannotBuild { at: at(99, 0), why: Blocker::OffMap })
    );
    assert_eq!(
        w.designate_build(at(2, 2), BuildingId(999), &defs),
        Err(BuildError::UnknownBuilding)
    );
    assert!(w.designate_build(at(2, 2), bed, &defs).is_ok());
    assert_eq!(
        w.designate_build(at(2, 2), bed, &defs),
        Err(BuildError::CannotBuild { at: at(2, 2), why: Blocker::Site })
    );
    assert_eq!(w.cancel_build(at(9, 9), &defs), Err(BuildError::NotDesignated));
}

#[test]
fn a_build_waits_until_a_unit_delivers_its_cost_then_finishes_the_work() {
    let (mut w, defs) = setup(&GRID, &[at(1, 1)]);
    let wood = defs.item_id("wood").unwrap();
    let bed = defs.building_id("bed").unwrap();
    let def = defs.building(bed).clone();
    w.designate_stockpile(at(0, 0)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: wood, count: def.cost[0].count });
    let job = w.designate_build(at(5, 2), bed, &defs).unwrap();
    assert_eq!(w.build_sites().count(), 1);

    run_until(&mut w, &defs, 4000, |w| w.job(job).is_none());
    assert_eq!(w.building_at(at(5, 2)), Some(bed));
    assert_eq!(w.build_sites().count(), 0);
    // The cost was spent, not left lying around.
    assert_eq!(w.stored_total(wood), 0);
    assert_eq!(w.ground_items().count(), 0);
    assert_eq!(w.units[0].task(), None);
}

#[test]
fn a_build_waits_on_missing_materials_instead_of_failing() {
    let (mut w, defs) = setup(&GRID, &[at(1, 1)]);
    let bed = defs.building_id("bed").unwrap();
    let job = w.designate_build(at(5, 2), bed, &defs).unwrap();
    // No materials exist anywhere: the job waits (claim/abandon/retry) rather than erroring out
    // or vanishing.
    for _ in 0..500 {
        w.tick(&defs);
    }
    assert!(w.job(job).is_some(), "the job waits rather than failing outright");
    assert!(w.building_at(at(5, 2)).is_none());
    assert_eq!(w.build_sites().count(), 1);
}

/// #322: a build job that can never be supplied (nothing in the world holds its next missing
/// item) used to pay for a whole-map flood every time `run_build` ran, which is every retry for
/// as long as it stays stuck. Calling `run_build` directly, bypassing the retry delay, makes
/// "every retry" cheap to simulate: if the fix holds, none of these calls floods at all.
#[test]
fn an_unsuppliable_build_job_is_abandoned_without_flooding_the_map() {
    let (mut w, defs) = setup(&GRID, &[at(1, 1)]);
    let bed = defs.building_id("bed").unwrap();
    let job = w.designate_build(at(5, 2), bed, &defs).unwrap();
    // No wood exists anywhere on the map: every retry hits the same shortfall.
    crate::flood::CALLS.with(|c| c.set(0));
    for _ in 0..50 {
        w.run_build(0, job, &defs);
    }
    assert_eq!(
        crate::flood::CALLS.with(|c| c.get()),
        0,
        "no source of the item exists, so the fetch branch should never flood"
    );
    // The job is left waiting, exactly as before the fix.
    assert!(w.job(job).is_some());
    assert_eq!(w.units[0].route, None);
}

#[test]
fn a_finished_building_blocks_pathing_when_its_def_says_so() {
    let (mut w, mut defs) = setup(&GRID, &[at(1, 1)]);
    let wood = defs.item_id("wood").unwrap();
    let bed = defs.building_id("bed").unwrap();
    // Beds and campfires can be walked onto, so make the bed a wall for this test.
    defs.buildings[bed.0 as usize].passable = false;
    let def = defs.building(bed).clone();
    w.designate_stockpile(at(0, 0)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: wood, count: def.cost[0].count });
    let job = w.designate_build(at(5, 2), bed, &defs).unwrap();
    run_until(&mut w, &defs, 4000, |w| w.job(job).is_none());
    assert!(w.map[at(5, 2)].building.is_some());
    assert!(!w.rules.passable(&w.map[at(5, 2)]), "a non-passable building blocks its own tile");
}

#[test]
fn cancelling_a_build_drops_delivered_materials_and_frees_the_unit() {
    let (mut w, defs) = setup(&GRID, &[at(1, 1)]);
    let bed = defs.building_id("bed").unwrap();
    let job = w.designate_build(at(5, 2), bed, &defs).unwrap();
    // Simulate a partial delivery: three of the five wood the bed costs have reached the site.
    w.sites.get_mut(&at(5, 2)).expect("just designated").delivered[0] = 3;

    w.cancel_build(at(5, 2), &defs).unwrap();
    assert!(w.job(job).is_none());
    assert!(w.building_at(at(5, 2)).is_none());
    assert!(w.build_sites().next().is_none());
    // What had been delivered is now on the ground somewhere, to be hauled again.
    assert_eq!(w.ground_items().map(|(_, s)| s.count).sum::<u32>(), 3);
}

#[test]
fn another_nation_s_building_is_refused_because_its_tech_can_never_be_known() {
    let defs = Defs::bundled();
    let mut checked = 0;
    for nation in Nation::ALL {
        let (mut w, _) = setup_as(nation, &GRID, &[at(1, 1)]);
        for (i, def) in defs.buildings.iter().enumerate() {
            let Some(tech) = def.unlocked_by else { continue };
            if defs.tech(tech).open_to(nation) {
                continue;
            }
            assert_eq!(
                w.designate_build(at(2, 2), BuildingId(i as u16), &defs),
                Err(BuildError::NotResearched(tech)),
                "{nation:?} building {}",
                def.id
            );
            // And the tech can't be researched to get round it: a teachable one only after the
            // gate and with its people here (#753), the rest never.
            let refused = if defs.tech(tech).teachable {
                ResearchError::GateFirst
            } else {
                ResearchError::WrongNation
            };
            assert_eq!(
                w.apply(Command::SetResearch { tech }, &defs),
                Err(CommandError::Research(refused))
            );
            checked += 1;
        }
    }
    assert!(checked > 0);
}

#[test]
fn a_locked_building_needs_its_tech_but_fire_starts_with_it() {
    let defs = Defs::bundled();
    let campfire = defs.building_id("campfire").expect("added by issue #22");
    let fire_making = defs.tech_id("fire_making").unwrap();

    // Water doesn't start with `fire_making`: the campfire is locked.
    let (mut w, _) = setup_as(Nation::Water, &GRID, &[at(1, 1)]);
    assert_eq!(
        w.designate_build(at(2, 2), campfire, &defs),
        Err(BuildError::NotResearched(fire_making))
    );
    assert!(!w.research().is_known(fire_making));

    // Once it finishes researching `fire_making` (25 points at 3/min, so tick 5000), it can.
    w.apply(Command::SetResearch { tech: fire_making }, &defs).unwrap();
    for _ in 0..5000 {
        w.tick(&defs);
    }
    assert!(w.research().is_known(fire_making));
    assert!(w.designate_build(at(2, 2), campfire, &defs).is_ok());

    // Fire Nation starts with `fire_making`, so it can build one from tick 0.
    let (mut fire, _) = setup_as(Nation::Fire, &GRID, &[at(1, 1)]);
    assert!(fire.research().is_known(fire_making));
    assert!(fire.designate_build(at(2, 2), campfire, &defs).is_ok());
}

#[test]
fn a_site_reports_its_building_delivery_and_progress() {
    let (mut w, defs) = setup(&GRID, &[at(1, 1)]);
    let bed = defs.building_id("bed").unwrap();
    assert_eq!(w.build_site(at(2, 2)), None);
    w.designate_build(at(2, 2), bed, &defs).unwrap();
    let (building, delivered, progress) = w.build_site(at(2, 2)).expect("designated");
    assert_eq!(building, bed);
    assert_eq!(delivered, vec![0; defs.building(bed).cost.len()]);
    assert_eq!(progress, 0.0);
    w.cancel_build(at(2, 2), &defs).unwrap();
    assert_eq!(w.build_site(at(2, 2)), None);
}

#[test]
fn rail_is_built_like_any_building_and_marks_its_tile() {
    let (mut w, defs) = setup(&GRID, &[at(1, 1)]);
    let rail = defs.building_id("rail").unwrap();
    let stone = defs.item_id("stone").unwrap();
    // Locked until Earth Rail is known.
    assert!(matches!(w.designate_build(at(5, 2), rail, &defs), Err(BuildError::NotResearched(_))));
    w.research.grant(defs.tech_id("earth_rail").unwrap());
    w.designate_stockpile(at(0, 0)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: stone, count: defs.building(rail).cost[0].count });
    let job = w.designate_build(at(5, 2), rail, &defs).unwrap();
    run_until(&mut w, &defs, 4000, |w| w.job(job).is_none());
    // A plain 1x1 passable building, with the flag baked onto its tile for pathing.
    let built = w.map[at(5, 2)].building.expect("the rail is laid");
    let index = defs.building(rail).track.expect("a track").index;
    assert!(built.track() == index && built.passable() && w.building_at(at(5, 2)) == Some(rail));
    let bed = defs.building_id("bed").unwrap();
    assert!(defs.building(bed).track.is_none());
}

/// The bundled bed turned into a solid 2x2 building with room inside (so it has a door, #226),
/// for footprint tests that shouldn't depend on the bundled study hall's data.
fn hall_2x2(defs: &mut Defs) -> BuildingId {
    let id = defs.building_id("bed").unwrap();
    let def = &mut defs.buildings[id.0 as usize];
    def.footprint = (2, 2);
    def.bed = None;
    def.passable = false;
    def.capacity = 2;
    id
}

/// Designating a 2x2 with its anchor on (2, 1) when (3, 2), the last of its four tiles, is what
/// `rows` makes blocked: refused, naming that tile, and nothing changes.
#[test]
fn one_blocked_tile_of_four_refuses_the_whole_footprint() {
    // A fifth row so the auxiliary site `blocks` designates below has somewhere on the map for
    // its own door (#226); `blocked` below only ever reads the first four.
    let free = [".........", ".........", ".........", ".........", "........."];
    let blocked = |c: &str| {
        let row = format!("...{c}.....");
        [free[0].to_owned(), free[1].to_owned(), row, free[3].to_owned()]
    };
    for (c, why) in [
        ("~", Blocker::Terrain),
        ("^", Blocker::Terrain),
        ("=", Blocker::Terrain),
        // Issue #425: neither can be cleared (a fish spot has no `[harvest.clear]`; a gold
        // vein's tech, prospecting, isn't known), so both still refuse the whole footprint,
        // unlike a resource that build-over can clear.
        ("F", Blocker::Resource),
        ("B", Blocker::Resource),
    ] {
        let rows = blocked(c);
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (mut w, mut defs) = setup(&rows, &[at(0, 0)]);
        let hall = hall_2x2(&mut defs);
        let jobs = w.jobs().len();
        let refused = w.designate_build(at(2, 1), hall, &defs);
        assert_eq!(refused, Err(BuildError::CannotBuild { at: at(3, 2), why }), "{c}");
        assert_eq!(w.build_sites().count(), 0, "{c}");
        assert_eq!(w.jobs().len(), jobs, "{c}");
        // Moved one tile up, clear of it, the same building fits.
        assert!(w.designate_build(at(2, 0), hall, &defs).is_ok(), "{c}");
    }

    let blocks = |why: Blocker, block: &dyn Fn(&mut World, &Defs)| {
        let (mut w, mut defs) = setup(&free, &[at(0, 0)]);
        let hall = hall_2x2(&mut defs);
        block(&mut w, &defs);
        let (sites, jobs) = (w.build_sites().count(), w.jobs().len());
        assert_eq!(
            w.check_build(at(2, 1), hall, &defs),
            Err(BuildError::CannotBuild { at: at(3, 2), why })
        );
        assert_eq!(
            w.designate_build(at(2, 1), hall, &defs),
            Err(BuildError::CannotBuild { at: at(3, 2), why })
        );
        assert_eq!((w.build_sites().count(), w.jobs().len()), (sites, jobs), "{why:?}");
    };
    blocks(Blocker::Building, &|w, defs| {
        let bed = defs.building_id("campfire").unwrap();
        w.put_building(Footprint::single(at(3, 2)), bed, defs);
    });
    // Another 2x2 site anchored outside the footprint, overlapping it on one tile only.
    blocks(Blocker::Site, &|w, defs| {
        let hall = defs.building_id("bed").unwrap();
        w.designate_build(at(3, 2), hall, defs).unwrap();
    });
    blocks(Blocker::Stockpile, &|w, _| w.designate_stockpile(at(3, 2)).unwrap());
    // A designated bend: a building over it would leave the bend nowhere to land (#431's
    // autoplay laid a Herb Garden over a canal it had just designated).
    blocks(Blocker::Bend, &|w, defs| {
        w.grant_tech(defs.tech_id("earth_shaping").unwrap());
        let tent = defs.ability_id("earth_tent").unwrap();
        w.apply(Command::Bend { ability: tent, pos: at(3, 2) }, defs).unwrap();
    });
}

// --- Build over clearable resources (`docs/design/clearing.md`, issue #425) ---

/// A 2x2 footprint over three trees is accepted, not refused, and queues a Clear on each; the
/// Build job isn't claimed while any one of them still stands, and the site finishes once
/// they're all gone.
#[test]
fn building_over_trees_queues_their_clear_and_waits_for_all_of_it() {
    let rows = ["..........", "..TT......", "..T.......", ".........."];
    let (mut w, mut defs) = setup(&rows, &[at(0, 0)]);
    let wood = defs.item_id("wood").unwrap();
    let hall = hall_2x2(&mut defs);
    let anchor = at(2, 1);
    let foot = Footprint::new(anchor, 2, 2);
    w.designate_stockpile(at(0, 3)).unwrap();
    w.stored.insert(at(0, 3), Stack { item: wood, count: defs.building(hall).cost[0].count });

    assert_eq!(w.to_clear(anchor, hall, &defs).len(), 3, "three of the four tiles hold a tree");
    let job = w.designate_build(anchor, hall, &defs).unwrap();
    assert_eq!(w.build_sites().count(), 1, "accepted, not refused");
    assert_eq!(w.clear_designations().count(), 3, "a Clear queued on each tree");

    // Run until at most one tree is left: the Build job must still be untouched.
    run_until(&mut w, &defs, 20_000, |w| {
        foot.tiles().filter(|&p| w.map[p].resource.is_some()).count() <= 1
    });
    assert!(
        w.job(job).is_some_and(|j| j.claimed_by.is_none() && j.progress == 0.0),
        "the build waits while a tree still stands"
    );

    // Once the last one clears, the build runs and finishes.
    run_until(&mut w, &defs, 10_000, |w| w.job(job).is_none());
    assert_eq!(w.building_at(anchor), Some(hall));
    assert!(foot.tiles().all(|p| w.map[p].resource.is_none()));
}

/// A building's door tile (outside its footprint) is cleared too, not just the footprint itself.
#[test]
fn a_door_tile_holding_a_fruit_tree_is_cleared_too() {
    let rows = ["..........", "..........", "..........", "..Y......."];
    let (mut w, mut defs) = setup(&rows, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    let anchor = at(2, 1);
    let foot = Footprint::new(anchor, 2, 2);
    let door = foot.entrance();
    assert_eq!(door, at(2, 3));
    assert_eq!(w.to_clear(anchor, hall, &defs), vec![door], "only the door needs clearing");

    w.designate_build(anchor, hall, &defs).unwrap();
    assert_eq!(w.clear_designations().collect::<Vec<_>>(), [door]);
    let clear_job = w.jobs().iter().find(|j| j.kind == JobKind::Clear { pos: door }).unwrap().id;
    run_until(&mut w, &defs, 2000, |w| w.job(clear_job).is_none());
    assert!(w.map[door].resource.is_none(), "the door is clear");
}

/// Cancelling the site withdraws the Clear jobs it queued that no unit has started, but leaves
/// one already under way alone (`docs/design/clearing.md`, issue #425).
#[test]
fn cancelling_a_site_withdraws_unstarted_clears_but_keeps_one_already_under_way() {
    let rows = ["..........", "..TT......", "..........", ".........."];
    let (mut w, mut defs) = setup(&rows, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    let anchor = at(2, 1);
    w.designate_build(anchor, hall, &defs).unwrap();
    let clears: Vec<Pos> = w.clear_designations().collect();
    assert_eq!(clears.len(), 2);
    // Simulate a unit already partway into clearing the first tile.
    let idx = w.jobs.iter().position(|j| j.kind == JobKind::Clear { pos: clears[0] }).unwrap();
    w.jobs[idx].progress = 1.0;

    w.cancel_build(anchor, &defs).unwrap();
    assert_eq!(w.build_sites().count(), 0);
    assert_eq!(
        w.clear_designations().collect::<Vec<_>>(),
        [clears[0]],
        "the started clear stays; the untouched one is withdrawn"
    );
}

/// A site waiting on a clear round-trips through save and load.
#[test]
fn a_site_waiting_on_a_clear_survives_a_save_and_load() {
    let rows = ["..........", "..TT......", "..........", ".........."];
    let (mut w, mut defs) = setup(&rows, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    let anchor = at(2, 1);
    w.designate_build(anchor, hall, &defs).unwrap();
    assert_eq!(w.clear_designations().count(), 2);

    let text = w.save(&defs).unwrap();
    let loaded = World::load(&text, &defs).unwrap();
    assert_eq!(loaded.build_sites().count(), 1);
    assert_eq!(loaded.clear_designations().count(), 2);
    assert_eq!(loaded.save(&defs).unwrap(), text, "and re-saves unchanged");
}

/// Issue #373: a building with a `beside` rule (Earth's Mine Shaft, `["mountain", "tunnel"]`)
/// needs more than free land -- its footprint's ring must touch one of those terrains, or
/// `check_build` refuses it with `Blocker::Beside`, naming what to touch ("must touch rock").
/// A shaft against a bored tunnel works the same as one against bare rock. The tech gate is
/// covered elsewhere (`a_locked_building_needs_its_tech_but_fire_starts_with_it`), so this frees
/// the shaft from it to focus on placement alone.
#[test]
fn a_mine_shaft_is_refused_on_open_land_and_accepted_beside_a_mountain_or_a_tunnel() {
    let rows = [
        "............",
        "............",
        "..^.......t.",
        "............",
        "............",
        "............",
        "............",
    ];
    let (mut w, mut defs) = setup(&rows, &[]);
    let shaft = defs.building_id("mine_shaft").unwrap();
    defs.buildings[shaft.0 as usize].unlocked_by = None;

    // Anchored at (0, 1): the footprint covers (0,1)-(1,2), and the mountain at (2, 2) touches
    // its ring (corners included).
    assert_eq!(w.check_build(at(0, 1), shaft, &defs), Ok(()));
    // Anchored at (8, 1): the footprint covers (8,1)-(9,2), and the tunnel at (10, 2) touches
    // its ring the same way a mountain would.
    assert_eq!(w.check_build(at(8, 1), shaft, &defs), Ok(()));

    // Anchored well away from either: open land, free of resources and buildings, but still
    // refused for what it doesn't touch.
    assert_eq!(
        w.check_build(at(2, 4), shaft, &defs),
        Err(BuildError::CannotBuild { at: at(2, 4), why: Blocker::Beside("rock") })
    );
    assert_eq!(
        w.designate_build(at(2, 4), shaft, &defs),
        Err(BuildError::CannotBuild { at: at(2, 4), why: Blocker::Beside("rock") })
    );
}

/// Issue #374: Water's Fishing Dock has a `beside` rule too, `["water", "river", "lake"]`, so
/// it's refused on open land exactly as the Mine Shaft is away from rock. A tile Draw Water
/// (#364) turned into a temporary `Ford` doesn't satisfy it: `beside` names the terrain a tile
/// must actually be, and a ford is its own `Terrain` variant, not `water`, `river` or `lake`, so
/// a dock built against one would be standing on nothing once the ford reverts.
#[test]
fn a_fishing_dock_is_refused_on_open_land_and_a_temporary_ford_but_accepted_beside_water() {
    let rows = [
        "............",
        "............",
        "..~.......=.",
        "............",
        "............",
        "............",
        "............",
    ];
    let (w, mut defs) = setup(&rows, &[]);
    let dock = defs.building_id("fishing_dock").unwrap();
    defs.buildings[dock.0 as usize].unlocked_by = None;

    // Anchored at (0, 1): the footprint covers (0,1)-(1,2), and the sea tile at (2, 2) touches
    // its ring (corners included).
    assert_eq!(w.check_build(at(0, 1), dock, &defs), Ok(()));

    // Anchored at (8, 1): the footprint covers (8,1)-(9,2), and the only thing touching its ring
    // is the ford at (10, 2) -- not real water, so this is refused exactly as open land is.
    assert_eq!(
        w.check_build(at(8, 1), dock, &defs),
        Err(BuildError::CannotBuild { at: at(8, 1), why: Blocker::Beside("water") })
    );
    assert_eq!(
        w.check_build(at(2, 4), dock, &defs),
        Err(BuildError::CannotBuild { at: at(2, 4), why: Blocker::Beside("water") })
    );
}

/// Issue #200: the Tide Mill has the same `beside` rule as the Fishing Dock, so it's refused
/// on open land and accepted on the bank.
#[test]
fn a_tide_mill_is_refused_on_open_land_and_accepted_beside_water() {
    let rows = [
        "............",
        "............",
        "..~.........",
        "............",
        "............",
        "............",
        "............",
    ];
    let (w, mut defs) = setup(&rows, &[]);
    let mill = defs.building_id("tide_mill").unwrap();
    defs.buildings[mill.0 as usize].unlocked_by = None;

    // Anchored at (0, 1): the footprint covers (0,1)-(1,2), and the sea tile at (2, 2) touches
    // its ring (corners included).
    assert_eq!(w.check_build(at(0, 1), mill, &defs), Ok(()));

    // Anchored well away from the water: open land, refused for what it doesn't touch.
    assert_eq!(
        w.check_build(at(5, 4), mill, &defs),
        Err(BuildError::CannotBuild { at: at(5, 4), why: Blocker::Beside("water") })
    );
}

/// Issue #448: the Hot Spring Mill has the Mine Shaft's `beside` rule, so it's refused on open
/// land ("must touch rock") and accepted against a mountain or a tunnel.
#[test]
fn a_hot_spring_mill_is_refused_on_open_land_and_accepted_beside_rock() {
    let rows = [
        "............",
        "..^.......t.",
        "............",
        "............",
        "............",
        "............",
    ];
    let (mut w, mut defs) = setup(&rows, &[]);
    let mill = defs.building_id("hot_spring_mill").unwrap();
    defs.buildings[mill.0 as usize].unlocked_by = None;

    assert_eq!(w.check_build(at(0, 1), mill, &defs), Ok(()), "against the mountain");
    assert_eq!(w.check_build(at(8, 1), mill, &defs), Ok(()), "against the tunnel");
    assert_eq!(
        w.designate_build(at(2, 4), mill, &defs),
        Err(BuildError::CannotBuild { at: at(2, 4), why: Blocker::Beside("rock") })
    );
    assert_eq!(Blocker::Beside("rock").to_string(), "must touch rock");
}

/// Issue #448: only Earth can build the Hot Spring Mill; its tech is Earth's.
#[test]
fn only_earth_can_build_the_hot_spring_mill() {
    let defs = Defs::bundled();
    let mill = defs.building_id("hot_spring_mill").unwrap();
    let tech = defs.building(mill).unlocked_by.unwrap();
    for nation in [Nation::Water, Nation::Fire, Nation::Air] {
        let (mut w, _) = setup_as(nation, &GRID, &[at(1, 1)]);
        assert_eq!(w.designate_build(at(2, 2), mill, &defs), Err(BuildError::NotResearched(tech)));
    }
    let (mut w, _) = setup_as(Nation::Earth, &GRID, &[at(1, 1)]);
    w.grant_tech(defs.tech_id("tunneling").unwrap());
    w.grant_tech(tech);
    assert_ne!(w.designate_build(at(2, 2), mill, &defs), Err(BuildError::NotResearched(tech)));
}

#[test]
fn placement_checks_report_the_first_blocked_tile_row_major() {
    let rows = ["..........", "...~F.....", "...F~.....", ".........."];
    let (w, mut defs) = setup(&rows, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    let refused = |anchor| w.check_build(anchor, hall, &defs);
    assert_eq!(
        refused(at(3, 1)),
        Err(BuildError::CannotBuild { at: at(3, 1), why: Blocker::Terrain })
    );
    assert_eq!(
        refused(at(4, 0)),
        Err(BuildError::CannotBuild { at: at(4, 1), why: Blocker::Resource })
    );
    assert_eq!(
        refused(at(9, 0)),
        Err(BuildError::CannotBuild { at: at(10, 0), why: Blocker::OffMap })
    );
    assert_eq!(
        refused(at(-1, 0)),
        Err(BuildError::CannotBuild { at: at(-1, 0), why: Blocker::OffMap })
    );
    assert_eq!(refused(at(6, 1)), Ok(()));
    // Coast is buildable; a unit standing in the footprint doesn't block it.
    let coast = ["......", ".,,...", ".,,...", "......"];
    let (mut w, mut defs) = setup(&coast, &[at(2, 2)]);
    let hall = hall_2x2(&mut defs);
    assert!(w.designate_build(at(1, 1), hall, &defs).is_ok());
    // A 1x1 building on a ford is refused too, though fords are walkable.
    let ford = ["...", ".=.", "..."];
    let (mut w, defs) = setup(&ford, &[at(0, 0)]);
    let bed = defs.building_id("bed").unwrap();
    assert_eq!(
        w.designate_build(at(1, 1), bed, &defs),
        Err(BuildError::CannotBuild { at: at(1, 1), why: Blocker::Terrain })
    );
}

/// #226: a footprint whose own tiles would cover another building's or site's door is refused,
/// and so is one whose own door would land on unwalkable ground, even though neither tile is
/// otherwise in the way.
#[test]
fn a_footprint_may_not_cover_another_doorway() {
    let (mut w, mut defs) = setup(&GRID, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    // Anchored on (2, 0): footprint (2..4, 0..2), door at (2, 2).
    w.designate_build(at(2, 0), hall, &defs).unwrap();
    assert_eq!(w.footprint_at(at(2, 0)).unwrap().entrance(), at(2, 2));
    // A second hall whose footprint would cover that door, even though every ordinary tile is
    // free, is refused.
    assert_eq!(
        w.designate_build(at(2, 2), hall, &defs),
        Err(BuildError::CannotBuild { at: at(2, 2), why: Blocker::Entrance })
    );
    assert_eq!(w.build_sites().count(), 1, "the refused one changed nothing");
    // Moved clear of the door, the same building fits.
    assert!(w.designate_build(at(3, 2), hall, &defs).is_ok());
}

/// #1092: the other order. A building whose own door would land inside a solid building's
/// *site* is refused too, though a site's tiles are still walkable: once that building stands,
/// the door is buried and no crafter can ever reach it (a Steelworks placed with its door on a
/// Smelter site never got one). A walkable building's site, like a road's, doesn't count.
#[test]
fn a_door_may_not_land_inside_a_solid_site() {
    let (mut w, mut defs) = setup(&GRID, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    // The first site: footprint (2..4, 2..4).
    w.designate_build(at(2, 2), hall, &defs).unwrap();
    // Anchored on (2, 0), the second hall's footprint (2..4, 0..2) is free and covers no door,
    // but its own door at (2, 2) is the first site's top-left tile.
    assert!(w.door_walkable(at(2, 2)), "the site's ground is still walkable");
    assert_eq!(
        w.check_build(at(2, 0), hall, &defs),
        Err(BuildError::CannotBuild { at: at(2, 2), why: Blocker::Entrance })
    );
    // Once finished, the same tile stays refused.
    w.complete_site(at(2, 2), &defs);
    assert_eq!(
        w.check_build(at(2, 0), hall, &defs),
        Err(BuildError::CannotBuild { at: at(2, 2), why: Blocker::Entrance })
    );
    // A walkable building's site leaves the door free.
    let (mut w, mut defs) = setup(&GRID, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    defs.buildings[hall.0 as usize].passable = true;
    w.designate_build(at(2, 2), hall, &defs).unwrap();
    assert!(w.check_build(at(2, 0), hall, &defs).is_ok());
}

/// Only buildings that can be entered have doors: solid 1x1 buildings with no capacity stack in a
/// column (a north-south wall) and sit with water right below them.
#[test]
fn a_building_nobody_enters_has_no_door_to_keep_clear() {
    // The ground west of the wall keeps its way out south, past the water's west end, so the
    // wall shuts nothing off (#1109).
    let rows = ["......", "......", "......", ".~....", "......"];
    let (mut w, mut defs) = setup(&rows, &[at(5, 4)]);
    let id = defs.building_id("bed").unwrap();
    let wall = &mut defs.buildings[id.0 as usize];
    wall.bed = None;
    wall.passable = false;
    wall.capacity = 0;
    for y in 0..3 {
        assert_eq!(w.designate_build(at(1, y), id, &defs).map(|_| ()), Ok(()), "wall at y={y}");
    }
}

#[test]
fn an_unwalkable_doorway_is_refused_even_though_the_footprint_itself_fits() {
    let rows = ["......", "......", "......", "~~....", "......"];
    let (w, mut defs) = setup(&rows, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    // Anchored on (0, 1): footprint (0..2, 1..3) is all land, but its door at (0, 3) is water.
    assert_eq!(
        w.check_build(at(0, 1), hall, &defs),
        Err(BuildError::CannotBuild { at: at(0, 3), why: Blocker::Entrance })
    );
    // Two tiles over, the door at (2, 3) lands on land instead.
    assert!(w.check_build(at(2, 1), hall, &defs).is_ok());
}

#[test]
fn a_site_covers_and_cancels_from_every_tile_of_its_footprint() {
    let (mut w, mut defs) = setup(&GRID, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    let job = w.designate_build(at(4, 1), hall, &defs).unwrap();
    let foot = Footprint::new(at(4, 1), 2, 2);
    let sites: Vec<_> = w.build_sites().map(|(f, id, _)| (f, id)).collect();
    assert_eq!(sites, [(foot, hall)]);
    for p in foot.tiles() {
        assert_eq!(w.footprint_at(p), Some(foot), "{p:?}");
        assert_eq!(w.build_site(p).map(|(id, ..)| id), Some(hall), "{p:?}");
        assert_eq!(w.build_blocker(p, &defs), Some(Blocker::Site), "{p:?}");
    }
    assert_eq!(w.footprint_at(at(6, 1)), None);
    assert_eq!(w.cancel_build(at(6, 2), &defs), Err(BuildError::NotDesignated));
    w.cancel_build(at(5, 2), &defs).unwrap();
    assert!(w.job(job).is_none());
    assert_eq!(w.build_sites().count(), 0);
    assert!(foot.tiles().all(|p| w.build_blocker(p, &defs).is_none()));
}

#[test]
fn finishing_a_site_bakes_the_building_onto_every_footprint_tile() {
    let (mut w, mut defs) = setup(&GRID, &[at(1, 1)]);
    let wood = defs.item_id("wood").unwrap();
    let hall = hall_2x2(&mut defs);
    w.designate_stockpile(at(0, 0)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: wood, count: defs.building(hall).cost[0].count });
    let job = w.designate_build(at(5, 2), hall, &defs).unwrap();
    run_until(&mut w, &defs, 4000, |w| w.job(job).is_none());

    let foot = Footprint::new(at(5, 2), 2, 2);
    for p in foot.tiles() {
        let b = w.map[p].building.expect("built on every tile");
        assert_eq!(
            w.building_record(p).map(|r| (r.id, r.anchor, r.size)),
            Some((hall, foot.anchor, [2, 2]))
        );
        assert!(!b.passable());
        assert_eq!(w.building_at(p), Some(hall));
        assert_eq!(w.footprint_at(p), Some(foot));
        assert_eq!(w.build_blocker(p, &defs), Some(Blocker::Building));
    }
    assert_eq!(w.building_at(at(7, 2)), None);
    let listed: Vec<_> = w.buildings().map(|b| (b.footprint(), b.id)).collect();
    assert_eq!(listed, [(foot, hall)], "listed once");
    assert_eq!(w.build_sites().count(), 0);
    // Hauling and building both work from the ring and never enter, even though this building
    // has room inside (#227).
    assert!(w.units[0].inside().is_none());
}

/// Sizes are baked onto the tiles and sites when they are placed, never re-derived from the
/// data: a 1x1 saved before the data made it 2x2 loads as the 1x1 it was built as.
#[test]
fn a_saved_building_keeps_its_size_when_the_data_grows_it() {
    let (mut w, defs) = setup(&GRID, &[at(0, 0)]);
    let bed = defs.building_id("bed").unwrap();
    let campfire = defs.building_id("campfire").unwrap();
    w.put_building(Footprint::single(at(2, 2)), campfire, &defs);
    w.designate_build(at(5, 2), bed, &defs).unwrap();
    let text = w.save(&defs).unwrap();
    assert!(!text.contains("size") && !text.contains("part"), "1x1 writes no footprint fields");

    let mut grown = defs.clone();
    for id in [bed, campfire] {
        let def = &mut grown.buildings[id.0 as usize];
        def.footprint = (2, 2);
        def.bed = None;
    }
    let loaded = World::load(&text, &grown).unwrap();
    assert_eq!(loaded.footprint_at(at(2, 2)), Some(Footprint::single(at(2, 2))));
    assert_eq!(loaded.footprint_at(at(5, 2)), Some(Footprint::single(at(5, 2))));
    assert_eq!(loaded.footprint_at(at(3, 3)), None);
    assert_eq!(loaded.footprint_at(at(6, 3)), None);
    assert_eq!(loaded.save(&grown).unwrap(), text, "and re-saves unchanged");
}

#[test]
fn a_bigger_building_saves_its_footprint_and_loads_it_back() {
    let (mut w, mut defs) = setup(&GRID, &[at(0, 0)]);
    let hall = hall_2x2(&mut defs);
    w.designate_build(at(5, 2), hall, &defs).unwrap();
    let campfire = defs.building_id("campfire").unwrap();
    w.put_building(Footprint::new(at(1, 3), 2, 1), campfire, &defs);
    let loaded = World::load(&w.save(&defs).unwrap(), &defs).unwrap();
    assert_eq!(loaded.footprint_at(at(6, 3)), Some(Footprint::new(at(5, 2), 2, 2)));
    assert_eq!(loaded.footprint_at(at(2, 3)), Some(Footprint::new(at(1, 3), 2, 1)));
    assert_eq!(
        loaded.buildings().map(|b| (b.footprint(), b.id)).collect::<Vec<_>>(),
        [(Footprint::new(at(1, 3), 2, 1), campfire)]
    );
}

#[test]
fn a_solid_site_is_built_from_beside_it_never_inside() {
    let (mut w, mut defs) = setup(&GRID, &[at(1, 1)]);
    let wood = defs.item_id("wood").unwrap();
    let hall = hall_2x2(&mut defs);
    w.designate_stockpile(at(0, 0)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: wood, count: defs.building(hall).cost[0].count });
    let job = w.designate_build(at(5, 2), hall, &defs).unwrap();
    let foot = Footprint::new(at(5, 2), 2, 2);
    let mut worked_from = None;
    run_until(&mut w, &defs, 4000, |w| {
        let u = &w.units[0];
        assert!(!foot.contains(u.pos), "the builder stood inside the site at {:?}", u.pos);
        if w.build_site(at(5, 2)).is_some_and(|(_, _, work)| work > 0.0) {
            worked_from = Some(u.pos);
        }
        w.job(job).is_none()
    });
    assert_eq!(w.building_at(at(6, 3)), Some(hall));
    let from = worked_from.expect("the site was worked");
    assert_eq!(foot.distance(from), 1, "worked from the ring, at {from:?}");
}

#[test]
fn the_earth_walls_builder_works_from_beside_it() {
    let (mut w, mut defs) = setup(&GRID, &[at(1, 1)]);
    let stone = defs.item_id("stone").unwrap();
    let wall = defs.building_id("earth_wall").unwrap();
    defs.buildings[wall.0 as usize].unlocked_by = None;
    w.designate_stockpile(at(0, 0)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: stone, count: defs.building(wall).cost[0].count });
    let job = w.designate_build(at(5, 2), wall, &defs).unwrap();
    run_until(&mut w, &defs, 4000, |w| {
        assert_ne!(w.units[0].pos, at(5, 2), "the builder stood on its own wall");
        w.job(job).is_none()
    });
    assert_eq!(w.building_at(at(5, 2)), Some(wall));
    assert_eq!(w.units[0].pos.chebyshev(at(5, 2)), 1, "finished from beside it");
}

/// Supplies the site on `anchor` and leaves it a moment's work from done, so a test sees only
/// the finish.
fn nearly_done(w: &mut World, defs: &Defs, anchor: Pos) {
    let site = w.sites.get_mut(&anchor).expect("designated");
    let def = defs.building(site.building);
    site.delivered = def.cost.iter().map(|c| c.count).collect();
    site.progress = def.work - 0.01;
}

#[test]
fn finishing_a_solid_building_moves_units_and_items_off_its_footprint() {
    let (mut w, mut defs) = setup(&GRID, &[at(1, 1), at(6, 3)]);
    let wood = defs.item_id("wood").unwrap();
    let hall = hall_2x2(&mut defs);
    w.designate_build(at(5, 2), hall, &defs).unwrap();
    nearly_done(&mut w, &defs, at(5, 2));
    // The second unit stands still on the footprint and takes no job.
    w.units[1].claim_retry_at = u64::MAX;
    w.units[1].idle_until = u64::MAX;
    w.ground.insert(at(5, 2), Stack { item: wood, count: 2 });

    run_until(&mut w, &defs, 2000, |w| w.building_at(at(5, 2)).is_some());
    // The nearest walkable tile outside, the first of the ring around it in row-major order.
    assert_eq!(w.units[1].pos, at(7, 2));
    assert_eq!(w.units[1].route, None);
    let ground: Vec<_> = w.ground_items().collect();
    assert_eq!(ground, [(at(4, 1), Stack { item: wood, count: 2 })]);
    assert!(Footprint::new(at(5, 2), 2, 2).tiles().all(|p| !w.ground.contains_key(&p)));
}

#[test]
fn finishing_a_walkable_building_leaves_units_and_items_where_they_are() {
    let (mut w, mut defs) = setup(&GRID, &[at(1, 1), at(6, 3)]);
    let wood = defs.item_id("wood").unwrap();
    let hall = hall_2x2(&mut defs);
    defs.buildings[hall.0 as usize].passable = true;
    w.designate_build(at(5, 2), hall, &defs).unwrap();
    nearly_done(&mut w, &defs, at(5, 2));
    w.units[1].claim_retry_at = u64::MAX;
    w.units[1].idle_until = u64::MAX;
    w.ground.insert(at(5, 2), Stack { item: wood, count: 2 });
    run_until(&mut w, &defs, 2000, |w| w.building_at(at(5, 2)).is_some());
    assert_eq!(w.units[1].pos, at(6, 3));
    assert!(w.ground.contains_key(&at(5, 2)));
}

// --- Brick stands in for stone (#371) ---

#[test]
fn a_site_takes_stone_or_its_stand_in_whichever_is_shorter_of_the_two() {
    use crate::building::CostItem;

    let (mut w, mut defs) = setup_as(Nation::Fire, &GRID, &[at(1, 1)]);
    let stone = defs.item_id("stone").unwrap();
    let brick = defs.item_id("brick").unwrap();
    let bed = defs.building_id("bed").unwrap();
    defs.buildings[bed.0 as usize].cost = vec![CostItem { item: stone, count: 10 }];
    w.designate_stockpile(at(0, 0)).unwrap();
    w.designate_stockpile(at(0, 1)).unwrap();
    // Only 4 stone exists; the rest has to come from brick, which stands in for it one for one
    // (issue #371).
    w.stored.insert(at(0, 0), Stack { item: stone, count: 4 });
    w.stored.insert(at(0, 1), Stack { item: brick, count: 6 });
    let job = w.designate_build(at(5, 2), bed, &defs).unwrap();

    run_until(&mut w, &defs, 8000, |w| w.job(job).is_none());
    assert_eq!(w.building_at(at(5, 2)), Some(bed));
    assert_eq!(w.stored_total(stone), 0, "all 4 stone went into the site");
    assert_eq!(w.stored_total(brick), 0, "all 6 brick went into the site too");
}

#[test]
fn cancelling_a_site_paid_partly_in_brick_refunds_brick_not_stone() {
    use crate::building::CostItem;

    let (mut w, mut defs) = setup_as(Nation::Fire, &GRID, &[at(1, 1)]);
    let stone = defs.item_id("stone").unwrap();
    let brick = defs.item_id("brick").unwrap();
    let bed = defs.building_id("bed").unwrap();
    defs.buildings[bed.0 as usize].cost = vec![CostItem { item: stone, count: 10 }];
    let job = w.designate_build(at(5, 2), bed, &defs).unwrap();
    // Simulate a partial delivery: 4 stone and 6 brick (the stand-in) have reached the site.
    {
        let site = w.sites.get_mut(&at(5, 2)).expect("just designated");
        site.delivered[0] = 10;
        site.stand_in_delivered = vec![6];
    }

    w.cancel_build(at(5, 2), &defs).unwrap();
    assert!(w.job(job).is_none());
    assert!(w.building_at(at(5, 2)).is_none());
    let ground: std::collections::HashMap<ItemId, u32> =
        w.ground_items().map(|(_, s)| (s.item, s.count)).collect();
    assert_eq!(ground.get(&stone).copied(), Some(4), "the stone delivered drops as stone");
    assert_eq!(
        ground.get(&brick).copied(),
        Some(6),
        "the brick delivered drops as brick, not stone"
    );
}

#[test]
fn a_stand_in_never_pays_a_recipe_input() {
    // The kiln's own recipe burns stone, not brick, even with nothing but brick in stores
    // (issue #371: a stand-in only ever pays a build or endeavor cost).
    let (mut w, mut defs) = setup_as(Nation::Fire, &GRID, &[at(1, 1)]);
    let stone = defs.item_id("stone").unwrap();
    let brick = defs.item_id("brick").unwrap();
    let wood = defs.item_id("wood").unwrap();
    let kiln = defs.building_id("brick_kiln").unwrap();
    defs.buildings[kiln.0 as usize].unlocked_by = None;
    w.designate_stockpile(at(0, 0)).unwrap();
    w.designate_stockpile(at(0, 1)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: stone, count: defs.building(kiln).cost[0].count });
    w.stored.insert(at(0, 1), Stack { item: wood, count: defs.building(kiln).cost[1].count });
    let job = w.designate_build(at(5, 2), kiln, &defs).unwrap();
    run_until(&mut w, &defs, 6000, |w| w.job(job).is_none());
    assert_eq!(w.building_at(at(5, 2)), Some(kiln));

    // Now give the kiln's crafter nothing but brick where its recipe wants stone: it must not
    // take it.
    w.stored.clear();
    w.designate_stockpile(at(2, 0)).unwrap();
    w.stored.insert(at(2, 0), Stack { item: brick, count: 50 });
    for _ in 0..3000 {
        w.tick(&defs);
    }
    assert_eq!(w.stored_total(brick), 50, "the crafter never touched the brick");
}

/// #384: a building spanning the only way through a narrow place walls off everything past it,
/// the same as a mountain would. `would_strand` catches that before anything is built, reading
/// `study_hall`'s real footprint (2x2) off the data rather than hardcoding one.
#[test]
fn a_building_across_the_only_corridor_strands_the_far_end() {
    let rows = ["^^^^^^^^", "^^^^^^^^", "........", "........", "^^^^^^^^", "^^^^^^^^"];
    let (w, defs) = setup(&rows, &[]);
    let study_hall = defs.building_id("study_hall").unwrap();
    let (fw, fh) = defs.building(study_hall).footprint;
    assert_eq!((fw, fh), (2, 2));
    let anchor = at(0, 2);
    assert!(
        w.would_strand(anchor, Footprint::new(at(3, 2), fw, fh), &defs),
        "walls off columns 5-7"
    );
}

/// The same building at the corridor's dead end strands nothing, since there is no ground past
/// it to begin with: `would_strand` isn't just "is this footprint solid", it's "does solid ground
/// here cut anything off".
#[test]
fn a_building_at_the_corridor_s_dead_end_strands_nothing() {
    let rows = ["^^^^^^^^", "^^^^^^^^", "........", "........", "^^^^^^^^", "^^^^^^^^"];
    let (w, defs) = setup(&rows, &[]);
    let study_hall = defs.building_id("study_hall").unwrap();
    let (fw, fh) = defs.building(study_hall).footprint;
    let anchor = at(0, 2);
    assert!(!w.would_strand(anchor, Footprint::new(at(6, 2), fw, fh), &defs));
}

/// A footprint the flood never even reaches (an island with no path from `anchor` at all)
/// strands nothing either: there was nothing there to cut off.
#[test]
fn a_footprint_already_unreachable_from_anchor_strands_nothing() {
    let rows = ["..^.....", "..^.....", "..^.....", "..^....."];
    let (w, defs) = setup(&rows, &[]);
    let study_hall = defs.building_id("study_hall").unwrap();
    let (fw, fh) = defs.building(study_hall).footprint;
    let anchor = at(0, 0);
    assert!(!w.would_strand(anchor, Footprint::new(at(4, 0), fw, fh), &defs));
}

/// #490: two solid sites that are each harmless alone can seal a corridor together. Here a
/// four-wide corridor takes a 2x2 study hall in its top half or its bottom half and still leaves
/// a two-wide way through; the second hall, with the first still a pending site, would close it.
/// `would_strand` counts pending solid sites as already standing, so it sees that.
#[test]
fn two_pending_sites_that_together_seal_a_corridor_are_caught() {
    let rows = ["^^^^^^^^", "........", "........", "........", "........", "^^^^^^^^"];
    let (mut w, defs) = setup(&rows, &[]);
    let hall = defs.building_id("study_hall").unwrap();
    let (fw, fh) = defs.building(hall).footprint;
    let (anchor, top, bottom) = (at(0, 1), at(3, 1), at(3, 3));
    assert!(!w.would_strand(anchor, Footprint::new(top, fw, fh), &defs));
    assert!(!w.would_strand(anchor, Footprint::new(bottom, fw, fh), &defs));

    w.designate_build(top, hall, &defs).unwrap();
    assert!(
        w.would_strand(anchor, Footprint::new(bottom, fw, fh), &defs),
        "the top hall is as good as built"
    );
    // Staggered, with a gap between the two halls, and the way stays open.
    assert!(!w.would_strand(anchor, Footprint::new(at(6, 3), fw, fh), &defs));
}

/// A resting renewable (a harvested cabbage patch) still stands on its tile and still blocks
/// movement, so every flood already counts it as solid. Pinned because #487 guessed the
/// opposite: nothing in the sim makes a resting plant walkable.
#[test]
fn a_resting_renewable_resource_blocks_movement_like_a_ripe_one() {
    let (mut w, defs) = setup(&["........"], &[at(0, 0)]);
    let cabbage = defs.resource_id("cabbage").unwrap();
    w.map[at(4, 0)].resource = Some(cabbage);
    w.resting.insert(at(4, 0), 100.0);
    w.map_changed();
    assert!(w.is_resting(at(4, 0)));
    let flood = w.flood_from_anchor(at(0, 0), &defs);
    assert!(flood.cost(at(3, 0)).is_some());
    assert!(flood.cost(at(7, 0)).is_none());
}

/// A two-wide corridor with the settlement's heart at its west end, a settler there (unit 0, who
/// builds) and one in the dead end at the east (unit 1, who stays put), and a 2x2 hall to go up
/// across the corridor between them. Both are free to walk until it finishes.
fn corridor_with_a_hall() -> (World, Defs, BuildingId) {
    // The hall's doorway is the tile below its anchor: a notch of floor in the south wall.
    let rows = ["^^^^^^^^^^", "^........^", "^........^", "^^^^.^^^^^"];
    let (mut w, mut defs) = setup(&rows, &[at(1, 1), at(7, 1)]);
    let hall = hall_2x2(&mut defs);
    w.start = Some(at(1, 1));
    w.units[1].claim_retry_at = u64::MAX;
    w.units[1].idle_until = u64::MAX;
    force_site(&mut w, at(4, 1), hall, &defs);
    nearly_done(&mut w, &defs, at(4, 1));
    (w, defs, hall)
}

/// A site `check_build` would refuse, for the rescue in `raise` to be tested on: since #1109 a
/// solid building that would split the ground the stores are on can't be placed, but ground
/// can still close round one after it was (a vine, a grown tree, another site's pocket).
fn force_site(w: &mut World, anchor: Pos, building: BuildingId, defs: &Defs) {
    let def = defs.building(building);
    let (fw, fh) = def.footprint;
    w.sites.insert(
        anchor,
        Site {
            building,
            delivered: vec![0; def.cost.len()],
            stand_in_delivered: vec![0; def.cost.len()],
            stand_in_items: Vec::new(),
            progress: 0.0,
            size: [fw, fh],
            link: None,
            free: false,
        },
    );
    w.add_job(JobKind::Build { pos: anchor });
}

/// #583: a settler in a pocket whose only way out is the site, when the building finishes, is
/// moved to the nearest tile that reaches the rest of the settlement, as one standing on the
/// footprint is. Without it the settler is walled in for good (seed 42, the Elders' Lodge).
#[test]
fn a_building_finishing_across_a_pocket_s_only_exit_moves_the_settler_out() {
    let (mut w, defs, hall) = corridor_with_a_hall();
    assert!(!w.walled_in(UnitId(1)), "free until the hall goes up");
    run_until(&mut w, &defs, 4000, |w| w.building_at(at(4, 1)).is_some());
    assert_eq!(w.building_at(at(4, 1)), Some(hall), "the build isn't held up for it");
    assert_eq!(w.units[1].pos, at(3, 1), "the nearest tile on the settlement's side");
    assert!(!w.walled_in(UnitId(1)));
    assert!(w.reach(UnitId(1)).unwrap().anchor);
    assert_eq!(w.units[1].route, None);
}

/// It is where a settler stands that decides, not who builds: with the heart in the east pocket,
/// the builder on the west side is the one who is cut off, and is moved.
#[test]
fn the_settler_cut_off_from_the_heart_is_the_one_moved() {
    let (mut w, defs, _) = corridor_with_a_hall();
    w.start = Some(at(7, 1));
    run_until(&mut w, &defs, 4000, |w| w.building_at(at(4, 1)).is_some());
    assert!(!w.walled_in(UnitId(0)));
    assert!(!w.walled_in(UnitId(1)));
    assert!(w.units[0].pos.x >= 6, "the builder was carried over to the heart's side");
}

/// A settler that was already sealed in before the building (a pocket closed by terrain alone)
/// isn't touched by it: it stays walled in, so `balance`'s Stranded flag still sees it.
#[test]
fn a_settler_already_sealed_in_is_left_to_the_detector() {
    let rows = ["^^^^^^^^^^", "^........^", "^........^", "^^^^.^^^^^", "^..^^^^^^^", "^^^^^^^^^^"];
    let (mut w, mut defs) = setup(&rows, &[at(1, 1), at(1, 4)]);
    let hall = hall_2x2(&mut defs);
    w.start = Some(at(1, 1));
    w.units[1].claim_retry_at = u64::MAX;
    w.units[1].idle_until = u64::MAX;
    assert!(w.walled_in(UnitId(1)), "closed in by mountain from the start");
    force_site(&mut w, at(4, 1), hall, &defs);
    nearly_done(&mut w, &defs, at(4, 1));
    run_until(&mut w, &defs, 4000, |w| w.building_at(at(4, 1)).is_some());
    assert_eq!(w.units[1].pos, at(1, 4));
    assert!(w.walled_in(UnitId(1)));
}

/// `walled_in` is "none of the three" of `Reach`: a settler with water in its pocket, or a
/// stockpile, is cut off from home but not walled in.
#[test]
fn walled_in_needs_water_stockpile_and_home_all_out_of_reach() {
    let rows = ["........", "........", "^^^^^^^^", "..,~^...", "^^^^^^^^"];
    let (mut w, _defs) = setup(&rows, &[at(0, 0), at(0, 3), at(6, 3)]);
    w.start = Some(at(0, 0));
    assert!(!w.walled_in(UnitId(0)));
    assert!(!w.walled_in(UnitId(1)), "water in reach");
    let r = w.reach(UnitId(2)).unwrap();
    assert!(r.is_walled_in() && w.walled_in(UnitId(2)), "{r:?}");
    w.designate_stockpile(at(7, 3)).unwrap();
    assert!(!w.walled_in(UnitId(2)), "a stockpile in its pocket");
}

/// #603: a build trip floods to plan a route, not on every tick of the walk (the fetch branch
/// used to re-pick its source each tick, #574). One fixed run: wood is stored at one end of a
/// long strip, the site is at the other.
#[test]
fn a_build_run_floods_per_route_not_per_step() {
    let row = ".".repeat(40);
    let rows = [row.as_str(); 3];
    let (mut w, defs) = setup(&rows, &[at(1, 1)]);
    let wood = defs.item_id("wood").unwrap();
    let bed = defs.building_id("bed").unwrap();
    let cost = defs.building(bed).cost[0].count;
    w.designate_stockpile(at(0, 0)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: wood, count: cost });
    let job = w.designate_build(at(35, 1), bed, &defs).unwrap();
    crate::flood::CALLS.with(|c| c.set(0));
    let ticks = run_until(&mut w, &defs, 6000, |w| w.job(job).is_none());
    let floods = crate::flood::CALLS.with(|c| c.get());
    assert!(w.building_at(at(35, 1)).is_some());
    assert!(floods <= FLOODS_CAP, "{floods} floods in {ticks} ticks");
}

/// 231 floods before #603 (one per walking tick), 4 after: one per planned route.
const FLOODS_CAP: u32 = 8;

/// Paving's road (docs/design/horizons-phase-1.md): laid like rail, stamped as its own track,
/// kept through a save, and taking it up gives no stone back.
#[test]
fn a_paved_road_is_its_own_track_and_refunds_nothing() {
    let (mut w, defs) = setup(&GRID, &[at(0, 4)]);
    let road = defs.building_id("paved_road").unwrap();
    let index = defs.building(road).track.unwrap().index;
    assert_ne!(index, defs.building(defs.building_id("rail").unwrap()).track.unwrap().index);
    w.raise(Footprint::single(at(5, 2)), road, &defs);
    assert_eq!(w.map[at(5, 2)].building.unwrap().track(), index);
    let saved = w.save(&defs).unwrap();
    let mut w = World::load(&saved, &defs).unwrap();
    assert_eq!(w.map[at(5, 2)].building.unwrap().track(), index, "re-stamped on load");
    assert_eq!(w.cart_rules.track_steps(), defs.track_steps());
    assert_eq!(defs.deconstruct.refund_of(1), 0);
    w.designate_deconstruct(at(5, 2), &defs).unwrap();
    run_until(&mut w, &defs, 4000, |w| w.building_at(at(5, 2)).is_none());
    let stone = defs.item_id("stone").unwrap();
    assert!(w.ground.values().all(|s| s.item != stone), "no stone comes back");
}

/// #1095: a site across water from every settler is unreachable, and a reachable site whose
/// only wood sits in a stockpile across that water names the wood as stranded. Wood on its own
/// side clears both.
#[test]
fn a_site_across_water_is_unreachable_and_its_stranded_material_named() {
    let rows = ["....~....", "....~....", "....~....", "....~....", "....~...."];
    let (mut w, defs) = setup(&rows, &[at(1, 1)]);
    let bed = defs.building_id("bed").unwrap();
    let wood = defs.item_id("wood").unwrap();
    assert!(defs.building(bed).cost.iter().any(|c| c.item == wood), "a bed takes wood");
    w.designate_build(at(6, 2), bed, &defs).unwrap();
    w.designate_build(at(2, 3), bed, &defs).unwrap();
    w.ensure_regions();
    assert_eq!(w.site_unreachable(at(6, 2), &defs), Some(true));
    assert_eq!(w.site_unreachable(at(2, 3), &defs), Some(false));
    // No wood anywhere: nothing is stranded (idle settlers already say it's missing).
    assert_eq!(w.site_stranded_item(at(2, 3), &defs), None);
    w.zones.insert(at(7, 4));
    w.stored.insert(at(7, 4), Stack { item: wood, count: 10 });
    assert_eq!(w.site_stranded_item(at(2, 3), &defs), Some(wood));
    w.zones.insert(at(0, 4));
    w.stored.insert(at(0, 4), Stack { item: wood, count: 1 });
    assert_eq!(w.site_stranded_item(at(2, 3), &defs), None);
}

/// #1093: the #583 pocket with water beside it. Being able to drink isn't enough: the settler
/// shut in east of the hall can reach no stockpile and not the heart, so it would starve with
/// food in stores (three settlers did, `sonnet-air-full`, seed 7). It is moved out like any other.
#[test]
fn a_pocket_with_water_but_no_stores_still_counts_as_shut_in() {
    let rows = ["^^^^^^^^^^", "^.......~^", "^.......~^", "^^^^.^^^^^"];
    let (mut w, mut defs) = setup(&rows, &[at(1, 1), at(7, 1)]);
    let hall = hall_2x2(&mut defs);
    w.start = Some(at(1, 1));
    w.zones.insert(at(1, 2));
    w.units[1].claim_retry_at = u64::MAX;
    w.units[1].idle_until = u64::MAX;
    force_site(&mut w, at(4, 1), hall, &defs);
    nearly_done(&mut w, &defs, at(4, 1));
    run_until(&mut w, &defs, 4000, |w| w.building_at(at(4, 1)).is_some());
    let reach = w.reach(UnitId(1)).unwrap();
    assert!(reach.anchor && reach.stockpile == Some(true), "moved to the stores' side");
    assert!(w.units[1].pos.x <= 3, "{:?}", w.units[1].pos);
}

/// #1110: a brick fetched for the stone entry used to land on the full brick entry, so sites
/// swallowed far more brick than they cost and never asked for the rest (Steel).
#[test]
fn delivery_never_exceeds_cost_and_a_later_entry_still_gets_its_material() {
    let units: Vec<Pos> = (0..6).map(|i| at(1 + i % 3, 1 + i / 3)).collect();
    let (mut w, defs) = setup_as(Nation::Fire, &GRID, &units);
    let brick = defs.item_id("brick").unwrap();
    let stone = defs.item_id("stone").unwrap();
    let steel = defs.item_id("steel").unwrap();
    let joinery = defs.building_id("ember_joinery").unwrap();
    let cost = defs.building(joinery).cost.clone();
    if let Some(tech) = defs.building(joinery).unlocked_by {
        w.grant_tech(tech);
    }
    w.designate_stockpile(at(0, 0)).unwrap();
    w.designate_stockpile(at(0, 1)).unwrap();
    w.designate_stockpile(at(0, 2)).unwrap();
    w.stored.insert(at(0, 0), Stack { item: brick, count: 200 });
    w.stored.insert(at(0, 1), Stack { item: stone, count: 2 });
    w.stored.insert(at(0, 2), Stack { item: steel, count: 11 });
    let job = w.designate_build(at(5, 1), joinery, &defs).unwrap();
    for _ in 0..12000 {
        if w.job(job).is_none() {
            break;
        }
        w.tick(&defs);
        if let Some((_, delivered, _)) = w.build_site(at(5, 1)) {
            for (c, &d) in cost.iter().zip(delivered) {
                assert!(d <= c.count, "{:?} delivered {d} of {}", c.item, c.count);
            }
        }
    }
    assert_eq!(w.building_at(at(5, 1)), Some(joinery));
    assert_eq!(w.stored_total(steel), 9, "exactly its 2 steel was taken");
    let used = (200 - w.stored_total(brick)) + (2 - w.stored_total(stone));
    assert_eq!(used, 10 + 8, "10 brick, and 8 brick or stone for the stone");
}

/// A solid 1x1 nobody enters (so it has no door to keep clear), like a wall segment.
fn solid_1x1(defs: &mut Defs) -> BuildingId {
    let id = defs.building_id("bed").unwrap();
    let def = &mut defs.buildings[id.0 as usize];
    def.bed = None;
    def.passable = false;
    def.capacity = 0;
    id
}

/// #1109 (`fable-earth-full`: a Tea Works and a Steelworks closed a neck and a river crossing,
/// and Bai starved with 660 food stored): a solid building across a one-tile neck would cut the
/// ground past it off from the stockpile, so `check_build` refuses it, naming the nearest tile
/// it would shut off. The same building on open ground, or on the neck with stores on both
/// sides, is fine; a walkable one never splits anything.
#[test]
fn a_building_across_a_one_tile_neck_is_refused() {
    let rows = ["....^....", "....^....", ".........", "....^....", "....^...."];
    let (mut w, mut defs) = setup(&rows, &[at(0, 2)]);
    let wall = solid_1x1(&mut defs);
    w.start = Some(at(1, 2));
    w.designate_stockpile(at(0, 0)).unwrap();
    let refused = w.check_build(at(4, 2), wall, &defs);
    assert_eq!(refused, Err(BuildError::CannotBuild { at: at(5, 1), why: Blocker::CutsOff }));
    let Err(BuildError::CannotBuild { why, .. }) = refused else { unreachable!() };
    assert_eq!(why.to_string(), "would cut ground off from the stores");
    assert!(w.designate_build(at(4, 2), wall, &defs).is_err(), "designating is refused too");
    assert_eq!(w.check_build(at(2, 2), wall, &defs), Ok(()), "open ground splits nothing");

    let mut walkable = defs.clone();
    walkable.buildings[wall.0 as usize].passable = true;
    assert_eq!(w.check_build(at(4, 2), wall, &walkable), Ok(()), "a walkable one cuts nothing");
}

/// #1109 (`fable-air-republic`: Tsomo starved in two tiles a Tea Works closed behind a fruit
/// tree, the door of the Steelworks she crafted at among them): a building that would leave a
/// pocket beside it, however small, is refused too, even with nobody in it today.
#[test]
fn a_building_that_would_leave_a_pocket_behind_a_tree_is_refused() {
    // A notch two tiles deep in the mountain, its mouth at (3, 2), a fruit tree beside it.
    let rows = ["^^^^^^^", "^^^.^^^", "^^Y.^^^", ".......", "......."];
    let (mut w, mut defs) = setup(&rows, &[at(0, 4)]);
    let wall = solid_1x1(&mut defs);
    w.start = Some(at(1, 4));
    w.designate_stockpile(at(0, 3)).unwrap();
    // On (3, 3) it closes the notch's mouth, and the tree its only other way out.
    assert_eq!(
        w.check_build(at(3, 3), wall, &defs),
        Err(BuildError::CannotBuild { at: at(3, 2), why: Blocker::CutsOff })
    );
    // With the tree gone, the notch still has a way out round the west of the wall.
    w.map[at(2, 2)].resource = None;
    w.map_changed();
    assert_eq!(w.check_build(at(3, 3), wall, &defs), Ok(()));
}

/// #1109: a route planned across a solid site is never walked once the building stands on it
/// (`fable-air-republic`, `opus-fire-full`: two settlers walked on over a just-finished Tea Works
/// and Workshop, into the pocket beyond it that `raise`'s rescue had already looked at, and
/// starved there). The walker stops at the wall and plans again.
#[test]
fn a_route_across_a_site_that_finishes_is_never_walked_into_the_wall() {
    let (mut w, mut defs) = setup(&GRID, &[at(1, 2)]);
    let hall = hall_2x2(&mut defs);
    w.designate_build(at(4, 1), hall, &defs).unwrap();
    let path = crate::path::find(&w.map, at(1, 2), at(7, 2), &w.rules).expect("open ground");
    assert!(path.contains(&at(4, 2)), "straight across the site: {path:?}");
    w.units[0].route = Some(route_from(path));
    w.complete_site(at(4, 1), &defs);
    let foot = Footprint::new(at(4, 1), 2, 2);
    for _ in 0..200 {
        w.walk(0, &defs);
        assert!(!foot.contains(w.units[0].pos), "walked onto the hall at {:?}", w.units[0].pos);
    }
    assert_eq!(w.units[0].pos, at(3, 2), "stopped at the wall");
    assert_eq!(w.units[0].route, None, "the route was dropped, to be planned again");
}

/// #1109: a settler standing on a solid site when it finishes steps off it; when the nearest
/// tile off it is in the pocket the building closes, the rescue carries them on to the stores'
/// side.
#[test]
fn a_settler_on_the_footprint_stepped_into_a_new_pocket_is_moved_out() {
    let (mut w, defs, hall) = corridor_with_a_hall();
    w.zones.insert(at(1, 2));
    // Unit 1 stands on the hall's east column, beside the dead end.
    w.units[1].pos = at(5, 1);
    w.units[1].route = None;
    run_until(&mut w, &defs, 4000, |w| w.building_at(at(4, 1)).is_some());
    assert_eq!(w.building_at(at(4, 1)), Some(hall));
    assert!(w.units[1].pos.x <= 3, "on the stores' side: {:?}", w.units[1].pos);
    assert!(w.reach(UnitId(1)).unwrap().stockpile == Some(true));
}

use super::testing::{BENDING, PROBE_TECH, load, load_only, probe_defs};
use super::{BendingFile, Effect};
use crate::defs::{Defs, DefsError};
use crate::nation::Nation;
use crate::world::TICKS_PER_SECOND;

fn err_of(r: Result<Defs, DefsError>) -> String {
    r.expect_err("should be rejected").0
}

/// The bundled bending with its first occurrence of `from` replaced by `to`.
fn tweaked(from: &str, to: &str) -> Result<Defs, DefsError> {
    assert!(BENDING.contains(from), "{from}");
    load_only(&BENDING.replacen(from, to, 1))
}

const WIND: &str = "[ability.effect]\nkind='wind_carry'\nrange=3";

/// A fire ability called `x`, with `rest` as the remaining fields and tables.
fn ability(rest: &str) -> String {
    format!("[[ability]]\nid='x'\nnation='fire'\nname='X'\nverb='X'\nchi=10.0\nwork=1.0\n{rest}")
}

/// An earth ability called `probe` that needs no tech.
const PROBE: &str = "[[ability]]\nid='probe'\nnation='earth'\nname='P'\nverb='P'\nchi=10.0\n\
                     work=1.0\n[ability.effect]\nkind='probe'";

#[test]
fn bundled_abilities_load_one_signature_per_nation() {
    let defs = Defs::bundled();
    assert_eq!(defs.chi.max, 100.0);
    assert_eq!(defs.chi.regen_per_minute, 2.0);
    assert_eq!(defs.chi.sleep_regen_per_minute, 8.0);
    for n in Nation::ALL {
        // A signature ability needs no research and no rank, and each nation has exactly one.
        // Others come from the branch techs (Fire's Inner Fire, from Dancing Dragon) or a rank
        // (the festivals, #365).
        let signature: Vec<_> = defs
            .abilities
            .iter()
            .filter(|a| a.nation == n && a.unlocked_by.is_none() && a.rank.is_none())
            .collect();
        assert_eq!(signature.len(), 1, "{n:?}");
    }
    let inner = defs.ability(defs.ability_id("inner_fire").unwrap());
    assert_eq!(inner.nation, Nation::Fire);
    assert_eq!(inner.unlocked_by, defs.tech_id("dancing_dragon"));
    assert_eq!(inner.magnitude_modifier.as_deref(), Some("heating"));
    let scooter = defs.ability(defs.ability_id("air_scooter").unwrap());
    assert_eq!(scooter.nation, Nation::Air);
    assert_eq!(scooter.unlocked_by, defs.tech_id("air_scooter"));
    assert_eq!(scooter.magnitude_modifier.as_deref(), Some("move_speed"));
    let earth = defs.ability(defs.ability_id("raise_earth").unwrap());
    assert_eq!(earth.nation, Nation::Earth);
    assert_eq!((earth.chi, earth.work), (50.0, 15.0));
    assert_eq!(earth.speed_modifier.as_deref(), Some("earthworks"));
    assert!(defs.ability_id("nonsense").is_none());
}

#[test]
fn chi_regenerates_per_minute_and_is_clamped() {
    let defs = Defs::bundled();
    let ticks = 60 * TICKS_PER_SECOND;
    let minute = |sleeping, mult| {
        (0..ticks).fold(0.0, |chi, _| defs.chi.regen(chi, sleeping, mult, 1.0, defs.chi.max))
    };
    assert!((minute(false, 1.0) - 2.0).abs() < 0.01);
    assert!((minute(true, 1.0) - 8.0).abs() < 0.01);
    assert!((minute(false, 1.25) - 2.5).abs() < 0.01);
    assert_eq!(defs.chi.regen(99.999, true, 1.0, 1.0, defs.chi.max), 100.0);
    // A bigger cap (the Avatar's own meter, #237) is respected: it isn't clamped at the usual
    // `chi.max`, but is still clamped at its own, higher one.
    assert!(defs.chi.regen(199.0, true, 1.0, 1.0, 200.0) > defs.chi.max);
    assert_eq!(defs.chi.regen(199.999, true, 1.0, 1.0, 200.0), 200.0);
}

/// A comfier sleep (a higher `sleep_scale`, from a bed's `sleep_bonus` or a heat source) earns
/// chi faster asleep by the same factor, awake is unaffected (#345).
#[test]
fn sleep_scale_speeds_up_chi_regen_while_asleep_only() {
    let defs = Defs::bundled();
    let ticks = 60 * TICKS_PER_SECOND;
    let minute = |sleeping, scale| {
        (0..ticks).fold(0.0, |chi, _| defs.chi.regen(chi, sleeping, 1.0, scale, defs.chi.max))
    };
    assert!((minute(true, 1.4) - 8.0 * 1.4).abs() < 0.01);
    assert!((minute(false, 1.4) - 2.0).abs() < 0.01, "sleep_scale is ignored while awake");
}

#[test]
fn every_nation_starts_with_unit_chi_regen_and_meditation_speeds_it_up() {
    let defs = Defs::bundled();
    for n in Nation::ALL {
        assert_eq!(defs.nation(n).modifiers.chi_regen, 1.0, "{n:?}");
    }
    let meditation = defs.tech(defs.tech_id("meditation").unwrap());
    assert_eq!(meditation.unlocks.modifiers.chi_regen, Some(1.25));
}

#[test]
fn duplicate_ability_ids_are_rejected() {
    let dup = ability(WIND).replace("id='x'", "id='raise_earth'");
    assert!(err_of(load(&dup, "")).contains("duplicate ability raise_earth"));
}

#[test]
fn the_nation_must_exist() {
    let bad = ability(WIND).replace("fire", "mud");
    assert!(err_of(load(&bad, "")).contains("mud"));
}

#[test]
fn chi_costs_must_be_in_range() {
    let with_chi = |c: &str| load(&ability(WIND).replace("chi=10.0", &format!("chi={c}")), "");
    assert!(with_chi("100.0").is_ok());
    for bad in ["0.0", "-5.0", "100.5", "inf"] {
        assert!(err_of(with_chi(bad)).contains("chi must be in (0, chi.max]"), "{bad}");
    }
    assert!(err_of(tweaked("max = 100.0", "max = 0.0")).contains("chi.max"));
    let rate = tweaked("regen_per_minute = 2.0", "regen_per_minute = -1.0");
    assert!(err_of(rate).contains("regen_per_minute"));
}

#[test]
fn work_must_not_be_negative() {
    assert!(load(&ability(WIND).replace("work=1.0", "work=0.0"), "").is_ok());
    let bad = load(&ability(WIND).replace("work=1.0", "work=-1.0"), "");
    assert!(err_of(bad).contains("work must be"));
}

#[test]
fn modifier_names_must_resolve() {
    let ok = ability(&format!("speed_modifier='earthworks'\nmagnitude_modifier='heating'\n{WIND}"));
    assert!(load(&ok, "").is_ok());
    let bad = ability(&format!("speed_modifier='earthwork'\n{WIND}"));
    assert!(err_of(load(&bad, "")).contains("earthwork"));
    let bad = ability(&format!("magnitude_modifier='heatin'\n{WIND}"));
    assert!(err_of(load(&bad, "")).contains("heatin"));
}

#[test]
fn unknown_keys_and_kinds_are_rejected() {
    assert!(err_of(load(&ability(&format!("chii=1.0\n{WIND}")), "")).contains("chii"));
    assert!(err_of(load(&ability(&format!("{WIND}\nrang=1")), "")).contains("rang"));
    assert!(err_of(load(&ability("[ability.effect]\nkind='teleport'"), "")).contains("teleport"));
    assert!(err_of(tweaked("max = 100.0", "max = 100.0\nmaxx = 1.0")).contains("maxx"));
}

#[test]
fn effect_ids_and_numbers_are_validated() {
    let bad = |from: &str, to: &str| err_of(tweaked(from, to));
    assert!(bad("sprout_resource = \"cabbage\"", "sprout_resource = \"kale\"").contains("kale"));
    // A sprout resource needs a harvest entry (no resource lacks one in the bundled data, so
    // resolve against an empty list).
    let defs = Defs::bundled();
    let file: BendingFile = toml::from_str(BENDING).unwrap();
    let no_harvests = file.resolve(&defs.biomes, &defs.resources, &[], &defs.items, &defs.techs);
    assert!(no_harvests.unwrap_err().0.contains("no harvest entry"));
    assert!(bad("\"swamp\"]", "\"mangrove\"]").contains("mangrove"));
    assert!(bad("to = \"ford\"", "to = \"bridge\"").contains("bridge"));
    assert!(bad("from = [\"river\", \"lake\"]", "from = []").contains("at least one"));
    assert!(bad("radius = 3", "radius = 0").contains("radius"));
    assert!(bad("range = 8 ", "range = 0 ").contains("range"));
    assert!(bad("sleep_bonus = 1.5", "sleep_bonus = 0.5").contains("sleep_bonus"));
    assert!(bad("sprouts = 2", "sprouts = 0").contains("sprouts"));
    // Hearthflame's restoke rule (#359): `restoke_below` must be a share in (0, 1]. The full
    // line (comment included) keeps this one line unique against Inner Fire's identical value.
    const HEARTH_RESTOKE: &str = "restoke_below = 0.5       # #359: a restoke is refused while more than half the burn is left";
    for bad_share in ["restoke_below = 0.0", "restoke_below = -0.5", "restoke_below = 1.5"] {
        assert!(bad(HEARTH_RESTOKE, bad_share).contains("heat_source"), "{bad_share}");
    }
    // Inner Fire's aura.
    assert!(bad("radius = 2 ", "radius = 0 ").contains("heat_aura"));
    assert!(bad("sleep_bonus = 1.25", "sleep_bonus = 0.5").contains("heat_aura"));
    assert!(bad("duration_minutes = 4.0", "duration_minutes = 0.0").contains("heat_aura"));
    // Inner Fire's restoke rule (#359) applies the same share check to its own aura.
    const INNER_RESTOKE: &str = "restoke_below = 0.5       # #359: a recast is refused while more than half the aura is left";
    assert!(bad(INNER_RESTOKE, "restoke_below = 0.0").contains("heat_aura"));
    // Air Scooter.
    assert!(bad("duration_minutes = 2.0", "duration_minutes = 0.0").contains("scooter"));
    assert!(bad("multiplier = 2.5", "multiplier = 1.0").contains("scooter"));
    // Metalbend.
    assert!(bad("ore = \"gold_ore\"", "ore = \"coal\"").contains("coal"));
    assert!(bad("metal = \"metal\"", "metal = \"bronze\"").contains("bronze"));
    assert!(bad("ratio = 2", "ratio = 0").contains("ratio"));
    assert!(bad("metal = \"metal\"", "metal = \"gold_ore\"").contains("must be different"));
}

/// `restoke_below` is optional (#359): omitted, a `heat_source` or `heat_aura` keeps today's
/// "always restoke" behaviour (a share of 1.0, which `too_fresh_to_restoke` can never exceed).
#[test]
fn restoke_below_defaults_to_always_restoke() {
    let heat_source = ability(
        "[ability.effect]\nkind='heat_source'\nduration_minutes=1.0\nradius=1\n\
         sleep_bonus=1.0\nseek_tiles=1",
    );
    let defs = load(&heat_source, "").unwrap();
    assert_eq!(
        defs.ability(defs.ability_id("x").unwrap()).effect,
        Effect::HeatSource {
            duration_minutes: 1.0,
            radius: 1,
            sleep_bonus: 1.0,
            seek_tiles: 1,
            restoke_below: 1.0,
            cooks: true,
            eternal: false,
        }
    );
    let heat_aura = ability(
        "[ability.effect]\nkind='heat_aura'\nduration_minutes=1.0\nradius=1\nsleep_bonus=1.0",
    );
    let defs = load(&heat_aura, "").unwrap();
    assert_eq!(
        defs.ability(defs.ability_id("x").unwrap()).effect,
        Effect::HeatAura { duration_minutes: 1.0, radius: 1, sleep_bonus: 1.0, restoke_below: 1.0 }
    );
}

/// `cooks` is optional (#362): omitted, a `heat_source` keeps today's "always cooks" behaviour.
/// A shelter (Earth Tent, Air Shield) turns it off explicitly.
#[test]
fn cooks_defaults_to_true_and_can_be_turned_off() {
    let heat_source = |rest: &str| {
        ability(&format!(
            "[ability.effect]\nkind='heat_source'\nduration_minutes=1.0\nradius=1\n\
             sleep_bonus=1.0\nseek_tiles=1\n{rest}"
        ))
    };
    let defs = load(&heat_source(""), "").unwrap();
    assert_eq!(
        defs.ability(defs.ability_id("x").unwrap()).effect,
        Effect::HeatSource {
            duration_minutes: 1.0,
            radius: 1,
            sleep_bonus: 1.0,
            seek_tiles: 1,
            restoke_below: 1.0,
            cooks: true,
            eternal: false,
        }
    );
    let defs = load(&heat_source("cooks=false"), "").unwrap();
    let Effect::HeatSource { cooks, .. } = defs.ability(defs.ability_id("x").unwrap()).effect
    else {
        panic!("expected a heat_source effect");
    };
    assert!(!cooks);
}

#[test]
fn a_tech_records_the_ability_it_unlocks() {
    let defs = probe_defs(1.0, "");
    let locked = defs.ability(defs.ability_id("probe_locked").unwrap());
    assert_eq!(locked.unlocked_by, defs.tech_id("probe_lore"));
    assert_eq!(defs.ability(defs.ability_id("probe").unwrap()).unlocked_by, None);
}

#[test]
fn a_tech_may_only_unlock_abilities_that_exist() {
    // `probe_locked` isn't defined in this tree, so the tech's reference dangles.
    assert!(err_of(load("", PROBE_TECH)).contains("probe_locked"));
}

#[test]
fn only_a_tech_of_the_abilitys_nation_may_unlock_it() {
    let tech = |extra: &str| {
        format!(
            "[[tech]]\nid='t'\nname='T'\ndescription=''\ncost=60\n{extra}\n\
             [tech.unlocks]\nabilities=['probe']"
        )
    };
    assert!(load(PROBE, &tech("nation='earth'")).is_ok());
    // A fire tech, and a shared tech (every nation could research it), are both refused.
    let wrong = err_of(load(PROBE, &tech("nation='fire'")));
    assert!(wrong.contains("only a earth tech"), "{wrong}");
    let shared = err_of(load(PROBE, &tech("")));
    assert!(shared.contains("only a earth tech"), "{shared}");
}

#[test]
fn an_ability_has_at_most_one_tech() {
    let tech = |id: &str| {
        format!(
            "[[tech]]\nid='{id}'\nname='T'\ndescription=''\ncost=60\nnation='earth'\n\
             [tech.unlocks]\nabilities=['probe']\n"
        )
    };
    let two = err_of(load(PROBE, &format!("{}{}", tech("a"), tech("b"))));
    assert!(two.contains("one tech"), "{two}");
    let twice = tech("a").replace("['probe']", "['probe','probe']");
    assert!(err_of(load(PROBE, &twice)).contains("listed twice"));
}

/// `[mastery]`'s own numbers are validated (#360): zero or out-of-range fields are rejected, and
/// `adept_forms` can't ask for more forms than `master_forms` does.
#[test]
fn mastery_rejects_bad_numbers() {
    let bad = |from: &str, to: &str| err_of(tweaked(from, to));
    assert!(bad("master_bends = 10", "master_bends = 0").contains("master_bends"));
    assert!(
        bad("earth = 8, water = 8, air = 16", "earth = 0, water = 8, air = 16")
            .contains("master_bends_per_nation")
    );
    assert!(bad("master_forms = 3", "master_forms = 0").contains("master_forms"));
    assert!(bad("adept_forms = 2", "adept_forms = 0").contains("adept_forms"));
    assert!(bad("adept_forms = 2", "adept_forms = 4").contains("adept_forms"));
    assert!(bad("adept_share = 0.5", "adept_share = 0.0").contains("adept_share"));
    assert!(bad("adept_share = 0.5", "adept_share = 1.5").contains("adept_share"));
    assert!(bad("master_chi = 0.8", "master_chi = 0.0").contains("master_chi"));
    assert!(bad("master_chi = 0.8", "master_chi = 1.5").contains("master_chi"));
}

/// `master_forms` can never ask for more forms than the smallest nation's own ability count
/// (#360): the bundled Fire and Water both have exactly 3.
#[test]
fn master_forms_cannot_exceed_a_nations_own_ability_count() {
    // Each nation's fewest is 5 since the festivals (#365) and master techniques (#366).
    let e = err_of(tweaked("master_forms = 3", "master_forms = 6"));
    assert!(e.contains("master_forms (6)") && e.contains("has abilities (5)"), "{e}");
}

/// `[mastery.titles]` must cover every nation, and name no other (#360).
#[test]
fn mastery_titles_must_cover_every_nation_and_no_other() {
    let missing = err_of(tweaked("[mastery.titles.air]", "[mastery.titles.mars]"));
    assert!(missing.contains("air") || missing.contains("mars"), "{missing}");
}

/// `[[ability]]`'s optional `rank` is `adept` or `master`; `novice` (everyone's rank already, so
/// it gates nothing) is rejected, and the other two resolve onto `AbilityDef::rank` (#360).
#[test]
fn ability_rank_is_adept_or_master_never_novice() {
    use crate::bending::Rank;

    let novice = ability("rank='novice'\n[ability.effect]\nkind='probe'");
    assert!(err_of(load(&novice, "")).contains("rank must be adept or master"));

    let adept = ability("rank='adept'\n[ability.effect]\nkind='probe'");
    let defs = load(&adept, "").unwrap();
    assert_eq!(defs.ability(defs.ability_id("x").unwrap()).rank, Some(Rank::Adept));

    let master = ability("rank='master'\n[ability.effect]\nkind='probe'");
    let defs = load(&master, "").unwrap();
    assert_eq!(defs.ability(defs.ability_id("x").unwrap()).rank, Some(Rank::Master));

    // Most abilities, including every signature, name no rank at all.
    let defs = load(PROBE, "").unwrap();
    assert_eq!(defs.ability(defs.ability_id("probe").unwrap()).rank, None);
}

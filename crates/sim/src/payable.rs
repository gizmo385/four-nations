//! Every building a nation can unlock is payable from what it can obtain (#368,
//! docs/design/nation-buildings.md, "Sim changes", item 7).
//!
//! The "one of every building" sign (#354) counts every building a nation can unlock, and the
//! Harmony Gate's stages are the same for every nation. If either costs an item a nation can
//! never come by (a Water building costing metal, say), the sign or the gate is out of reach for
//! that nation and nothing in play would say why. This module works out, from the data alone,
//! which items each nation can ever obtain with its whole tree known, and lists every cost that
//! falls outside that set. The bundled data is checked by a test here, so a content change that
//! breaks the guarantee fails in review rather than in a playtest.
//!
//! "Can obtain" is deliberately generous: it asks whether an item has *any* source, never whether
//! there is enough of it (that is the supply survey's question, #348). The sources are:
//!
//! - harvests whose tech the nation can learn (or that no tech gates), and shore fishing once its
//!   feature's tech is learnable;
//! - the crops of farm plots and herb gardens the nation can unlock;
//! - the plants an orchard (or the Fishing Dock) the nation can unlock tends, through their own
//!   harvest;
//! - recipe outputs, first and alternative, of buildings the nation can unlock;
//! - items the nation's own bends produce (Metalbend's metal, Cut Ice's ice).
//!
//! Caravans are left out on purpose: a deal can be limited (`times`), the road opens only after
//! a chapter, and a nation whose only metal is a trader's isn't one the design means to wall
//! behind trade. The bundled data needs no caravan to pass.
//!
//! An item that `stands_for` another counts as both, since it pays for either.
//!
//! "Can unlock" is `TechDef::learnable_by`: the nation's own tree, a fusion, or a teachable tech
//! borrowed from another nation's newcomers.

use crate::bending::Effect;
use crate::building::BuildingDef;
use crate::defs::Defs;
use crate::jobs::ItemId;
use crate::nation::Nation;
use crate::research::Feature;

/// One cost a nation can never pay: `building` (a building id, or the endeavor stage's id) needs
/// `item`, which nothing `nation` can learn ever yields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unpayable {
    pub nation: Nation,
    pub building: String,
    pub item: String,
}

impl std::fmt::Display for Unpayable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} can unlock {} but can never obtain its {}",
            self.nation, self.building, self.item
        )
    }
}

/// Whether `nation` can ever unlock `building`: no tech gates it, or the tech is learnable.
fn unlockable(defs: &Defs, nation: Nation, building: &BuildingDef) -> bool {
    building.unlocked_by.is_none_or(|t| defs.tech(t).learnable_by(nation))
}

/// Whether `nation` can ever learn the tech `id`, `None` meaning no tech gates it.
fn learnable(defs: &Defs, nation: Nation, id: Option<crate::research::TechId>) -> bool {
    id.is_none_or(|t| defs.tech(t).learnable_by(nation))
}

/// Every item `nation` can ever obtain with its whole tree known, indexed by `ItemId`.
pub fn obtainable(defs: &Defs, nation: Nation) -> Vec<bool> {
    let mut can = vec![false; defs.items.len()];
    let mut add = |item: ItemId| can[item.0 as usize] = true;

    for h in &defs.harvests {
        if learnable(defs, nation, h.unlocked_by) {
            add(h.item);
        }
    }
    if let Some(shore) = &defs.shore_fishing
        && learnable(defs, nation, defs.feature_tech(Feature::ShoreFishing))
    {
        add(shore.harvest.item);
    }
    for b in defs.buildings.iter().filter(|b| unlockable(defs, nation, b)) {
        if let Some(f) = b.farm {
            add(f.crop);
        }
        if let Some(h) = b.orchard.and_then(|o| defs.harvest(o.plants)) {
            add(h.item);
        }
        for r in b.recipe.iter().chain(b.alt_recipes.iter().map(|a| &a.recipe)) {
            add(r.output.item);
        }
    }
    for a in defs.abilities.iter().filter(|a| a.of_nation(nation)) {
        if !learnable(defs, nation, a.unlocked_by) {
            continue;
        }
        match &a.effect {
            Effect::DrawItem { item, .. } => add(*item),
            Effect::Smelt { metal, .. } => add(*metal),
            _ => {}
        }
    }
    // A stand-in pays for what it stands for (brick for stone).
    for (i, item) in defs.items.iter().enumerate() {
        if can[i]
            && let Some(target) = item.stands_for
        {
            can[target.0 as usize] = true;
        }
    }
    can
}

/// Every cost in the data some nation can never pay: each non-endeavor building a nation can
/// unlock, and each Harmony Gate stage for every nation. Empty for good data.
pub fn unpayable(defs: &Defs) -> Vec<Unpayable> {
    let mut out = Vec::new();
    for nation in Nation::ALL {
        let can = obtainable(defs, nation);
        let mut check = |what: &str, cost: &[crate::building::CostItem]| {
            for c in cost.iter().filter(|c| !can[c.item.0 as usize]) {
                out.push(Unpayable {
                    nation,
                    building: what.to_owned(),
                    item: defs.item(c.item).id.clone(),
                });
            }
        };
        for b in defs.buildings.iter().filter(|b| !b.endeavor && unlockable(defs, nation, b)) {
            check(&b.id, &b.cost);
        }
        for s in &defs.endeavor.stages {
            check(&s.id, &s.cost);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::building::CostItem;

    #[test]
    fn every_building_a_nation_can_unlock_is_payable_from_what_it_can_obtain() {
        let defs = Defs::bundled();
        let missing: Vec<String> = unpayable(&defs).iter().map(|u| u.to_string()).collect();
        assert!(missing.is_empty(), "unpayable costs:\n{}", missing.join("\n"));
    }

    #[test]
    fn a_water_building_costing_an_item_water_cannot_obtain_is_named() {
        let mut defs = Defs::bundled();
        // A made-up item no harvest, crop, recipe or bend yields.
        let mut lantern_glass = defs.items[0].clone();
        lantern_glass.id = "lantern_glass".into();
        lantern_glass.stands_for = None;
        lantern_glass.food = None;
        defs.items.push(lantern_glass);
        let glass = defs.item_id("lantern_glass").unwrap();
        let igloo = defs.building_id("igloo").unwrap();
        defs.buildings[igloo.0 as usize].cost.push(CostItem { item: glass, count: 1 });
        assert_eq!(
            unpayable(&defs),
            [Unpayable {
                nation: Nation::Water,
                building: "igloo".into(),
                item: "lantern_glass".into(),
            }]
        );
        assert_eq!(
            unpayable(&defs)[0].to_string(),
            "Water can unlock igloo but can never obtain its lantern_glass"
        );
    }
}

//! The Factory (docs/design/horizons-phase-4.md, `great_works`, #725).
//!
//! A finished building with a recipe and `uses_power`, whose footprint is within `radius` of a
//! power source whose `automate` upgrade is known, is **automated** unless the player took it
//! off (`Command::SetAutomated { on: false }`, `Building::manual`). Its Craft jobs can't be
//! claimed. Its batch runs on its own at `rate` times the recipe's plain speed (the recipe's
//! `modifier` applies, the power boost doesn't), and its inputs, one batch at a time, come by a
//! **Supply** haul: a `JobKind::Refuel` on the building that fetches the next input short
//! (`run_supply`), as a fuel bunker's does. The output drops beside it as a crafter's would, and
//! `stock_limit` still idles it.

use crate::jobs::{ItemId, JobKind, Stack};

use serde::{Deserialize, Serialize};

use super::work::route_from;
use super::*;

/// A batch's inputs as `(item, delivered, needed)`, and the work done as a fraction
/// (`World::craft_batch`).
pub type CraftBatch = (Vec<(ItemId, u32, u32)>, f32);

/// What a worn machine needs brought to run again (#1039, docs/design/factory-endgame.md,
/// "Wear"): a tool, used up.
pub(super) const TEND_ITEM: &str = "tool";

/// One automating yard a machine stands in (`World::yards_reaching`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct YardReach {
    pub anchor: Pos,
    pub rate: f32,
    /// Its base load limit (`AutomateDef::capacity`), before crews; `None` for no limit.
    pub capacity: Option<u32>,
}

/// The fastest of `yards`, and of two as fast the first by anchor (they come sorted by anchor).
pub(super) fn best_yard(yards: &[YardReach]) -> Option<(Pos, f32)> {
    yards
        .iter()
        .map(|y| (y.anchor, y.rate))
        .reduce(|best, next| if next.1 > best.1 { next } else { best })
}

/// Where a share of a machine's output goes (`Command::SetShare`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitTo {
    /// Out the door, for the haulers to take to stores.
    Stores,
    /// Straight into the batch of the touching machine anchored here.
    Machine(Pos),
}

/// One destination of a machine's output split, with its share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    pub to: SplitTo,
    pub weight: u8,
}

impl World {
    /// The rate the building anchored on `pos` runs at with no crafter, if it is automated now.
    pub fn automated(&self, pos: Pos, defs: &Defs) -> Option<f32> {
        let b = self.anchored(pos)?;
        if b.manual {
            return None;
        }
        self.yard_rate(pos, defs)
    }

    /// Whether the building anchored on `pos` stands in an automating yard, on automation or
    /// taken off it: what `Command::SetAutomated` accepts.
    pub fn automatable(&self, pos: Pos, defs: &Defs) -> bool {
        self.yard_rate(pos, defs).is_some()
    }

    /// The batch under way at the recipe building anchored on `pos`, for a client's readout:
    /// each input as `(item, delivered, needed)`, and the work done as a fraction of the batch.
    /// `None` off a recipe building; all zeros before a batch begins.
    pub fn craft_batch(&self, pos: Pos, defs: &Defs) -> Option<CraftBatch> {
        let recipe = self.recipe_at(pos, defs)?;
        let state = self.anchored(pos)?.craft.as_ref();
        let inputs = recipe
            .inputs
            .iter()
            .enumerate()
            .map(|(k, c)| {
                let got = state.and_then(|s| s.delivered.get(k)).copied().unwrap_or(0);
                (c.item, got.min(c.count), c.count)
            })
            .collect();
        let done = state.map_or(0.0, |s| (s.progress / recipe.work.max(f32::EPSILON)).min(1.0));
        Some((inputs, done))
    }

    /// The rate of the best automating yard the building anchored on `pos` stands in, whether
    /// or not the player took it off automation: `None` for a building automation can't touch.
    fn yard_rate(&self, pos: Pos, defs: &Defs) -> Option<f32> {
        self.yard_of(pos, defs).map(|(_, rate)| rate)
    }

    /// The automating yard the building anchored on `pos` draws on, as the yard's anchor and
    /// rate. A machine on automation in reach of one yard draws on it; in reach of several with
    /// a load limit, the load is shared out (`World::yard_assignment`, #1096), so a second
    /// turbine beside a browned-out one takes its share. Off automation (or with every yard in
    /// reach unlimited), the fastest, and of two as fast the first by anchor.
    pub fn yard_of(&self, pos: Pos, defs: &Defs) -> Option<(Pos, f32)> {
        let yards = self.yards_reaching(pos, defs);
        let best = best_yard(&yards)?;
        let shared = yards.len() > 1
            && yards.iter().any(|y| y.capacity.is_some())
            && self.anchored(pos).is_some_and(|b| !b.manual);
        if !shared {
            return Some(best);
        }
        Some(self.yard_assignment(defs).get(&pos).copied().unwrap_or(best))
    }

    /// Every running automating yard whose reach the building anchored on `pos` stands in, by
    /// anchor: empty for a building automation can't touch.
    pub(super) fn yards_reaching(&self, pos: Pos, defs: &Defs) -> Vec<YardReach> {
        if !self.has_kind(Kind::Automates) {
            return Vec::new();
        }
        let Some(b) = self.anchored(pos) else { return Vec::new() };
        let def = defs.building(b.id);
        if def.recipe.is_none() || !def.uses_power {
            return Vec::new();
        }
        let foot = b.footprint();
        let touches = |terrains: &[crate::defs::Terrain]| {
            terrains.is_empty()
                || foot
                    .ring()
                    .filter_map(|p| self.map.get(p))
                    .any(|t| terrains.contains(&t.terrain))
        };
        let mut out: Vec<YardReach> = self
            .of_kind(Kind::Automates)
            .filter_map(|s| {
                let (tech, a) = defs.building(s.id).automate_upgrade.as_ref()?;
                (self.research.is_known(*tech)
                    && s.footprint().gap(foot) <= a.radius as i32
                    && touches(&a.beside))
                .then_some(YardReach {
                    anchor: s.anchor,
                    rate: a.rate,
                    capacity: (a.capacity > 0).then_some(a.capacity),
                })
            })
            .collect();
        out.sort_by_key(|y| y.anchor);
        out
    }

    /// `Command::SetAutomated`: puts the building anchored on `pos` on automation, or gives it
    /// back to a crafter. Refused off a finished building, while no automating tech is known,
    /// and outside every automating yard.
    pub(super) fn set_automated(
        &mut self,
        pos: Pos,
        on: bool,
        defs: &Defs,
    ) -> Result<(), RecipeError> {
        let Some(b) = self.anchored(pos) else {
            return Err(if self.sites.contains_key(&pos) {
                RecipeError::Site
            } else {
                RecipeError::NoBuilding
            });
        };
        if defs.building(b.id).recipe.is_none() {
            return Err(RecipeError::NoSuchRecipe);
        }
        // The sources this city's tree shows, so the refusal names a tech it can see (Fire's
        // Great Works before the gate, not the Republic's Mechanisms).
        let united = self.united();
        let sources: Vec<_> = defs
            .buildings
            .iter()
            .filter_map(|d| Some((d, d.automate_upgrade.as_ref()?.0)))
            .filter(|&(_, t)| {
                let tech = defs.tech(t);
                tech.open_to(self.nation) && tech.visible_when(united)
            })
            .collect();
        if !sources.iter().any(|&(_, t)| self.research.is_known(t)) {
            let tech = sources.first().map_or("automation", |&(_, t)| defs.tech(t).name.as_str());
            return Err(RecipeError::Locked(tech.to_owned()));
        }
        if self.yard_rate(pos, defs).is_none() {
            let name = sources.first().map_or("", |(d, _)| d.display_name(self.nation));
            return Err(RecipeError::NotInYard(name.to_owned()));
        }
        self.anchored_mut(pos).expect("just found").manual = !on;
        Ok(())
    }

    /// Whether the automated machine anchored on `pos` has stopped for tending (#1039): it has
    /// run `JobSettings::tend_every` batches since a settler last brought it a tool. Its Supply
    /// haul fetches the tool; nothing else is fetched, and no batch runs, until it arrives.
    pub fn needs_tending(&self, pos: Pos, defs: &Defs) -> bool {
        let every = defs.jobs.tend_every;
        // A machine that makes the tending tool is never held up for one (#1112): at 0 Tools it
        // would wait on itself.
        let makes_tool = self
            .recipe_at(pos, defs)
            .is_some_and(|r| defs.item_id(TEND_ITEM) == Some(r.output.item));
        every > 0 && !makes_tool && self.anchored(pos).is_some_and(|b| b.wear >= every)
    }

    /// `Command::SetShare`: sets `to`'s share of the output of the recipe building anchored on
    /// `pos` to `weight` (0 takes it off the split). Refused off a finished recipe building, and
    /// for a machine that isn't one of its `split_destinations`.
    pub(super) fn set_share(
        &mut self,
        pos: Pos,
        to: SplitTo,
        weight: u8,
        defs: &Defs,
    ) -> Result<(), RecipeError> {
        let Some(b) = self.anchored(pos) else {
            return Err(if self.sites.contains_key(&pos) {
                RecipeError::Site
            } else {
                RecipeError::NoBuilding
            });
        };
        if defs.building(b.id).recipe.is_none() {
            return Err(RecipeError::NoSuchRecipe);
        }
        if weight > 0 && !self.split_destinations(pos, defs).contains(&to) {
            return Err(RecipeError::NotTouching);
        }
        let b = self.anchored_mut(pos).expect("just found");
        match b.split.iter_mut().find(|s| s.to == to) {
            Some(share) if weight > 0 => share.weight = weight,
            Some(_) => b.split.retain(|s| s.to != to),
            None if weight > 0 => b.split.push(Share { to, weight }),
            None => {}
        }
        b.split_turn = 0;
        Ok(())
    }

    /// The machines a batch from the building anchored on `pos` can pass straight to
    /// (docs/design/factory-endgame.md, "How machines connect", #1038): every other recipe
    /// building whose footprint touches it and whose recipe takes `item`, in tile order.
    pub fn touching_takers(&self, pos: Pos, item: ItemId, defs: &Defs) -> Vec<Pos> {
        let Some(foot) = self.anchored(pos).map(|b| b.footprint()) else { return Vec::new() };
        self.buildings()
            .filter(|b| b.anchor != pos && b.footprint().gap(foot) == 1)
            .filter(|b| {
                self.recipe_at(b.anchor, defs)
                    .is_some_and(|r| r.inputs.iter().any(|c| c.item == item))
            })
            .map(|b| b.anchor)
            .collect()
    }

    /// Where the recipe building anchored on `pos` can send its output: each touching machine
    /// that takes it (`touching_takers`, in tile order), then stores. What a split editor lists.
    pub fn split_destinations(&self, pos: Pos, defs: &Defs) -> Vec<SplitTo> {
        let Some(recipe) = self.recipe_at(pos, defs) else { return Vec::new() };
        let mut out: Vec<SplitTo> = self
            .touching_takers(pos, recipe.output.item, defs)
            .into_iter()
            .map(SplitTo::Machine)
            .collect();
        out.push(SplitTo::Stores);
        out
    }

    /// The output split of the building anchored on `pos` (`Command::SetShare`): each
    /// destination with its share, in the order they were added. Empty for the default, which
    /// hands each batch to the first touching machine with room and the rest to stores.
    pub fn split_of(&self, pos: Pos) -> &[Share] {
        self.anchored(pos).map_or(&[], |b| b.split.as_slice())
    }

    /// Every pass-across link in the city, for the production overlay
    /// (docs/design/factory-endgame.md, "The map, with the production overlay"): `(from, to)`
    /// anchors, one per automated machine and touching machine its batches go straight into.
    /// With a split set, only the machines it gives a share; a machine on a crafter passes
    /// nothing across, so it has no links.
    pub fn flow_links(&self, defs: &Defs) -> Vec<(Pos, Pos)> {
        let mut out = Vec::new();
        for b in self.buildings() {
            let pos = b.anchor;
            if self.automated(pos, defs).is_none() {
                continue;
            }
            let Some(recipe) = self.recipe_at(pos, defs) else { continue };
            let split = &b.split;
            out.extend(
                self.touching_takers(pos, recipe.output.item, defs)
                    .into_iter()
                    .filter(|&to| {
                        split.is_empty()
                            || split.iter().any(|s| s.to == SplitTo::Machine(to) && s.weight > 0)
                    })
                    .map(|to| (pos, to)),
            );
        }
        out
    }

    /// Every automating yard running now, for the production overlay: each source whose
    /// automating tech is known, as its footprint and radius. A yard that also needs the rock or
    /// the water beside a machine (`AutomateDef::beside`) still shows its whole radius.
    pub fn yards(&self, defs: &Defs) -> Vec<(crate::geom::Footprint, u32)> {
        if !self.has_kind(Kind::Automates) {
            return Vec::new();
        }
        self.of_kind(Kind::Automates)
            .filter_map(|s| {
                let (tech, a) = defs.building(s.id).automate_upgrade.as_ref()?;
                self.research.is_known(*tech).then_some((s.footprint(), a.radius))
            })
            .collect()
    }

    /// Hands `stack`, a batch just finished at `pos`, on (docs/design/factory-endgame.md, "How
    /// machines connect"). With no split set, as much as touching machines' batches have room
    /// for goes to them, first in tile order first. With a split, each unit is dealt in turn to
    /// the split's destinations by their shares; a machine with no room passes the unit to the
    /// next destination in the split, and stores always take it. Returns what's left for the
    /// ground by the door.
    fn pass_across(&mut self, pos: Pos, mut stack: Stack, defs: &Defs) -> Stack {
        let split = self.split_of(pos).to_vec();
        if split.is_empty() {
            for target in self.touching_takers(pos, stack.item, defs) {
                if stack.count == 0 {
                    break;
                }
                let take = self.batch_room(target, stack.item, defs).min(stack.count);
                if take == 0 {
                    continue;
                }
                self.hand_to(target, Stack { item: stack.item, count: take }, defs);
                stack.count -= take;
            }
            return stack;
        }
        let takers = self.touching_takers(pos, stack.item, defs);
        let total: u32 = split.iter().map(|s| u32::from(s.weight)).sum();
        let mut left = 0;
        for _ in 0..stack.count {
            let turn = self.anchored(pos).map_or(0, |b| b.split_turn) % total.max(1);
            if let Some(b) = self.anchored_mut(pos) {
                b.split_turn = b.split_turn.wrapping_add(1);
            }
            let mut acc = 0;
            let first = split
                .iter()
                .position(|s| {
                    acc += u32::from(s.weight);
                    turn < acc
                })
                .unwrap_or(0);
            let mut placed = false;
            for k in 0..split.len() {
                match split[(first + k) % split.len()].to {
                    SplitTo::Stores => break,
                    SplitTo::Machine(target) => {
                        if takers.contains(&target) && self.batch_room(target, stack.item, defs) > 0
                        {
                            self.hand_to(target, Stack { item: stack.item, count: 1 }, defs);
                            placed = true;
                            break;
                        }
                    }
                }
            }
            if !placed {
                left += 1;
            }
        }
        Stack { item: stack.item, count: left }
    }

    /// How many of `item` the batch under way at `target` still has room for.
    fn batch_room(&self, target: Pos, item: ItemId, defs: &Defs) -> u32 {
        let Some(recipe) = self.recipe_at(target, defs) else { return 0 };
        let Some(idx) = recipe.inputs.iter().position(|c| c.item == item) else { return 0 };
        let have = self.craft(target).and_then(|s| s.delivered.get(idx).copied()).unwrap_or(0);
        recipe.inputs[idx].count.saturating_sub(have)
    }

    /// Puts `stack` into `target`'s batch, which has room for it (`batch_room`).
    fn hand_to(&mut self, target: Pos, stack: Stack, defs: &Defs) {
        if let Some(recipe) = self.recipe_at(target, defs) {
            self.deliver_to_craft(target, stack, recipe);
            self.tallies.count_school("passed_across", stack.count);
        }
    }

    /// The next input an automated building's batch is short, or `None` when it needs nothing
    /// (not automated, idle at its stock limit, or fully supplied).
    pub(super) fn supply_shortfall(&self, pos: Pos, defs: &Defs) -> Option<(ItemId, u32)> {
        self.automated(pos, defs)?;
        if self.needs_tending(pos, defs) {
            return Some((defs.item_id(TEND_ITEM)?, 1));
        }
        if self.craft_idle(pos, defs) {
            return None;
        }
        self.next_craft_shortfall(pos, self.recipe_at(pos, defs)?)
    }

    /// Once a tick: every automated building with its batch supplied works it; one short posts
    /// a Supply haul if it has none.
    pub(super) fn tick_automation(&mut self, defs: &Defs) {
        if !self.has_kind(Kind::Automates) {
            return;
        }
        let anchors: Vec<Pos> = self.buildings().map(|b| b.anchor).collect();
        // The load at the tick's start: a batch finishing mid-loop doesn't change who browns out.
        let loads = self.yard_loads(defs);
        let assigned = self.yard_assignment(defs);
        for pos in anchors {
            if self.anchored(pos).is_none_or(|b| b.manual) {
                continue;
            }
            let Some(&(yard, rate)) = assigned.get(&pos) else { continue };
            let rate = rate * loads.get(&yard).map_or(1.0, super::plant::YardLoad::speed);
            // A spirit vine against its edge (F6b, docs/design/spirits.md) slows it.
            let rate = if self.choked(pos, defs) { rate * defs.spirits.vine_choke } else { rate };
            let Some(recipe) = self.recipe_at(pos, defs) else { continue };
            if self.needs_tending(pos, defs) {
                if !self.jobs.iter().any(|j| j.kind == JobKind::Refuel { pos }) {
                    self.add_job(JobKind::Refuel { pos });
                }
                continue;
            }
            if self.craft_idle(pos, defs) {
                continue;
            }
            if self.next_craft_shortfall(pos, recipe).is_some() {
                if !self.jobs.iter().any(|j| j.kind == JobKind::Refuel { pos }) {
                    self.add_job(JobKind::Refuel { pos });
                }
                continue;
            }
            let speed = recipe.modifier.as_deref().and_then(|m| self.modifiers().get(m));
            let step = rate * speed.unwrap_or(1.0) / TICKS_PER_SECOND as f32;
            let (len, work, output) = (recipe.inputs.len(), recipe.work, recipe.output);
            let b = self.anchored_mut(pos).expect("listed");
            let state = b.craft.get_or_insert_with(|| super::forge::CraftState {
                delivered: vec![0; len],
                progress: 0.0,
            });
            state.progress += step;
            if state.progress >= work {
                b.craft = None;
                self.record_batch(recipe);
                let left =
                    self.pass_across(pos, Stack { item: output.item, count: output.count }, defs);
                if left.count > 0 {
                    self.place_output(pos, left);
                }
                self.tallies.count_school("automated_batches", 1);
                if self.united()
                    && let Some(b) = self.anchored_mut(pos)
                {
                    b.wear += 1;
                }
                if self
                    .building_at(pos)
                    .is_some_and(|b| defs.building(b).id == super::forge::STEELWORKS)
                {
                    self.tallies.count_school("steel_made", output.count);
                }
            }
        }
    }

    /// One tick of a unit on a Supply haul to the automated building anchored on `pos`: fetch
    /// the next input short from the nearest store, carry it over and put it in the batch. One
    /// trip finishes the job; `tick_automation` posts another while the batch is still short.
    pub(super) fn run_supply(&mut self, i: usize, id: JobId, pos: Pos, defs: &Defs) {
        let Some(idx) = self.job_index(id) else { return self.finish_job(i) };
        let Some(recipe) = self.recipe_at(pos, defs) else {
            self.jobs.remove(idx);
            return self.finish_job(i);
        };
        let tend = self.needs_tending(pos, defs).then(|| defs.item_id(TEND_ITEM)).flatten();
        let wanted =
            |s: &Stack| tend == Some(s.item) || recipe.inputs.iter().any(|c| c.item == s.item);
        if let Some(stack) = self.units[i].carrying.filter(wanted) {
            if !self.go_or_abandon(i, id, StandRule::Building(pos), defs) {
                return;
            }
            if tend == Some(stack.item) {
                // Tended (#1039): the tool is used up, and the machine runs again.
                if stack.count > 1 {
                    self.place_ground(pos, Stack { item: stack.item, count: stack.count - 1 });
                }
                if let Some(b) = self.anchored_mut(pos) {
                    b.wear = 0;
                }
                self.tallies.count_school("tended", 1);
            } else {
                self.deliver_to_craft(pos, stack, recipe);
            }
            self.units[i].carrying = None;
            self.units[i].route = None;
            let idx = self.job_index(id).expect("still queued");
            self.jobs.remove(idx);
            return self.finish_job(i);
        }
        let Some((item, short)) = self.supply_shortfall(pos, defs) else {
            self.jobs.remove(idx);
            return self.finish_job(i);
        };
        if self.units[i].carrying.is_some() {
            self.jobs.remove(idx);
            return self.finish_job(i);
        }
        if self.keep_walking(i, defs) {
            return;
        }
        let flood = self.flood_from(i);
        let Some((source, stand)) = self.nearest_source(&flood, item) else {
            return self.abandon_job(i, id, defs);
        };
        if self.units[i].route.is_none() {
            match flood.path_to(stand) {
                Some(path) => self.units[i].route = Some(route_from(path)),
                None => return self.abandon_job(i, id, defs),
            }
        }
        if !self.walk(i, defs) {
            return;
        }
        let take = self.take_for_build(i, source, short, defs);
        if take == 0 {
            return self.abandon_job(i, id, defs);
        }
        self.units[i].carrying = Some(Stack { item, count: take });
        self.units[i].route = None;
    }

    /// Whether some store holds what the automated building on `pos` is short of.
    pub(super) fn supply_ready(&self, pos: Pos, defs: &Defs) -> bool {
        self.supply_shortfall(pos, defs).is_some_and(|(item, _)| self.any_source_for_fuel(item))
    }
}

#[cfg(test)]
mod tests;

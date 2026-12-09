//! Cisterns (`[building.drink]`, #431, docs/design/late-tree.md, "`pottery`"): a small,
//! rain-fed store of drinking water.
//!
//! - **Where to drink.** A passable tile beside a finished Cistern (its footprint's `ring`) is a
//!   spot to drink while it holds at least one drink (`cistern_spots`). `plan_drink` counts it
//!   with the rivers and lakes, and with the fresh ones too when `fresh` is set.
//! - **Spending.** A drink taken there spends one (`take_cistern_drink`), unless fresh water
//!   from the land (a river, lake or ford, a barrel or an aqueduct) is right beside the drinker:
//!   then it drinks that and the store keeps. A fresh Cistern's drink never rolls sickness.
//! - **Refilling.** Once every in-game minute (`tick_cisterns`) each one gains its
//!   `refill_per_minute` for the current season, up to `capacity`; a season with no rate (winter,
//!   in the data) gains nothing. Water is kept in thousandths of a drink, so the sums are
//!   integers and deterministic.
//!
//! A finished Cistern starts full.

use super::buildings::Kind;
use super::*;
use crate::building::DrinkDef;

/// Thousandths of a drink: what a Cistern's water is counted in.
pub const MILLI: u32 = 1000;

impl World {
    /// The drinks the Cistern anchored on `anchor` holds, and its capacity, or `None` if there
    /// is no Cistern there. For the cursor panel's `Water: 6 of 10`.
    pub fn cistern_water(&self, anchor: Pos, defs: &Defs) -> Option<(u32, u32)> {
        let b = self.anchored(anchor)?;
        let def = defs.building(b.id).drink.as_ref()?;
        Some((b.water.unwrap_or(0) / MILLI, def.capacity))
    }

    /// The drink def and footprint of every finished Cistern with at least one drink in it, in
    /// anchor order.
    fn wet_cisterns<'a>(
        &'a self,
        defs: &'a Defs,
    ) -> impl Iterator<Item = (&'a DrinkDef, crate::geom::Footprint)> + 'a {
        self.of_kind(Kind::Drink)
            .filter(|b| b.water.unwrap_or(0) >= MILLI)
            .filter_map(|b| defs.building(b.id).drink.as_ref().map(|d| (d, b.footprint())))
    }

    /// The tiles `plan_drink` counts as a spot beside a Cistern with water in it: every one, and
    /// those beside a fresh one. Both empty with no Cistern standing.
    pub(super) fn cistern_spots(&self, defs: &Defs) -> (BTreeSet<Pos>, BTreeSet<Pos>) {
        let (mut any, mut fresh) = (BTreeSet::new(), BTreeSet::new());
        if !self.has_kind(Kind::Drink) {
            return (any, fresh);
        }
        for (def, foot) in self.wet_cisterns(defs) {
            for p in foot.ring().filter(|&p| self.map.get(p).is_some()) {
                any.insert(p);
                if def.fresh {
                    fresh.insert(p);
                }
            }
        }
        (any, fresh)
    }

    /// Whether `pos` has fresh water from the land beside it: a river, lake or ford, a barrel at
    /// the door, or a flowing aqueduct. A drink there never needs a Cistern's store.
    fn fresh_from_the_land(&self, pos: Pos, defs: &Defs) -> bool {
        self.is_barrel_door(pos, defs)
            || self.flow(defs).beside(&self.map, pos)
            || self.map.neighbors(pos, true).any(|q| self.map[q].terrain.is_fresh())
    }

    /// The anchor of the Cistern a drink at `pos` would come from: the first beside it, in
    /// anchor order, with a drink in it. `None` when the land's own fresh water is right there
    /// (`fresh_from_the_land`), or no Cistern beside it has water.
    fn cistern_for(&self, pos: Pos, defs: &Defs) -> Option<Pos> {
        if !self.has_kind(Kind::Drink) || self.fresh_from_the_land(pos, defs) {
            return None;
        }
        self.of_kind(Kind::Drink)
            .filter(|b| b.water.unwrap_or(0) >= MILLI)
            .find(|b| b.footprint().distance(pos) == 1)
            .map(|b| b.anchor)
    }

    /// Whether a drink can be had at `pos` right now: water beside it, a barrel, an aqueduct, or
    /// a Cistern with a drink left. A spot a crowd drained since it was planned isn't.
    pub(super) fn can_drink_at(&self, pos: Pos, defs: &Defs) -> bool {
        self.is_barrel_door(pos, defs)
            || self.flow(defs).beside(&self.map, pos)
            || self.map.neighbors(pos, true).any(|q| self.map[q].terrain.is_water())
            || self.cistern_for(pos, defs).is_some()
    }

    /// Spends one drink from the Cistern a drink at `pos` comes from, if it comes from one.
    /// Returns whether that Cistern's water is fresh, or `None` if no Cistern gave it.
    pub(super) fn take_cistern_drink(&mut self, pos: Pos, defs: &Defs) -> Option<bool> {
        let anchor = self.cistern_for(pos, defs)?;
        let b = self.anchored_mut(anchor)?;
        let water = b.water.get_or_insert(0);
        *water = water.saturating_sub(MILLI);
        let id = b.id;
        defs.building(id).drink.as_ref().map(|d| d.fresh)
    }

    /// Refills every Cistern by its season's rate, once every in-game minute.
    pub(super) fn tick_cisterns(&mut self, defs: &Defs) {
        let minute = 60 * TICKS_PER_SECOND as u64;
        if !self.tick.is_multiple_of(minute) || !self.has_kind(Kind::Drink) {
            return;
        }
        let season = self.season(defs).id.clone();
        let anchors: Vec<Pos> = self.of_kind(Kind::Drink).map(|b| b.anchor).collect();
        for anchor in anchors {
            let Some(b) = self.anchored_mut(anchor) else { continue };
            let Some(def) = defs.building(b.id).drink.as_ref() else { continue };
            let Some(&rate) = def.refill_per_minute.get(&season) else { continue };
            let add = (rate * MILLI as f32).round() as u32;
            let water = b.water.get_or_insert(0);
            *water = (*water + add).min(def.capacity * MILLI);
        }
    }
}

#[cfg(test)]
mod tests;

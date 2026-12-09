//! Spring floods (#199, docs/design/floods.md, `[flood]` in `data/seasons.toml`).
//!
//! Owner decision (2026-10-25): floods are non-destructive, rare and seeded-random, with no
//! advance warning. Low tiles go wet and impassable for a few minutes and crops pause, but no
//! items or crops are lost.
//!
//! - **When.** Only while the difficulty preset has `seasons` on, and only in `[flood].season`
//!   (spring) of a year from `first_year` on. Whether a year floods, and on which tick, is a pure
//!   function of the world seed and the year (`flood_plan`): its own RNG stream per year, so
//!   nothing about it is saved, and the same seed floods on the same ticks.
//! - **Where.** The same stream picks the start: a river or lake tile within `range` of the middle
//!   of the settlement's people. Every river and lake tile within `radius` of it rises, and the
//!   water spreads up to `spread` steps (4-way) over land and coast no more than `rise`
//!   elevation units above the water it came from.
//! - **What stops it.** A finished solid building, or one listed in `[flood].barriers` (#136's
//!   flood barrier), is neither entered nor passed. A tile holding a resource (a tree, a rock)
//!   stays dry but lets the water past. Mountains, fords, tunnels and ice never flood.
//! - **What it does.** Each flooded tile's terrain becomes `Terrain::Flooded` (impassable on
//!   foot, so routes, regions and job searches go around it), and a farm plot on one stops
//!   growing (`crop_growth_rate`). Its own terrain is kept in `World::flood`. Items, stockpiles,
//!   crops and buildings on it are left as they are; a unit standing on one wades out.
//! - **Receding.** After `minutes`, every tile still flooded gets its own terrain back.

use std::collections::{BTreeMap, VecDeque};

use crate::defs::Terrain;
use crate::rng::{self, SimRng};
use crate::seasons::FloodDef;

use super::season::{SeasonEvent, SeasonEventKind};
use super::*;

/// The flood standing now: when it recedes, and each flooded tile's own terrain.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Flood {
    /// The tick the water recedes on.
    pub until: u64,
    /// Every flooded tile and the terrain it had (land or coast), in position order.
    pub tiles: BTreeMap<Pos, Terrain>,
}

impl World {
    /// The flood standing now, if any (#199).
    pub fn flood(&self) -> Option<&Flood> {
        self.flood.as_ref()
    }

    /// Ticks until the water at `pos` recedes, or `None` if `pos` isn't flooded.
    pub fn flooded_for(&self, pos: Pos) -> Option<u64> {
        let f = self.flood.as_ref()?;
        f.tiles.contains_key(&pos).then(|| f.until.saturating_sub(self.tick))
    }

    /// Whether `pos` is under the flood now.
    pub fn is_flooded(&self, pos: Pos) -> bool {
        self.map.get(pos).is_some_and(|t| t.terrain == Terrain::Flooded)
    }

    /// Called once a tick from `World::tick`: recedes a standing flood when its time is up, or
    /// raises this year's when its tick comes.
    pub(super) fn tick_floods(&mut self, defs: &Defs) {
        if let Some(f) = &self.flood {
            if self.tick >= f.until {
                self.recede();
            }
            return;
        }
        let Some(def) = &defs.seasons.flood else { return };
        if !self.knobs(defs).seasons || self.season_index(defs) != def.season {
            return;
        }
        let year = self.year(defs);
        if let Some((at, mut rng)) = self.flood_plan(year, defs)
            && at == self.tick
        {
            self.rise(def, &mut rng, defs);
        }
    }

    /// Whether `year` floods and on which tick, with the stream positioned to pick the start:
    /// a pure function of the seed and the year (`rng::stream`), so it is never saved.
    pub(super) fn flood_plan(&self, year: u64, defs: &Defs) -> Option<(u64, SimRng)> {
        let def = defs.seasons.flood.as_ref()?;
        if year < def.first_year {
            return None;
        }
        let mut rng = rng::stream(self.seed ^ year.wrapping_mul(0x9E37_79B9_7F4A_7C15), "floods");
        if rng.random::<f32>() >= def.chance {
            return None;
        }
        let season = defs.seasons.season_ticks();
        let room = season.saturating_sub(defs.seasons.flood_ticks(def)).max(1);
        let offset = rng.random_range(0..room);
        let start = (year - 1) * defs.seasons.year_ticks() + def.season as u64 * season;
        // Tick 0 is never reached by `tick` (it adds one first), so a flood on it moves to 1.
        Some(((start + offset).max(1), rng))
    }

    /// The middle of the settlement's people (rounded down), or `None` with nobody on the map.
    fn flood_centre(&self) -> Option<Pos> {
        let n = self.units.len() as i64;
        if n == 0 {
            return None;
        }
        let (sx, sy) = self
            .units
            .iter()
            .fold((0i64, 0i64), |(x, y), u| (x + i64::from(u.pos.x), y + i64::from(u.pos.y)));
        Some(Pos::new((sx / n) as i32, (sy / n) as i32))
    }

    /// Raises a flood: picks the start from `rng`, spreads the water, swaps the terrain and logs
    /// it. Does nothing if there's no river or lake in range, or nothing low enough to flood.
    pub(super) fn rise(&mut self, def: &FloodDef, rng: &mut SimRng, defs: &Defs) {
        let Some(centre) = self.flood_centre() else { return };
        let fresh = |t: Terrain| matches!(t, Terrain::River | Terrain::Lake);
        let near = |c: Pos, r: u32| {
            let r = r as i32;
            (c.y - r..=c.y + r).flat_map(move |y| (c.x - r..=c.x + r).map(move |x| Pos::new(x, y)))
        };
        let sources: Vec<Pos> = near(centre, def.range)
            .filter(|&p| self.map.get(p).is_some_and(|t| fresh(t.terrain)))
            .collect();
        if sources.is_empty() {
            return;
        }
        let source = sources[rng.random_range(0..sources.len())];
        let tiles = self.flood_reach(source, def);
        if tiles.is_empty() {
            return;
        }
        let mut kept = BTreeMap::new();
        for p in tiles {
            kept.insert(p, self.map[p].terrain);
            self.map[p].terrain = Terrain::Flooded;
        }
        let count = kept.len() as u32;
        self.flood = Some(Flood { until: self.tick + defs.seasons.flood_ticks(def), tiles: kept });
        self.map_changed();
        self.log_event(SeasonEvent {
            tick: self.tick,
            kind: SeasonEventKind::FloodRose { tiles: count, at: source },
        });
    }

    /// The land a flood starting at `source` covers, by `def`'s rules (see the module docs).
    pub(super) fn flood_reach(&self, source: Pos, def: &FloodDef) -> Vec<Pos> {
        let fresh = |t: Terrain| matches!(t, Terrain::River | Terrain::Lake);
        // The best water level that has reached each tile, and the queue of tiles to spread from.
        let mut level: BTreeMap<Pos, u8> = BTreeMap::new();
        let mut queue: VecDeque<(Pos, u8, u32)> = VecDeque::new();
        let r = def.radius as i32;
        for y in source.y - r..=source.y + r {
            for x in source.x - r..=source.x + r {
                let p = Pos::new(x, y);
                if let Some(t) = self.map.get(p)
                    && fresh(t.terrain)
                {
                    queue.push_back((p, t.elevation.saturating_add(def.rise), 0));
                }
            }
        }
        let mut flooded = Vec::new();
        while let Some((p, lvl, steps)) = queue.pop_front() {
            if steps >= def.spread {
                continue;
            }
            for q in self.map.neighbors(p, false) {
                let t = &self.map[q];
                if !matches!(t.terrain, Terrain::Land | Terrain::Coast) || t.elevation > lvl {
                    continue;
                }
                if t.building.is_some_and(|b| !b.passable())
                    || self.building_at(q).is_some_and(|id| def.barriers.contains(&id))
                {
                    continue;
                }
                if level.get(&q).is_some_and(|&l| l >= lvl) {
                    continue;
                }
                if !level.contains_key(&q) && t.resource.is_none() {
                    flooded.push(q);
                }
                level.insert(q, lvl);
                queue.push_back((q, lvl, steps + 1));
            }
        }
        flooded.sort_by_key(|p| (p.y, p.x));
        flooded
    }

    /// The water goes down: every tile still flooded gets its own terrain back.
    fn recede(&mut self) {
        let Some(f) = self.flood.take() else { return };
        for (p, terrain) in f.tiles {
            if let Some(t) = self.map.get_mut(p)
                && t.terrain == Terrain::Flooded
            {
                t.terrain = terrain;
            }
        }
        self.map_changed();
        self.log_event(SeasonEvent { tick: self.tick, kind: SeasonEventKind::FloodReceded });
    }
}

#[cfg(test)]
mod tests;

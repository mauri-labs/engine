//! Materialize only the local broad phase of an immutable box catalogue.
//! Spatial membership is independent of texture and mesh residency.
use crate::collision::StaticCollision;
pub use engine_streaming::sectors::{SectorCell, SectorPolicy};
use engine_streaming::sectors::{SectorCommand, SectorPlanner};
use glam::Vec2;
use std::collections::{BTreeMap, BTreeSet};

type Bounds = ([f32; 3], [f32; 3]);

pub struct SectorBoxes {
    planner: SectorPlanner,
    boxes: Vec<Bounds>,
    index: BTreeMap<SectorCell, Vec<usize>>,
    wide: Vec<usize>,
    active: BTreeSet<SectorCell>,
    ids: Vec<usize>,
    query: StaticCollision,
    previous: Option<(Vec2, Vec2)>,
}

impl SectorBoxes {
    /// Keep one stable ID per collider even when it spans a corner.
    /// Very wide scenery stays resident instead of expanding an unbounded grid.
    pub fn new(
        boxes: impl IntoIterator<Item = Bounds>,
        policy: SectorPolicy,
    ) -> Result<Self, String> {
        let planner = SectorPlanner::new(policy).ok_or("Invalid sector policy")?;
        let mut rows = Vec::new();
        let mut index = BTreeMap::<_, Vec<_>>::new();
        let mut wide = Vec::new();
        for (center, half) in boxes {
            if rows.len() >= 65_536
                || !center.into_iter().all(f32::is_finite)
                || !half.into_iter().all(|v| v.is_finite() && v > 0.)
            {
                return Err("Invalid static collider catalogue".into());
            }
            let p = Vec2::new(center[0], center[2]);
            let d = Vec2::new(half[0], half[2]);
            let a = policy.cell_at(p - d).ok_or("Invalid sector minimum")?;
            let b = policy.cell_at(p + d).ok_or("Invalid sector maximum")?;
            let id = rows.len();
            rows.push((center, half));
            let w = i64::from(b.x) - i64::from(a.x) + 1;
            let h = i64::from(b.z) - i64::from(a.z) + 1;
            if w.saturating_mul(h) > 16 {
                wide.push(id);
            } else {
                for z in a.z..=b.z {
                    for x in a.x..=b.x {
                        index.entry(SectorCell { x, z }).or_default().push(id);
                    }
                }
            }
        }
        Ok(Self {
            planner,
            boxes: rows,
            index,
            wide,
            active: BTreeSet::new(),
            ids: Vec::new(),
            query: StaticCollision::from_boxes([])?,
            previous: None,
        })
    }

    /// A local pack can admit all indexed boxes without a second I/O operation.
    pub fn update(&mut self, position: Vec2, velocity: Vec2) -> bool {
        self.update_with(position, velocity, |_, _| true)
    }

    /// Call once at the start of the simulation tick. Return false from
    /// submit to defer admission to an explicit completion event. The same
    /// request is never delivered again while waiting for that event.
    pub fn update_with(
        &mut self,
        position: Vec2,
        velocity: Vec2,
        mut submit: impl FnMut(SectorCell, u32) -> bool,
    ) -> bool {
        if self.previous == Some((position, velocity)) {
            return !self.planner.blocked;
        }
        self.previous = None;
        if !self.planner.plan(position, velocity, &[]) {
            return false;
        }
        while let Some(cmd) = self.planner.next() {
            if let SectorCommand::Load { cell, generation } = cmd {
                if submit(cell, generation) {
                    self.planner.ready(cell, generation, true);
                }
            }
        }
        self.planner.tick();
        let mut changed = false;
        while let Some(cmd) = self.planner.next() {
            match cmd {
                SectorCommand::Activate { cell, .. } => changed |= self.active.insert(cell),
                SectorCommand::Remove { cell, .. } => changed |= self.active.remove(&cell),
                SectorCommand::Cancel { .. } => (),
                SectorCommand::Load { .. } => unreachable!("loads drained before commit"),
            }
        }
        if changed {
            let mut ids = self.wide.clone();
            for cell in &self.active {
                if let Some(rows) = self.index.get(cell) {
                    ids.extend_from_slice(rows);
                }
            }
            ids.sort_unstable();
            ids.dedup();
            if ids != self.ids {
                self.query = StaticCollision::from_boxes(ids.iter().map(|&i| self.boxes[i]))
                    .expect("validated immutable collider bounds");
                self.ids = ids;
            }
        }
        self.previous = Some((position, velocity));
        !self.planner.blocked
    }

    /// Accept a successfully verified page. Stale completions have no effect.
    pub fn ready(&mut self, cell: SectorCell, generation: u32) {
        self.previous = None;
        self.planner.ready(cell, generation, true);
    }

    pub fn allows(&self, from: Vec2, to: Vec2) -> bool {
        self.planner.allow(from, to)
    }

    pub fn resident_boxes(&self) -> usize {
        self.ids.len()
    }

    /// Refuse queries outside the protected footprint, including bad radii.
    pub fn overlaps_ball(&self, centre: [f32; 3], radius: f32) -> bool {
        !(radius > 0. && radius <= self.planner.policy().footprint && centre[1].is_finite())
            || !self.planner.allow_at(Vec2::new(centre[0], centre[2]))
            || self.query.overlaps_ball(centre, radius)
    }
}

#[cfg(test)]
mod tests;

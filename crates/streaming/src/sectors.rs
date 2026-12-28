use glam::Vec2;

/// Uniform XZ grid for critical collider residency. Independent of visual Paging.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SectorPolicy {
    pub origin: Vec2,
    pub cell: f32,
    pub footprint: f32,
    pub speed: f32,
    pub latency: f32,
    pub braking: f32,
    pub max_cells: usize,
    pub max_pending: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SectorCell {
    pub x: i32,
    pub z: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectorCommand {
    Load { cell: SectorCell, generation: u32 },
    Cancel { cell: SectorCell, generation: u32 },
    Activate { cell: SectorCell, generation: u32 },
    Remove { cell: SectorCell, generation: u32 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Pending { issued: bool },
    Staged,
    Active,
}

#[derive(Clone, Copy)]
struct Slot {
    cell: SectorCell,
    generation: u32,
    phase: Phase,
}

/// Bounded collider planner. Ready events only stage; activate and remove at [`Self::tick`].
pub struct SectorPlanner {
    policy: SectorPolicy,
    slots: Vec<Slot>,
    next_id: u32,
    planned: Vec<SectorCell>,
    last_safe: Vec<SectorCell>,
    commands: Vec<SectorCommand>,
    position: Option<Vec2>,
    teleport: bool,
    pub blocked: bool,
}

impl SectorPolicy {
    /// Use identical rounding for the index builder and the runtime.
    pub fn cell_at(&self, p: Vec2) -> Option<SectorCell> {
        Some(SectorCell {
            x: axis_index(p.x, self.origin.x, self.cell)?,
            z: axis_index(p.y, self.origin.y, self.cell)?,
        })
    }

    fn valid(self) -> bool {
        self.origin.is_finite()
            && self.cell.is_finite()
            && self.cell > 0.
            && self.footprint.is_finite()
            && self.footprint >= 0.
            && self.speed.is_finite()
            && self.speed >= 0.
            && self.latency.is_finite()
            && self.latency >= 0.
            && self.braking.is_finite()
            && self.braking >= 0.
            && self.max_cells > 0
            && self.max_pending > 0
    }

    fn command_cap(self) -> usize {
        self.max_cells
            .saturating_mul(4)
            .saturating_add(self.max_pending)
            .max(8)
    }
}

impl SectorPlanner {
    pub fn new(policy: SectorPolicy) -> Option<Self> {
        policy.valid().then_some(Self {
            policy,
            slots: Vec::new(),
            next_id: 1,
            planned: Vec::new(),
            last_safe: Vec::new(),
            commands: Vec::new(),
            position: None,
            teleport: false,
            blocked: false,
        })
    }

    pub fn policy(&self) -> SectorPolicy {
        self.policy
    }

    pub fn planned(&self) -> &[SectorCell] {
        &self.planned
    }

    pub fn last_safe(&self) -> &[SectorCell] {
        &self.last_safe
    }

    pub fn generation(&self, cell: SectorCell) -> u32 {
        self.slot(cell).map(|slot| slot.generation).unwrap_or(0)
    }

    pub fn active(&self, cell: SectorCell) -> bool {
        self.slot(cell)
            .is_some_and(|slot| slot.phase == Phase::Active)
    }

    /// Drop in-flight and staged work. Active last-safe colliders stay until a later tick.
    pub fn invalidate(&mut self) {
        let mut cancel = Vec::new();
        for slot in &self.slots {
            if matches!(slot.phase, Phase::Pending { issued: true } | Phase::Staged) {
                cancel.push((slot.cell, slot.generation));
            }
        }
        for (cell, generation) in cancel {
            self.push_command(SectorCommand::Cancel { cell, generation });
        }
        self.commands
            .retain(|command| !matches!(command, SectorCommand::Load { .. }));
        self.slots
            .retain(|slot| matches!(slot.phase, Phase::Active));
        self.planned.clear();
        self.blocked = true;
        self.teleport = false;
        self.sort_commands();
    }

    pub fn plan(&mut self, position: Vec2, velocity: Vec2, branches: &[Vec2]) -> bool {
        if !finite2(position)
            || !finite2(velocity)
            || branches.len() > self.policy.max_cells
            || branches.iter().any(|b| !finite2(*b))
        {
            self.blocked = true;
            return false;
        }
        let Some(horizon) = self.horizon(velocity, branches) else {
            self.blocked = true;
            return false;
        };
        let jump = self
            .position
            .is_some_and(|last| last.distance(position) > horizon + self.policy.cell);
        self.rebuild(position, velocity, branches, jump)
    }

    pub fn teleport(&mut self, position: Vec2) -> bool {
        if !finite2(position) {
            self.blocked = true;
            return false;
        }
        self.rebuild(position, Vec2::ZERO, &[], true)
    }

    /// Apply staged ready cells and release unused colliders. Call at a tick boundary.
    pub fn tick(&mut self) {
        let footprint = self
            .position
            .and_then(|p| self.footprint_cells(p))
            .unwrap_or_default();
        let mut activate = Vec::new();
        let mut discard = Vec::new();
        for slot in &self.slots {
            if slot.phase != Phase::Staged {
                continue;
            }
            if self.wanted(slot.cell)
                || footprint.contains(&slot.cell)
                || self.last_safe.contains(&slot.cell)
            {
                activate.push(slot.cell);
            } else {
                discard.push((slot.cell, slot.generation));
            }
        }
        activate.sort_unstable();
        for cell in activate {
            if let Some(slot) = self.slot_mut(cell) {
                slot.phase = Phase::Active;
                let generation = slot.generation;
                self.push_command(SectorCommand::Activate { cell, generation });
            }
        }
        discard.sort_unstable_by_key(|(cell, _)| *cell);
        for (cell, generation) in discard {
            self.drop_slot(cell);
            self.push_command(SectorCommand::Cancel { cell, generation });
        }
        if !footprint.is_empty() && footprint.iter().all(|&cell| self.active(cell)) {
            self.last_safe = footprint.clone();
        }
        let mut remove = Vec::new();
        for slot in &self.slots {
            if slot.phase == Phase::Active
                && !self.wanted(slot.cell)
                && !self.last_safe.contains(&slot.cell)
            {
                remove.push((slot.cell, slot.generation));
            }
        }
        remove.sort_unstable_by_key(|(cell, _)| *cell);
        for (cell, generation) in remove {
            self.drop_slot(cell);
            self.push_command(SectorCommand::Remove { cell, generation });
        }
        self.sort_commands();
        if let Some(position) = self.position {
            self.blocked = !self.covers_point(position);
            if self.teleport && self.covers_point(position) {
                self.teleport = false;
            }
        }
        self.bound_commands();
    }

    /// Stage a finished load. Activation waits for [`Self::tick`]. Unsolicited and stale events are ignored.
    pub fn ready(&mut self, cell: SectorCell, generation: u32, ok: bool) {
        let Some((current, phase)) = self.slot(cell).map(|slot| (slot.generation, slot.phase))
        else {
            return;
        };
        if current != generation {
            return;
        }
        match phase {
            Phase::Pending { issued: true } if ok => {
                if let Some(slot) = self.slot_mut(cell) {
                    slot.phase = Phase::Staged;
                }
            }
            Phase::Pending { issued: true } => {
                self.drop_slot(cell);
            }
            _ => {}
        }
    }

    pub fn next(&mut self) -> Option<SectorCommand> {
        if self.commands.is_empty() {
            self.enqueue_loads();
        }
        let command = self.commands.first().copied()?;
        self.commands.remove(0);
        if let SectorCommand::Load { cell, generation } = command {
            if let Some(slot) = self.slot_mut(cell) {
                if slot.generation == generation {
                    slot.phase = Phase::Pending { issued: true };
                }
            }
        }
        Some(command)
    }

    /// Entire swept footprint must already be active. Teleports check the destination only.
    pub fn allow(&self, from: Vec2, to: Vec2) -> bool {
        if !finite2(from) || !finite2(to) {
            return false;
        }
        if self.teleport {
            return self.allow_at(to);
        }
        self.covers_sweep(from, to)
    }

    pub fn allow_at(&self, position: Vec2) -> bool {
        finite2(position) && self.covers_point(position)
    }

    fn rebuild(
        &mut self,
        position: Vec2,
        velocity: Vec2,
        branches: &[Vec2],
        teleport: bool,
    ) -> bool {
        let Some(planned) = self.collect(position, velocity, branches, teleport) else {
            self.blocked = true;
            return false;
        };
        self.position = Some(position);
        self.teleport = teleport;
        self.planned = planned;
        if !self.sync_requests() {
            self.blocked = true;
            return false;
        }
        self.blocked = !self.covers_point(position);
        true
    }

    fn collect(
        &self,
        position: Vec2,
        velocity: Vec2,
        branches: &[Vec2],
        teleport: bool,
    ) -> Option<Vec<SectorCell>> {
        let mut cells = self.footprint_cells(position)?;
        if cells.len() > self.policy.max_cells {
            return None;
        }
        if !teleport {
            self.sweep_cells(position, velocity, &mut cells)?;
            for &branch in branches {
                self.sweep_cells(position, branch, &mut cells)?;
            }
        }
        cells.sort_unstable();
        cells.dedup();
        (cells.len() <= self.policy.max_cells).then_some(cells)
    }

    fn sweep_cells(
        &self,
        position: Vec2,
        velocity: Vec2,
        cells: &mut Vec<SectorCell>,
    ) -> Option<()> {
        let speed = velocity.length();
        if !speed.is_finite() {
            return None;
        }
        if speed <= 1e-6 {
            // Standing still still looks ahead at the policy cruise speed.
            return self.sweep_heading(position, Vec2::X, cells);
        }
        self.sweep_along(
            position,
            velocity / speed,
            self.policy.speed.max(speed),
            cells,
        )
    }

    fn sweep_heading(
        &self,
        position: Vec2,
        heading: Vec2,
        cells: &mut Vec<SectorCell>,
    ) -> Option<()> {
        if self.policy.speed <= 1e-6 && self.policy.latency <= 0. {
            return Some(());
        }
        let speed = self.policy.speed;
        self.sweep_along(position, heading, speed, cells)?;
        self.sweep_along(position, -heading, speed, cells)?;
        self.sweep_along(position, Vec2::Y, speed, cells)?;
        self.sweep_along(position, -Vec2::Y, speed, cells)
    }

    fn sweep_along(
        &self,
        position: Vec2,
        dir: Vec2,
        speed: f32,
        cells: &mut Vec<SectorCell>,
    ) -> Option<()> {
        let horizon = self.horizon(dir * speed, &[])?;
        if horizon <= 0. {
            return Some(());
        }
        let target = position + dir * horizon;
        if !finite2(target) {
            return None;
        }
        let span = (horizon / self.policy.cell).ceil();
        if !span.is_finite() || span > (self.policy.max_cells as f32) * 4. + 8. {
            return None;
        }
        let chunks = (span as usize).max(1);
        for i in 0..chunks {
            let a = position.lerp(target, i as f32 / chunks as f32);
            let b = position.lerp(target, (i + 1) as f32 / chunks as f32);
            if !finite2(a) || !finite2(b) {
                return None;
            }
            let extra = self.overlap_cells(
                a.min(b) - Vec2::splat(self.policy.footprint),
                a.max(b) + Vec2::splat(self.policy.footprint),
            )?;
            self.absorb(cells, extra)?;
        }
        Some(())
    }

    fn absorb(&self, cells: &mut Vec<SectorCell>, extra: Vec<SectorCell>) -> Option<()> {
        for cell in extra {
            if cells.contains(&cell) {
                continue;
            }
            if cells.len() >= self.policy.max_cells {
                return None;
            }
            cells.push(cell);
        }
        Some(())
    }

    fn horizon(&self, velocity: Vec2, branches: &[Vec2]) -> Option<f32> {
        let mut speed = self.policy.speed.max(velocity.length());
        for branch in branches {
            speed = speed.max(branch.length());
        }
        if !speed.is_finite() {
            return None;
        }
        let stop = if self.policy.braking > 0. {
            speed * speed / (2. * self.policy.braking)
        } else if speed > 0. {
            self.policy.max_cells as f32 * self.policy.cell
        } else {
            0.
        };
        let horizon = speed * self.policy.latency + stop + self.policy.footprint;
        horizon.is_finite().then_some(horizon)
    }

    fn footprint_cells(&self, position: Vec2) -> Option<Vec<SectorCell>> {
        self.overlap_cells(
            position - Vec2::splat(self.policy.footprint),
            position + Vec2::splat(self.policy.footprint),
        )
    }

    fn bounds(&self, lo: Vec2, hi: Vec2) -> Option<(SectorCell, SectorCell, usize)> {
        if !finite2(lo) || !finite2(hi) || lo.x > hi.x || lo.y > hi.y {
            return None;
        }
        let a = self.policy.cell_at(lo)?;
        let b = self.policy.cell_at(hi)?;
        let width = i64::from(b.x) - i64::from(a.x) + 1;
        let depth = i64::from(b.z) - i64::from(a.z) + 1;
        let count = usize::try_from(width.checked_mul(depth)?).ok()?;
        if count > 4096 || count > self.policy.max_cells.saturating_mul(8).max(64) {
            return None;
        }
        Some((a, b, count))
    }

    fn overlap_cells(&self, lo: Vec2, hi: Vec2) -> Option<Vec<SectorCell>> {
        let (SectorCell { x: x0, z: z0 }, SectorCell { x: x1, z: z1 }, count) =
            self.bounds(lo, hi)?;
        let mut cells = Vec::with_capacity(count);
        for z in z0..=z1 {
            for x in x0..=x1 {
                cells.push(SectorCell { x, z });
            }
        }
        Some(cells)
    }

    fn wanted(&self, cell: SectorCell) -> bool {
        self.planned.binary_search(&cell).is_ok()
    }

    fn covers_point(&self, position: Vec2) -> bool {
        self.covers_sweep(position, position)
    }

    fn covers_sweep(&self, from: Vec2, to: Vec2) -> bool {
        let lo = from.min(to) - Vec2::splat(self.policy.footprint);
        let hi = from.max(to) + Vec2::splat(self.policy.footprint);
        let Some((a, b, _)) = self.bounds(lo, hi) else {
            return false;
        };
        (a.z..=b.z).all(|z| (a.x..=b.x).all(|x| self.active(SectorCell { x, z })))
    }

    fn sync_requests(&mut self) -> bool {
        let planned = self.planned.clone();
        let mut cancel = Vec::new();
        for slot in &self.slots {
            if planned.binary_search(&slot.cell).is_err()
                && !self.last_safe.contains(&slot.cell)
                && !matches!(slot.phase, Phase::Active)
            {
                cancel.push((slot.cell, slot.generation, slot.phase));
            }
        }
        cancel.sort_unstable_by_key(|(cell, _, _)| *cell);
        for (cell, generation, phase) in cancel {
            if matches!(phase, Phase::Pending { issued: true } | Phase::Staged) {
                self.push_command(SectorCommand::Cancel { cell, generation });
            }
            self.drop_slot(cell);
        }
        self.commands.retain(|command| match command {
            SectorCommand::Load { cell, .. } => planned.binary_search(cell).is_ok(),
            _ => true,
        });
        // A newly requested cell can precede a resident one. Keep the
        // table sorted between lookups so a turn cannot allocate it twice.
        for cell in planned {
            if let Err(index) = self.slots.binary_search_by_key(&cell, |slot| slot.cell) {
                let Some(generation) = self.issue_id() else {
                    return false;
                };
                self.slots.insert(
                    index,
                    Slot {
                        cell,
                        generation,
                        phase: Phase::Pending { issued: false },
                    },
                );
            }
        }
        self.sort_commands();
        self.bound_commands()
    }

    fn enqueue_loads(&mut self) {
        if self
            .commands
            .iter()
            .any(|command| matches!(command, SectorCommand::Load { .. }))
        {
            return;
        }
        let pending = self
            .slots
            .iter()
            .filter(|slot| matches!(slot.phase, Phase::Pending { issued: true }))
            .count();
        let mut budget = self.policy.max_pending.saturating_sub(pending);
        let position = self.position.unwrap_or(self.policy.origin);
        let footprint = self.footprint_cells(position).unwrap_or_default();
        let mut order: Vec<_> = self
            .slots
            .iter()
            .filter(|slot| matches!(slot.phase, Phase::Pending { issued: false }))
            .map(|slot| slot.cell)
            .collect();
        order.sort_by(|a, b| {
            rank(*a, &footprint, &self.last_safe)
                .cmp(&rank(*b, &footprint, &self.last_safe))
                .then_with(|| {
                    cell_distance(*a, position, self.policy).total_cmp(&cell_distance(
                        *b,
                        position,
                        self.policy,
                    ))
                })
                .then(a.cmp(b))
        });
        for cell in order {
            if budget == 0 || self.commands.len() >= self.policy.command_cap() {
                break;
            }
            if let Some(slot) = self.slot(cell) {
                self.commands.push(SectorCommand::Load {
                    cell,
                    generation: slot.generation,
                });
                budget -= 1;
            }
        }
    }

    fn sort_commands(&mut self) {
        let mut activate = Vec::new();
        let mut remove = Vec::new();
        let mut cancel = Vec::new();
        let mut load = Vec::new();
        for command in self.commands.drain(..) {
            match command {
                SectorCommand::Activate { .. } => activate.push(command),
                SectorCommand::Remove { .. } => remove.push(command),
                SectorCommand::Cancel { .. } => cancel.push(command),
                SectorCommand::Load { .. } => load.push(command),
            }
        }
        activate.sort_by_key(command_cell);
        remove.sort_by_key(command_cell);
        cancel.sort_by_key(command_cell);
        activate.dedup();
        remove.dedup();
        cancel.dedup();
        load.dedup();
        self.commands = activate;
        self.commands.extend(remove);
        self.commands.extend(cancel);
        self.commands.extend(load);
    }

    fn push_command(&mut self, command: SectorCommand) {
        self.commands.push(command);
    }

    fn bound_commands(&mut self) -> bool {
        if self.commands.len() > self.policy.command_cap() {
            self.blocked = true;
            return false;
        }
        true
    }

    fn issue_id(&mut self) -> Option<u32> {
        let id = self.next_id;
        if id == 0 || id == u32::MAX {
            return None;
        }
        self.next_id = id + 1;
        Some(id)
    }

    fn slot(&self, cell: SectorCell) -> Option<&Slot> {
        self.slots
            .binary_search_by_key(&cell, |slot| slot.cell)
            .ok()
            .map(|i| &self.slots[i])
    }

    fn slot_mut(&mut self, cell: SectorCell) -> Option<&mut Slot> {
        self.slots
            .binary_search_by_key(&cell, |slot| slot.cell)
            .ok()
            .map(|i| &mut self.slots[i])
    }

    fn drop_slot(&mut self, cell: SectorCell) {
        if let Ok(i) = self.slots.binary_search_by_key(&cell, |slot| slot.cell) {
            self.slots.remove(i);
        }
    }
}

fn rank(cell: SectorCell, footprint: &[SectorCell], last_safe: &[SectorCell]) -> u8 {
    if footprint.contains(&cell) {
        0
    } else if last_safe.contains(&cell) {
        1
    } else {
        2
    }
}

fn cell_distance(cell: SectorCell, position: Vec2, policy: SectorPolicy) -> f32 {
    let centre = Vec2::new(
        policy.origin.x + (cell.x as f32 + 0.5) * policy.cell,
        policy.origin.y + (cell.z as f32 + 0.5) * policy.cell,
    );
    centre.distance_squared(position)
}

fn command_cell(command: &SectorCommand) -> SectorCell {
    match command {
        SectorCommand::Load { cell, .. }
        | SectorCommand::Cancel { cell, .. }
        | SectorCommand::Activate { cell, .. }
        | SectorCommand::Remove { cell, .. } => *cell,
    }
}

fn finite2(v: Vec2) -> bool {
    v.is_finite()
}

fn axis_index(value: f32, origin: f32, cell: f32) -> Option<i32> {
    let q = ((value - origin) as f64 / cell as f64).floor();
    if !q.is_finite() || q < i32::MIN as f64 || q > i32::MAX as f64 {
        None
    } else {
        Some(q as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> SectorPolicy {
        SectorPolicy {
            origin: Vec2::ZERO,
            cell: 8.,
            footprint: 0.4,
            speed: 3.,
            latency: 0.25,
            braking: 12.,
            max_cells: 24,
            max_pending: 4,
        }
    }

    fn planner() -> SectorPlanner {
        SectorPlanner::new(policy()).unwrap()
    }

    fn drain(planner: &mut SectorPlanner) -> Vec<SectorCommand> {
        let mut out = Vec::new();
        while let Some(command) = planner.next() {
            out.push(command);
        }
        out
    }

    fn loads(commands: &[SectorCommand]) -> Vec<SectorCell> {
        commands
            .iter()
            .filter_map(|command| match command {
                SectorCommand::Load { cell, .. } => Some(*cell),
                _ => None,
            })
            .collect()
    }

    fn finish_loads(planner: &mut SectorPlanner, commands: &[SectorCommand]) {
        for command in commands {
            if let SectorCommand::Load { cell, generation } = command {
                planner.ready(*cell, *generation, true);
            }
        }
    }

    fn install_ready(planner: &mut SectorPlanner) {
        loop {
            let commands = drain(planner);
            if loads(&commands).is_empty() {
                break;
            }
            finish_loads(planner, &commands);
            planner.tick();
        }
        let _ = drain(planner);
    }

    fn cell(x: i32, z: i32) -> SectorCell {
        SectorCell { x, z }
    }

    #[test]
    fn approaching_a_lower_corner_keeps_the_resident_generation() {
        let mut planner = planner();
        let home = cell(0, 0);
        assert!(planner.plan(Vec2::splat(4.), Vec2::ZERO, &[]));
        install_ready(&mut planner);
        let id = planner.generation(home);
        assert!(planner.active(home));
        assert!(planner.plan(Vec2::splat(0.1), Vec2::ZERO, &[]));
        assert_eq!(planner.slots.len(), 4);
        assert_eq!(planner.generation(home), id);
        assert!(planner.active(home));
        assert!(!loads(&drain(&mut planner)).contains(&home));
    }

    #[test]
    fn walking_requires_ready_support_before_crossing() {
        let mut planner = planner();
        let start = Vec2::new(4., 4.);
        assert!(planner.plan(start, Vec2::new(2., 0.), &[]));
        assert!(!planner.allow(start, start + Vec2::new(0.2, 0.)));
        let first = drain(&mut planner);
        assert!(!loads(&first).is_empty());
        finish_loads(&mut planner, &first);
        assert!(!planner.allow_at(start));
        planner.tick();
        assert!(planner.allow_at(start));
        install_ready(&mut planner);
        assert!(planner.allow(start, Vec2::new(4.3, 4.)));
        let seam = Vec2::new(7.8, 4.);
        assert!(planner.plan(seam, Vec2::new(2., 0.), &[]));
        assert!(!planner.allow(seam, Vec2::new(8.3, 4.)));
        install_ready(&mut planner);
        assert!(planner.allow(seam, Vec2::new(8.3, 4.)));
    }

    #[test]
    fn high_speed_crossing_requests_lookahead_cells() {
        let mut planner = SectorPlanner::new(SectorPolicy {
            speed: 40.,
            latency: 0.5,
            braking: 20.,
            max_cells: 32,
            max_pending: 8,
            ..policy()
        })
        .unwrap();
        let start = Vec2::new(4., 4.);
        assert!(planner.plan(start, Vec2::new(40., 0.), &[]));
        let requested = loads(&drain(&mut planner));
        assert!(requested.iter().any(|cell| cell.x >= 3));
        assert!(planner.planned().iter().any(|cell| cell.x >= 4));
        assert!(!planner.allow(start, Vec2::new(20., 4.)));
        let again = planner.planned().to_vec();
        assert!(planner.plan(start, Vec2::new(40., 0.), &[]));
        assert_eq!(planner.planned(), again.as_slice());
    }

    #[test]
    fn late_blocks_stage_until_tick_boundary() {
        let mut planner = planner();
        let home = Vec2::new(4., 4.);
        assert!(planner.plan(home, Vec2::ZERO, &[]));
        install_ready(&mut planner);
        assert!(planner.allow_at(home));
        let start = Vec2::new(7.7, 4.);
        assert!(planner.plan(start, Vec2::new(1.5, 0.), &[]));
        assert!(!planner.allow(start, Vec2::new(8.3, 4.)));
        let commands = drain(&mut planner);
        let next = cell(1, 0);
        let load = commands.iter().find_map(|command| match command {
            SectorCommand::Load { cell, generation } if *cell == next => Some((*cell, *generation)),
            _ => None,
        });
        let (cell, generation) = load.expect("late neighbour request");
        planner.ready(cell, generation, true);
        assert!(!planner.active(next));
        assert!(!planner.allow(start, Vec2::new(8.3, 4.)));
        planner.tick();
        assert!(planner.active(next));
        assert!(planner.allow(start, Vec2::new(8.3, 4.)));
    }

    #[test]
    fn invalid_geometry_and_overflow_fail_closed() {
        assert!(SectorPlanner::new(SectorPolicy {
            cell: 0.,
            ..policy()
        })
        .is_none());
        assert!(SectorPlanner::new(SectorPolicy {
            footprint: -1.,
            ..policy()
        })
        .is_none());
        assert!(SectorPlanner::new(SectorPolicy {
            origin: Vec2::splat(f32::NAN),
            ..policy()
        })
        .is_none());
        let mut planner = planner();
        assert!(!planner.plan(Vec2::splat(f32::NAN), Vec2::ZERO, &[]));
        assert!(!planner.plan(Vec2::ZERO, Vec2::splat(f32::INFINITY), &[]));
        assert!(!planner.plan(Vec2::new(1.0e20, 0.), Vec2::ZERO, &[]));
        assert!(!planner.plan(Vec2::new(4., 4.), Vec2::new(1.0e20, 0.), &[]));
        assert!(!planner.teleport(Vec2::new(f32::NAN, 1.)));
        assert!(!planner.allow(Vec2::splat(f32::NAN), Vec2::ZERO));
        assert!(!planner.allow_at(Vec2::splat(f32::INFINITY)));
        assert!(planner.blocked);
    }

    #[test]
    fn teleport_skips_intervening_cells_and_keeps_last_safe() {
        let mut planner = planner();
        let start = Vec2::new(4., 4.);
        assert!(planner.plan(start, Vec2::ZERO, &[]));
        install_ready(&mut planner);
        assert!(planner.allow_at(start));
        let safe = planner.last_safe().to_vec();
        let dest = Vec2::new(80., 4.);
        assert!(planner.teleport(dest));
        let requested = planner.planned();
        assert!(requested.iter().any(|cell| cell.x >= 9));
        assert!(!requested.iter().any(|cell| (1..=8).contains(&cell.x)));
        assert!(!planner.allow_at(dest));
        assert_eq!(planner.last_safe(), safe.as_slice());
        assert!(planner.active(safe[0]));
        loop {
            let commands = drain(&mut planner);
            if loads(&commands).is_empty() {
                break;
            }
            finish_loads(&mut planner, &commands);
            planner.tick();
        }
        assert!(planner.allow_at(dest));
        planner.tick();
        assert!(!planner.active(safe[0]));
        assert!(!planner.allow(start, dest));
    }

    #[test]
    fn stale_generation_and_reversal_keep_current_support() {
        let mut planner = planner();
        let start = Vec2::new(4., 4.);
        let home = cell(0, 0);
        assert!(planner.plan(start, Vec2::new(3., 0.), &[]));
        assert_eq!(planner.planned(), &[home]);
        let commands = drain(&mut planner);
        let SectorCommand::Load {
            cell: loaded,
            generation,
        } = commands[0]
        else {
            panic!("expected load");
        };
        planner.ready(loaded, generation, true);
        planner.ready(cell(9, 9), 1, true);
        planner.ready(loaded, generation.wrapping_add(7), true);
        planner.invalidate();
        planner.ready(loaded, generation, true);
        planner.tick();
        assert!(!planner.active(loaded));
        assert!(planner.plan(start, Vec2::new(3., 0.), &[]));
        let reload = drain(&mut planner);
        let next_id = reload
            .iter()
            .find_map(|command| match command {
                SectorCommand::Load {
                    cell: loaded_cell,
                    generation: id,
                } if *loaded_cell == loaded => Some(*id),
                _ => None,
            })
            .expect("reload");
        assert_ne!(next_id, generation);
        finish_loads(&mut planner, &reload);
        planner.tick();
        install_ready(&mut planner);
        assert!(planner.allow_at(start));
        assert!(planner.active(home));
        assert!(planner.plan(start, Vec2::new(-3., 0.), &[Vec2::new(0., 3.)]));
        assert_eq!(planner.planned(), &[home]);
        install_ready(&mut planner);
        assert!(planner.allow_at(start));
        assert!(planner.active(home));
        let west = Vec2::new(1.2, 4.);
        assert!(planner.plan(west, Vec2::new(-3., 0.), &[]));
        assert!(planner.planned().contains(&cell(-1, 0)));
        install_ready(&mut planner);
        assert!(planner.allow_at(west));
        let north = Vec2::new(4., 7.2);
        assert!(planner.plan(north, Vec2::new(0., 3.), &[Vec2::new(3., 0.)]));
        assert!(planner.planned().contains(&cell(0, 1)));
        install_ready(&mut planner);
        assert!(planner.allow_at(north));
    }

    #[test]
    fn small_footprint_keeps_corner_neighbours() {
        let mut planner = SectorPlanner::new(SectorPolicy {
            footprint: 0.05,
            speed: 12.,
            latency: 0.4,
            braking: 24.,
            max_cells: 32,
            max_pending: 8,
            ..policy()
        })
        .unwrap();
        let start = Vec2::new(7.92, 7.92);
        assert!(planner.plan(start, Vec2::new(12., 12.), &[]));
        assert!(planner.planned().contains(&cell(0, 0)));
        assert!(planner.planned().contains(&cell(1, 0)));
        assert!(planner.planned().contains(&cell(0, 1)));
        assert!(planner.planned().contains(&cell(1, 1)));
    }
}

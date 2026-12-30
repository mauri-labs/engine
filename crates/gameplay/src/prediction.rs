//! Speculative fixed-step simulation driven by ordered authoritative inputs.
use std::collections::VecDeque;

mod delay;
mod history;
pub mod intent;
mod pose;
pub use pose::{translate_xyz, PoseCorrection, PoseLayout};

/// Connects a game solver to the prediction history. A branch must own its
/// mutable solver state and take steps without publishing authority events.
pub trait Simulation: Sized {
    type Authority;
    type Input: Copy + Default + PartialEq + 'static;
    type Layout: PoseLayout;

    /// Restore a private branch from the latest committed authority state.
    fn fork(authority: &Self::Authority) -> Self;
    fn active_slots(&self) -> usize;
    fn is_finished(&self) -> bool;

    /// Run an ordered batch in the private branch. Batching lets adapters
    /// activate a solver context once, even when replaying several ticks.
    fn advance<'a>(&mut self, frames: impl IntoIterator<Item = &'a [Self::Input]>);

    /// Read visual poses in stable slot order.
    fn write_poses(&mut self, out: &mut [<Self::Layout as PoseLayout>::Pose]);

    /// Exact, independent solver state including all mutable caches. Returning
    /// None disables checkpoint reuse without affecting prediction.
    fn checkpoint(&mut self) -> Option<Self> {
        None
    }

    /// Exact PoseLayout::position at a completed tick without full pose extraction.
    fn branch_position(&self, _slot: usize) -> Option<[f32; 3]> {
        None
    }

    /// Optionally replay an independent interaction island. Called only for a
    /// changed suffix with a proven common base and a complete previous endpoint.
    /// Return true only if every affected interaction (including shared caches
    /// and global game state) was accounted for and the result is equivalent
    /// to full replay. On uncertainty return false without changing the solver.
    fn replay_island<'a>(
        &mut self,
        _previous: &Self,
        _frames: impl IntoIterator<Item = &'a [Self::Input]>,
        _changed_slots: &[usize],
    ) -> bool {
        false
    }

    /// Optional authoritative position for detecting discontinuities between
    /// draws. Supply the same world coordinates as PoseLayout::position.
    fn authority_position(_authority: &Self::Authority, _slot: usize) -> Option<[f32; 3]> {
        None
    }

    /// Combine a speculative preview with authoritative channels the preview
    /// cannot represent. The default treats a preview as a complete input.
    fn merge_preview(_confirmed: Self::Input, preview: Self::Input) -> Self::Input {
        preview
    }

    /// Predict a remote seat's stale input `ahead` ticks beyond committed
    /// authority (1-based). Called only when no fresh preview covers that seat
    /// and tick.
    fn project_remote(
        authority: &Self::Authority,
        local: usize,
        remote: usize,
        ahead: usize,
        input: Self::Input,
    ) -> Self::Input {
        let _ = (authority, local, remote, ahead);
        input
    }
}

struct RemotePreviews<I: Copy + PartialEq, const SLOTS: usize> {
    seats: [VecDeque<Option<I>>; SLOTS],
}

impl<I: Copy + PartialEq, const SLOTS: usize> RemotePreviews<I, SLOTS> {
    fn new() -> Self {
        Self {
            seats: std::array::from_fn(|_| VecDeque::new()),
        }
    }

    fn clear(&mut self) {
        for queue in &mut self.seats {
            queue.clear();
        }
    }

    fn truncate_seats(&mut self, count: usize) {
        for queue in &mut self.seats[count.min(SLOTS)..] {
            queue.clear();
        }
    }

    fn get(&self, seat: usize, offset: usize) -> Option<I> {
        self.seats.get(seat)?.get(offset).copied().flatten()
    }

    fn set(
        &mut self,
        seat: usize,
        offset: usize,
        duration: usize,
        input: I,
        max_pending: usize,
    ) -> Option<(usize, usize)> {
        if duration == 0 || offset >= max_pending || seat >= SLOTS {
            return None;
        }
        let end = offset.saturating_add(duration).min(max_pending);
        let queue = &mut self.seats[seat];
        let mut first_changed = end;
        for idx in offset..end {
            if queue.get(idx).copied().flatten() != Some(input) {
                first_changed = idx;
                break;
            }
        }
        if first_changed == end {
            return None;
        }
        if queue.len() < end {
            queue.resize_with(end, || None);
        }
        for idx in offset..end {
            queue[idx] = Some(input);
        }
        Some((first_changed, end))
    }

    fn expire_one(&mut self) {
        for queue in &mut self.seats {
            queue.pop_front();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_frame_with_authority<S: Simulation, const SLOTS: usize>(
    authority: &S::Authority,
    confirmed: &[S::Input; SLOTS],
    previews: &RemotePreviews<S::Input, SLOTS>,
    stale_remote: &mut [Option<S::Input>; SLOTS],
    count: usize,
    local: usize,
    local_input: S::Input,
    tick_idx: usize,
) -> [S::Input; SLOTS] {
    let mut frame = *confirmed;
    let ahead = tick_idx + 1;
    for remote in 0..count {
        if remote == local {
            frame[remote] = local_input;
        } else if let Some(hint) = previews.get(remote, tick_idx) {
            frame[remote] = S::merge_preview(confirmed[remote], hint);
        } else {
            let predicted = S::project_remote(authority, local, remote, ahead, confirmed[remote]);
            stale_remote[remote] = Some(predicted);
            frame[remote] = predicted;
        }
    }
    frame
}

fn build_frame_without_authority<S: Simulation, const SLOTS: usize>(
    confirmed: &[S::Input; SLOTS],
    previews: &RemotePreviews<S::Input, SLOTS>,
    stale_remote: &[Option<S::Input>; SLOTS],
    count: usize,
    local: usize,
    local_input: S::Input,
    tick_idx: usize,
) -> [S::Input; SLOTS] {
    let mut frame = *confirmed;
    for remote in 0..count {
        if remote == local {
            frame[remote] = local_input;
        } else if let Some(hint) = previews.get(remote, tick_idx) {
            frame[remote] = S::merge_preview(confirmed[remote], hint);
        } else if let Some(projected) = stale_remote[remote] {
            frame[remote] = projected;
        }
    }
    frame
}

type Pose<S> = <<S as Simulation>::Layout as PoseLayout>::Pose;

fn solver_positions<S: Simulation, const N: usize>(solver: &mut S, count: usize) -> [[f32; 3]; N] {
    let mut points = [[0.; 3]; N];
    for slot in 0..count {
        if let Some(point) = solver.branch_position(slot) {
            points[slot] = point;
        } else {
            let mut poses = [S::Layout::EMPTY; N];
            solver.write_poses(&mut poses[..count]);
            for (out, pose) in points.iter_mut().zip(&poses[..count]) {
                *out = S::Layout::position(pose);
            }
            break;
        }
    }
    points
}

/// Budgets of one client prediction session.
#[derive(Clone, Copy)]
pub struct Config {
    pub tick_seconds: f32,
    pub max_pending_ticks: usize,
    pub max_lead_ticks: usize,
    pub max_new_ticks_per_draw: usize,
    pub teleport_distance: f32,
    pub correction_seconds: f32,
}

// While the visible branch continues taking fresh local steps, restore a
// coherent authority snapshot independently. Coalesce newer invalidations
// until this bounded pass completes, then refresh from current authority.
struct Restore<S: Simulation> {
    solver: S,
    tick: u64,
    dirty: bool,
}

/// Retains a confirmed prefix in the caller's authority solver and keeps only
/// the speculative tail here. An ordered mismatching confirmation invalidates
/// the branch, so the next draw restores current authority and replays the
/// pending tail with updated remote input and the original local input.
pub struct BranchPrediction<S: Simulation, const SLOTS: usize> {
    config: Config,
    branch: Option<S>,
    history: history::History<S, SLOTS>,
    remaining: VecDeque<[S::Input; SLOTS]>,
    sequences: VecDeque<u64>,
    local_sequence: u64,
    applied_sequence: u64,
    replay_budget: usize,
    restore: Option<Restore<S>>,
    restore_frames: VecDeque<[S::Input; SLOTS]>,
    confirmed: [S::Input; SLOTS],
    roster: usize,
    invalid: bool,
    phase: f32,
    borrowed: bool,
    received: bool,
    positions: [Option<[f32; 3]>; SLOTS],
    confirmations: usize,
    smoothing: PoseCorrection<SLOTS>,
    remote_previews: RemotePreviews<S::Input, SLOTS>,
    stale_remote: [Option<S::Input>; SLOTS],
    local_slot: Option<usize>,
    input_delay: bool,
    delay: delay::DelayState<S::Input>,
    /// Number of branch invalidations handled.
    pub corrections: u32,
    /// Number of speculative ticks replayed after a restore.
    pub replayed: u32,
    /// Exact prefix steps skipped on cache hits.
    pub reused_ticks: u64,
    /// Number of complete suffixes solved by a certified interaction island.
    pub island_replays: u64,
    /// Number of replay slices that produced aligned visual guidance.
    pub guided_slices: u64,
}

impl<S: Simulation, const SLOTS: usize> BranchPrediction<S, SLOTS> {
    /// Create a session with fixed prediction and visual correction budgets.
    pub fn new(config: Config) -> Self {
        assert!(SLOTS > 0);
        assert!(config.tick_seconds.is_finite() && config.tick_seconds > 0.);
        assert!(config.max_new_ticks_per_draw > 0);
        assert!(config.max_lead_ticks <= config.max_pending_ticks);
        Self {
            config,
            branch: None,
            history: history::History::new(),
            remaining: VecDeque::new(),
            sequences: VecDeque::new(),
            local_sequence: 0,
            applied_sequence: 0,
            replay_budget: config.max_pending_ticks,
            restore: None,
            restore_frames: VecDeque::new(),
            confirmed: [S::Input::default(); SLOTS],
            roster: 0,
            invalid: false,
            phase: 0.,
            borrowed: false,
            received: false,
            positions: [None; SLOTS],
            confirmations: 0,
            smoothing: PoseCorrection::new(config.teleport_distance, config.correction_seconds),
            remote_previews: RemotePreviews::new(),
            stale_remote: [None; SLOTS],
            local_slot: None,
            input_delay: false,
            delay: delay::DelayState::new(),
            corrections: 0,
            replayed: 0,
            reused_ticks: 0,
            island_replays: 0,
            guided_slices: 0,
        }
    }

    /// Adapt visual lead to ordered local control-to-authority delay.
    ///
    /// Default sessions keep the previous confirm/project behaviour. The
    /// delayed solver still treats authority frames as canonical and corrects
    /// genuinely different inputs; it only retains an unconfirmed local suffix
    /// while the authority echo still repeats the previous local command.
    /// Learned lead is the extra delay beyond the caller's base, measured from
    /// those retained local transitions.
    pub fn with_input_delay(mut self) -> Self {
        self.input_delay = true;
        self
    }

    /// Cap visual catch-up toward the raw pose after collision replay.
    ///
    /// Default sessions keep the previous same-tick correction. The opt-in
    /// limit decays the residual before translating, preserves residual
    /// direction, and moves at most `units_per_second * dt` toward the raw
    /// pose. Jumps above `teleport_distance` still snap. `units_per_second`
    /// must be finite and greater than zero.
    pub fn with_correction_speed(mut self, units_per_second: f32) -> Self {
        assert!(units_per_second.is_finite() && units_per_second > 0.);
        self.smoothing = self.smoothing.with_correction_speed(units_per_second);
        self
    }

    /// Clear the visual residual for one slot so the next render uses the raw pose.
    pub fn snap_slot(&mut self, slot: usize) {
        self.smoothing.snap_slot(slot);
    }

    /// Pass active contact pairs to pose correction for rendering.
    pub fn set_contact_pairs(&mut self, pairs: &[(usize, usize)]) {
        self.smoothing.set_contact_pairs(pairs);
    }

    /// Record a bounded speculative input override for a remote seat starting
    /// at pending `offset` (0 is the first pending tick) for `duration` ticks.
    ///
    /// Usable before the first `project`. Rejects malformed ranges, the local
    /// seat, and mismatched local seat ownership. Invalidates the pending tail
    /// if any existing pending tick changes, retaining local inputs on replay.
    pub fn preview_remote(
        &mut self,
        local: usize,
        remote: usize,
        offset: usize,
        duration: usize,
        input: S::Input,
    ) -> bool {
        if duration == 0 || local >= SLOTS || remote >= SLOTS || local == remote {
            return false;
        }
        if self.roster != 0 && (local >= self.roster || remote >= self.roster) {
            return false;
        }
        if self.local_slot.is_some_and(|current| current != local) {
            return false;
        }
        if offset >= self.config.max_pending_ticks {
            return false;
        }
        self.local_slot = Some(local);
        if let Some((first_changed, end)) = self.remote_previews.set(
            remote,
            offset,
            duration,
            input,
            self.config.max_pending_ticks,
        ) {
            let affected_end = end.min(self.remaining.len());
            let merged = S::merge_preview(self.confirmed[remote], input);
            if self.branch().is_some()
                && (first_changed..affected_end).any(|idx| self.remaining[idx][remote] != merged)
            {
                self.invalid = true;
            }
        }
        true
    }

    fn note_local_slot(&mut self, slot: usize) {
        if self.local_slot.is_some_and(|prev| prev != slot) {
            self.clear_projection();
        }
        self.local_slot = Some(slot);
    }

    pub fn branch(&self) -> Option<&S> {
        self.branch
            .as_ref()
            .or_else(|| self.restore.as_ref().map(|pass| &pass.solver))
    }

    pub fn pending(&self) -> usize {
        self.remaining.len()
    }

    pub fn is_invalid(&self) -> bool {
        self.invalid
    }

    /// Cache exact completed states at batch boundaries at least stride ticks
    /// apart. Also sample positions for early, tick-aligned visual correction.
    pub fn with_checkpoints(mut self, stride: usize, capacity: usize) -> Self {
        self.configure_checkpoints(stride, capacity);
        self
    }

    /// Switch snapshot retention at runtime without resetting projection.
    /// Zero capacity retains only cheap aligned pose samples.
    pub fn configure_checkpoints(&mut self, stride: usize, capacity: usize) {
        assert!(stride > 0 || capacity == 0);
        self.history
            .configure(stride, capacity.min(self.config.max_pending_ticks));
    }

    /// Limit restored solver steps per projection, independently of new ticks.
    /// Until caught up, the visible solver continues taking new steps.
    pub fn with_replay_budget(mut self, ticks: usize) -> Self {
        assert!(ticks > 0);
        self.replay_budget = ticks;
        self
    }

    /// Remaining restore work. A teleport immediately shows the restored prefix.
    pub fn replay_backlog(&self) -> usize {
        self.restore_frames.len()
    }

    /// Stamp subsequent prediction ticks with a local command ID. Zero is
    /// reserved for initial state. Clear projection when ownership restarts.
    pub fn note_local_sequence(&mut self, slot: usize, seq: u64) -> bool {
        if slot >= SLOTS
            || (self.roster != 0 && slot >= self.roster)
            || self.local_slot.is_some_and(|owner| owner != slot)
            || seq == 0
            || seq < self.local_sequence
            || seq < self.applied_sequence
        {
            return false;
        }
        self.local_slot = Some(slot);
        self.local_sequence = seq;
        true
    }

    /// Confirm one ordered tick with cumulative, per-seat applied command IDs.
    /// Equal controls do not acknowledge a newer ID. A repeated ID consumes
    /// at most one held tick of that command. Reset on generation changes.
    pub fn confirm_sequenced(&mut self, inputs: &[S::Input], applied: &[u64]) -> bool {
        if inputs.is_empty()
            || inputs.len() > SLOTS
            || inputs.len() != applied.len()
            || (self.roster != 0 && self.roster != inputs.len())
        {
            return false;
        }
        let ack = self.local_slot.and_then(|slot| applied.get(slot)).copied();
        if ack.is_some_and(|seq| seq < self.applied_sequence) {
            return false;
        }
        self.confirm_frame(inputs, ack);
        true
    }

    fn pop_pending(&mut self) -> Option<[S::Input; SLOTS]> {
        self.sequences.pop_front();
        self.remaining.pop_front()
    }

    /// Call once for each ordered authority frame, after advancing the
    /// authority simulation with precisely those inputs.
    pub fn confirm(&mut self, inputs: &[S::Input]) {
        self.confirm_frame(inputs, None);
    }

    fn confirm_frame(&mut self, inputs: &[S::Input], ack: Option<u64>) {
        let count = inputs.len();
        if !(1..=SLOTS).contains(&count) {
            return;
        }
        if self.roster != 0 && self.roster != count {
            self.history.diverge();
            self.invalid = true;
            return;
        }

        self.history.confirm();
        self.roster = count;
        self.confirmed = [S::Input::default(); SLOTS];
        self.confirmed[..count].copy_from_slice(inputs);
        self.received = true;
        self.confirmations = self.confirmations.saturating_add(1);
        self.remote_previews.truncate_seats(count);
        if self.local_slot.is_some_and(|slot| slot >= count) {
            self.remote_previews.clear();
            self.local_slot = None;
        }
        self.remote_previews.expire_one();
        self.stale_remote = [None; SLOTS];

        if let Some(ack) = ack {
            self.applied_sequence = ack;
            self.local_sequence = self.local_sequence.max(ack);
            // A later command supersedes any skipped commands. Rebuild from
            // authority if the speculative and canonical timelines differ.
            while self.sequences.front().is_some_and(|&seq| seq < ack) {
                self.pop_pending();
                self.history.diverge();
                self.invalid = true;
            }
            if self.sequences.front().is_some_and(|&seq| seq > ack) {
                self.history.diverge();
                self.invalid = true;
                return;
            }
        } else if self.input_delay {
            self.confirm_delayed(inputs, count);
            return;
        }

        if self.branch().is_some()
            && !self
                .pop_pending()
                .is_some_and(|frame| frame[..count] == *inputs)
        {
            self.history.diverge();
            self.invalid = true;
        }
    }

    fn confirm_delayed(&mut self, inputs: &[S::Input], count: usize) {
        let local = self
            .delay
            .local_slot(count)
            .map(|slot| (slot, inputs[slot]));

        if self.branch().is_none() {
            if let Some((_, confirmed_local)) = local {
                self.delay
                    .observe_confirm(confirmed_local, true, None, self.config.max_lead_ticks);
            }
            return;
        }

        let pending = self.remaining.len();
        if let Some((slot, confirmed_local)) = local {
            if let Some(front) = self.remaining.front() {
                if self.delay.should_retain_stale(confirmed_local, front[slot]) {
                    if self.delay.retain_stale(pending, self.config.max_lead_ticks) {
                        self.delay.observe_confirm(
                            confirmed_local,
                            false,
                            None,
                            self.config.max_lead_ticks,
                        );
                        self.history.diverge();
                        self.invalid = true;
                        return;
                    }
                    self.delay.give_up();
                }
            }
        }

        let local_matched = local.is_some_and(|(slot, confirmed_local)| {
            self.remaining
                .front()
                .is_some_and(|front| front[slot] == confirmed_local)
        });
        let early_delay = local.and_then(|(slot, confirmed_local)| {
            if local_matched {
                None
            } else {
                self.remaining
                    .iter()
                    .position(|frame| frame[slot] == confirmed_local)
                    .map(|index| pending.saturating_sub(index))
            }
        });

        let matched = self
            .pop_pending()
            .is_some_and(|frame| frame[..count] == *inputs);
        if !matched {
            self.history.diverge();
            self.invalid = true;
        }
        if let Some((_, confirmed_local)) = local {
            self.delay.observe_confirm(
                confirmed_local,
                local_matched,
                early_delay,
                self.config.max_lead_ticks,
            );
        }
    }

    /// Mark an existing branch stale without consuming an authority frame.
    pub fn invalidate(&mut self) {
        self.history.reset();
        self.smoothing.clear_guides();
        self.invalid |= self.branch().is_some();
        self.restore = None;
        self.restore_frames.clear();
    }

    /// Suspend projection, retaining the latest confirmation and counters.
    pub fn clear_projection(&mut self) {
        self.history.reset();
        self.branch = None;
        self.remaining.clear();
        self.sequences.clear();
        self.local_sequence = 0;
        self.applied_sequence = 0;
        self.restore = None;
        self.restore_frames.clear();
        self.roster = 0;
        self.invalid = false;
        self.phase = 0.;
        self.borrowed = false;
        self.smoothing.clear();
        self.positions = [None; SLOTS];
        self.confirmations = 0;
        self.remote_previews.clear();
        self.stale_remote = [None; SLOTS];
        self.local_slot = None;
        if self.input_delay {
            self.delay.reset();
        }
    }

    /// Borrow a single future draw tick for a low-latency local input event.
    ///
    /// Rejects an invalid or already borrowed session, a missing or mismatched
    /// live branch, and a local seat that does not match the recorded owner.
    /// A rejected call leaves the branch unchanged.
    pub fn advance_immediate(&mut self, slot: usize, input: S::Input) -> Option<usize> {
        if self.invalid || self.borrowed || self.restore.is_some() {
            return None;
        }
        let at_cap = self.remaining.len() >= self.config.max_pending_ticks;
        if at_cap && (!self.input_delay || self.remaining.is_empty()) {
            return None;
        }
        let count = {
            let branch = self.branch.as_ref()?;
            let count = branch.active_slots();
            if branch.is_finished() || count != self.roster || slot >= count {
                return None;
            }
            count
        };
        if self.local_slot.is_some_and(|current| current != slot) {
            return None;
        }
        self.note_local_slot(slot);
        if self.invalid {
            return None;
        }
        let pending = self.remaining.len();
        let tick_idx = if at_cap { pending - 1 } else { pending };
        let frame = build_frame_without_authority::<S, SLOTS>(
            &self.confirmed,
            &self.remote_previews,
            &self.stale_remote,
            count,
            slot,
            input,
            tick_idx,
        );
        let branch = self.branch.as_mut()?;
        branch.advance([&frame[..count]]);
        self.history.visible += 1;
        self.history.sample(
            branch,
            count,
            self.config.max_pending_ticks,
            &mut self.smoothing,
        );
        if at_cap {
            self.history.diverge();
            *self.sequences.back_mut().expect("pending sequence") = self.local_sequence;
            *self.remaining.back_mut().expect("pending queue is at cap") = frame;
            self.invalid = true;
        } else {
            self.remaining.push_back(frame);
            self.sequences.push_back(self.local_sequence);
        }
        self.borrowed = true;
        if self.input_delay {
            self.delay.note_slot(slot);
        }
        Some(self.remaining.len())
    }

    // Compare authority to authority. Comparing a predicted pose against the
    // latest committed one would treat normal lead at speed as a teleport.
    fn sample_authority(&mut self, authority: &S::Authority, count: usize) {
        let ticks = std::mem::take(&mut self.confirmations).max(1);
        let threshold = self.config.teleport_distance * ticks as f32;
        let mut jumped = false;
        for slot in 0..count {
            let next = S::authority_position(authority, slot);
            if let (Some(prev), Some(now)) = (self.positions[slot], next) {
                let distance_sq = (0..3).map(|i| (now[i] - prev[i]).powi(2)).sum::<f32>();
                if distance_sq > threshold * threshold {
                    self.smoothing.snap_slot(slot);
                    jumped = true;
                }
            }
            self.positions[slot] = next;
        }
        if jumped && self.branch().is_some() {
            self.invalidate();
            // A stale visual solver is unsafe after recovery. Expose the
            // restored prefix immediately while retaining all local inputs.
            self.branch = None;
            if !self.remaining.is_empty() {
                self.corrections += 1;
            }
        }
    }

    /// Restore and replay when required, then extend the live branch up to
    /// the configured budgets. The caller supplies the current committed state
    /// and its active slot count. A zero lead suspends projection.
    pub fn project(
        &mut self,
        authority: &S::Authority,
        count: usize,
        slot: usize,
        input: S::Input,
        dt: f32,
        lead: usize,
    ) -> Option<usize> {
        if lead == 0 {
            self.clear_projection();
            return None;
        }
        if !(1..=SLOTS).contains(&count) || slot >= count {
            return None;
        }
        if self.roster != 0 && self.roster != count {
            self.clear_projection();
        }
        self.note_local_slot(slot);
        self.roster = count;
        self.sample_authority(authority, count);
        self.remote_previews.truncate_seats(count);
        if self.input_delay {
            self.delay.note_slot(slot);
            self.delay.note_base(lead);
        }
        let pending = self.remaining.len();
        self.remaining
            .reserve(self.config.max_pending_ticks - pending);

        let lead = if self.input_delay {
            self.delay.effective_lead(lead, self.config.max_lead_ticks)
        } else {
            lead
        };

        // Shed temporary lead as delivery recovers. Continue responding at
        // full speed to a fresh local input.
        let steady = self
            .remaining
            .back()
            .is_some_and(|frame| frame[slot] == input);
        let received = std::mem::take(&mut self.received);
        let awaiting_ack = self
            .sequences
            .front()
            .is_some_and(|&seq| seq > self.applied_sequence);
        let rate = if received && steady && pending > lead && !awaiting_ack {
            0.92
        } else {
            1.
        };
        // Each slice must retire at least one queued step, even when a slow
        // draw would otherwise enqueue an entire slice of new work.
        let mut budget = self.config.max_new_ticks_per_draw;
        if self.replay_backlog() > self.replay_budget
            || (self.invalid && pending > self.replay_budget)
        {
            budget = budget.min(self.replay_budget - 1);
        }
        self.phase += rate * (dt / self.config.tick_seconds).clamp(0., budget as f32);
        let elapsed = (self.phase + 0.0001).floor() as usize;
        self.phase = (self.phase - elapsed as f32).max(0.);
        let debit = usize::from(self.borrowed && elapsed > 0);
        if debit != 0 {
            self.borrowed = false;
        }
        let desired = (pending + elapsed - debit)
            .max(lead.min(self.config.max_lead_ticks).min(pending + budget))
            .min(self.config.max_pending_ticks);

        if self.invalid {
            self.invalid = false;
            if pending == 0 {
                self.restore = None;
                self.restore_frames.clear();
                self.branch = None;
                self.history.reset();
                self.smoothing.clear_guides();
                self.corrections += 1;
            } else if let Some(restore) = &mut self.restore {
                restore.dirty = true;
            } else {
                self.stale_remote = [None; SLOTS];
                let mut common = pending;
                let mut changed = [false; SLOTS];
                for (idx, frame) in self.remaining.iter_mut().enumerate() {
                    let next = build_frame_with_authority::<S, SLOTS>(
                        authority,
                        &self.confirmed,
                        &self.remote_previews,
                        &mut self.stale_remote,
                        count,
                        slot,
                        frame[slot],
                        idx,
                    );
                    for i in 0..count {
                        if frame[i] != next[i] {
                            common = common.min(idx);
                            changed[i] = true;
                        }
                    }
                    *frame = next;
                }
                let (skip, mut solver) = self
                    .history
                    .take_prefix(common)
                    .unwrap_or_else(|| (0, S::fork(authority)));
                self.reused_ticks += skip as u64;
                self.restore_frames
                    .extend(self.remaining.iter().skip(skip).copied());
                let mut tick = self.history.committed + skip as u64;
                if self.history.aligned
                    && common < pending
                    && self.restore_frames.len() <= self.replay_budget
                {
                    if let Some(previous) = self.branch.as_ref() {
                        let mut slots = [0; SLOTS];
                        let mut n = 0;
                        for (slot, affected) in changed.iter().enumerate().take(count) {
                            if *affected {
                                slots[n] = slot;
                                n += 1;
                            }
                        }
                        if solver.replay_island(
                            previous,
                            self.restore_frames.iter().map(|f| &f[..count]),
                            &slots[..n],
                        ) {
                            self.island_replays += 1;
                            self.replayed += self.restore_frames.len() as u32;
                            tick += self.restore_frames.len() as u64;
                            self.restore_frames.clear();
                        }
                    }
                }
                self.restore = Some(Restore {
                    solver,
                    tick,
                    dirty: false,
                });
            }
        }
        if let Some(restore) = &mut self.restore {
            let steps = self.restore_frames.len().min(self.replay_budget);
            if steps > 0 {
                restore.solver.advance(
                    self.restore_frames
                        .iter()
                        .take(steps)
                        .map(|frame| &frame[..count]),
                );
                restore.tick += steps as u64;
            }
            self.restore_frames.drain(..steps);
            self.replayed += steps as u32;
            if self.restore_frames.is_empty() {
                let mut restore = self.restore.take().unwrap();
                if let Some(branch) = self.branch.as_mut() {
                    let old = solver_positions::<S, SLOTS>(branch, count);
                    let corrected = solver_positions::<S, SLOTS>(&mut restore.solver, count);
                    self.smoothing.correct_positions(
                        old.into_iter().take(count),
                        corrected.into_iter().take(count),
                    );
                    self.corrections += 1;
                }
                self.history.visible = restore.tick;
                self.history.aligned = !restore.dirty;
                self.history.sample(
                    &restore.solver,
                    count,
                    self.config.max_pending_ticks,
                    &mut self.smoothing,
                );
                self.branch = Some(restore.solver);
                self.invalid = restore.dirty;
            } else if self.branch.is_some() && !restore.dirty {
                if self
                    .history
                    .guide(&restore.solver, restore.tick, count, &mut self.smoothing)
                {
                    self.guided_slices += 1;
                }
                self.history.checkpoint(&mut restore.solver, restore.tick);
            }
        }
        if self.branch.is_none() && self.restore.is_none() {
            self.branch = Some(S::fork(authority));
            self.history.visible = self.history.committed;
            self.history.aligned = true;
        }

        let added = desired - pending;
        if added == 0 {
            return None;
        }
        for offset in 0..added {
            let idx = pending + offset;
            let frame = build_frame_with_authority::<S, SLOTS>(
                authority,
                &self.confirmed,
                &self.remote_previews,
                &mut self.stale_remote,
                count,
                slot,
                input,
                idx,
            );
            self.remaining.push_back(frame);
            self.sequences.push_back(self.local_sequence);
        }
        if self.restore.is_some() {
            self.restore_frames
                .extend(self.remaining.iter().skip(pending).copied());
        }
        let branch = self.branch.as_mut()?;
        branch.advance(
            self.remaining
                .iter()
                .skip(pending)
                .map(|frame| &frame[..count]),
        );
        self.history.visible += added as u64;
        self.history.sample(
            branch,
            count,
            self.config.max_pending_ticks,
            &mut self.smoothing,
        );
        if self.restore.is_none() && self.history.aligned {
            self.history.checkpoint(branch, self.history.visible);
        }
        Some(desired)
    }

    /// Write speculative poses and apply the current visual residual in place.
    pub fn render(&mut self, poses: &mut [Pose<S>], dt: f32) {
        self.render_with_authority(poses, dt, |_, _| {});
    }

    /// Fill the visible predicted prefix (including a sliced restore) and
    /// request only missing poses from authority. The callback gets the
    /// first uncovered slot and the nonempty remainder of the output.
    pub fn render_with_authority(
        &mut self,
        poses: &mut [Pose<S>],
        dt: f32,
        authority: impl FnOnce(usize, &mut [Pose<S>]),
    ) {
        let visible = self
            .branch
            .as_mut()
            .or_else(|| self.restore.as_mut().map(|pass| &mut pass.solver));
        let count = if let Some(branch) = visible {
            let count = poses.len().min(branch.active_slots()).min(SLOTS);
            branch.write_poses(&mut poses[..count]);
            self.smoothing.apply::<S::Layout>(&mut poses[..count], dt);
            count
        } else {
            0
        };
        if count < poses.len() {
            authority(count, &mut poses[count..]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct DummyLayout;

    impl PoseLayout for DummyLayout {
        type Pose = [f32; 3];
        const EMPTY: Self::Pose = [0.; 3];

        fn position(pose: &Self::Pose) -> [f32; 3] {
            *pose
        }

        fn translate(pose: &mut Self::Pose, offset: [f32; 3]) {
            translate_xyz(pose, offset);
        }
    }

    struct DefaultSim {
        active: usize,
        batches: Vec<Vec<Vec<i32>>>,
    }

    impl Simulation for DefaultSim {
        type Authority = ();
        type Input = i32;
        type Layout = DummyLayout;

        fn fork(_authority: &Self::Authority) -> Self {
            Self {
                active: 2,
                batches: Vec::new(),
            }
        }

        fn active_slots(&self) -> usize {
            self.active
        }

        fn is_finished(&self) -> bool {
            false
        }

        fn advance<'a>(&mut self, frames: impl IntoIterator<Item = &'a [Self::Input]>) {
            self.batches
                .push(frames.into_iter().map(|frame| frame.to_vec()).collect());
        }

        fn write_poses(&mut self, out: &mut [[f32; 3]]) {
            for pose in out {
                *pose = [0.; 3];
            }
        }
    }

    struct TestAuth {
        base: i32,
        hook_calls: RefCell<Vec<(usize, usize, usize, i32)>>,
    }

    impl TestAuth {
        fn new(base: i32) -> Self {
            Self {
                base,
                hook_calls: RefCell::new(Vec::new()),
            }
        }

        fn take_calls(&self) -> Vec<(usize, usize, usize, i32)> {
            self.hook_calls.borrow_mut().drain(..).collect()
        }
    }

    struct HookSim {
        active: usize,
        x: f32,
        batches: Vec<Vec<Vec<i32>>>,
    }

    impl Simulation for HookSim {
        type Authority = TestAuth;
        type Input = i32;
        type Layout = DummyLayout;

        fn fork(authority: &Self::Authority) -> Self {
            Self {
                active: 2,
                x: authority.base as f32,
                batches: Vec::new(),
            }
        }

        fn active_slots(&self) -> usize {
            self.active
        }

        fn is_finished(&self) -> bool {
            false
        }

        fn advance<'a>(&mut self, frames: impl IntoIterator<Item = &'a [Self::Input]>) {
            self.batches
                .push(frames.into_iter().map(|frame| frame.to_vec()).collect());
        }

        fn write_poses(&mut self, out: &mut [[f32; 3]]) {
            for pose in out {
                *pose = [self.x, 0., 0.];
            }
        }

        fn authority_position(authority: &TestAuth, slot: usize) -> Option<[f32; 3]> {
            (slot == 1).then_some([authority.base as f32, 0., 0.])
        }

        fn merge_preview(confirmed: i32, preview: i32) -> i32 {
            (confirmed & !0xff) | (preview & 0xff)
        }

        fn project_remote(
            authority: &Self::Authority,
            local: usize,
            remote: usize,
            ahead: usize,
            input: Self::Input,
        ) -> Self::Input {
            authority
                .hook_calls
                .borrow_mut()
                .push((local, remote, ahead, input));
            authority.base + input + ahead as i32 * 10
        }
    }

    fn test_config() -> Config {
        Config {
            tick_seconds: 1. / 60.,
            max_pending_ticks: 6,
            max_lead_ticks: 6,
            max_new_ticks_per_draw: 6,
            teleport_distance: 4.,
            correction_seconds: 0.1,
        }
    }

    #[test]
    fn lazy_authority_only_fills_unprojected_slots() {
        let mut pred = BranchPrediction::<DefaultSim, 2>::new(test_config());
        let mut poses = [[0.; 3]; 3];
        pred.render_with_authority(&mut poses, 0., |start, rest| {
            assert_eq!(start, 0);
            rest.fill([1.; 3]);
        });
        assert_eq!(poses, [[1.; 3]; 3]);
        pred.project(&(), 2, 0, 1, 0., 1);
        pred.render_with_authority(&mut poses[..2], 0., |_, _| panic!("covered"));
        pred.render_with_authority(&mut poses, 0., |start, rest| {
            assert_eq!(start, 2);
            rest.fill([2.; 3]);
        });
        assert_eq!(poses, [[0.; 3], [0.; 3], [2.; 3]]);
    }

    #[test]
    fn preview_merges_only_speculative_channels_on_every_path() {
        let auth = TestAuth::new(0);
        let mut pred = BranchPrediction::<HookSim, 2>::new(test_config());
        pred.confirm(&[1, 0x301]);
        pred.preview_remote(0, 1, 0, 4, 0x902);
        pred.project(&auth, 2, 0, 1, 0., 1);
        assert_eq!(pred.remaining[0], [1, 0x302]);
        pred.advance_immediate(0, 2);
        assert_eq!(pred.remaining[1], [2, 0x302]);
        pred.preview_remote(0, 1, 0, 4, 0x702);
        assert!(!pred.is_invalid());
        pred.confirm(&[1, 0x501]);
        pred.project(&auth, 2, 0, 3, 0., 1);
        assert_eq!(pred.remaining[0], [2, 0x502]);
    }

    #[test]
    fn sequenced_ack_keeps_identical_future_controls_and_skips_superseded_ids() {
        let mut pred = BranchPrediction::<DefaultSim, 2>::new(test_config()).with_input_delay();
        assert!(pred.note_local_sequence(1, 10));
        assert!(!pred.note_local_sequence(0, 11));
        pred.project(&(), 2, 1, 7, 0., 2);
        assert!(pred.note_local_sequence(1, 11));
        pred.project(&(), 2, 1, 7, 0., 4);
        assert!(pred.note_local_sequence(1, 12));
        pred.project(&(), 2, 1, 8, 0., 6);
        assert!(!pred.confirm_sequenced(&[0, 7], &[10]));
        for _ in 0..6 {
            assert!(pred.confirm_sequenced(&[0, 7], &[99, 9]));
            assert_eq!(pred.pending(), 6);
        }
        for expected in [5, 4, 4, 4] {
            assert!(pred.confirm_sequenced(&[0, 7], &[99, 10]));
            assert_eq!(pred.pending(), expected);
        }
        assert!(!pred.confirm_sequenced(&[0, 7], &[99, 9]));
        assert!(pred.confirm_sequenced(&[0, 8], &[99, 12]));
        assert_eq!(pred.pending(), 1);
        pred.project(&(), 2, 1, 8, 0., 1);
        assert_eq!(pred.branch().unwrap().batches, vec![vec![vec![0, 8]]]);
        pred.clear_projection();
        assert!(pred.note_local_sequence(1, 1));
        assert!(pred.confirm_sequenced(&[0, 0], &[0, 0]));
    }

    #[test]
    fn batched_motion_below_per_tick_limit_does_not_trigger_teleport() {
        let mut pred = BranchPrediction::<HookSim, 2>::new(test_config()).with_replay_budget(2);
        pred.project(&TestAuth::new(0), 2, 0, 7, 0., 6);
        for _ in 0..3 {
            let frame = pred.remaining[0];
            pred.confirm(&frame);
        }
        pred.project(&TestAuth::new(9), 2, 0, 7, 0., 6);
        assert_eq!(pred.corrections, 0);
        assert_eq!(pred.replayed, 0);
    }

    #[test]
    fn recovery_replaces_stale_render_during_sliced_restore_and_keeps_commands() {
        let mut pred = BranchPrediction::<HookSim, 2>::new(test_config()).with_replay_budget(2);
        let auth = TestAuth::new(0);
        pred.note_local_sequence(0, 1);
        pred.project(&auth, 2, 0, 7, 0., 6);
        pred.invalidate();
        pred.project(&auth, 2, 0, 7, 0., 6);
        assert_eq!(pred.replay_backlog(), 4);
        pred.confirm_sequenced(&[0, 2], &[0, 1]);
        let recovered = TestAuth::new(9);
        let before = pred.replayed;
        pred.project(&recovered, 2, 0, 7, 0., 6);
        let mut poses = [[0.; 3]; 2];
        pred.render_with_authority(&mut poses, 1. / 60., |_, _| panic!("restoring"));
        assert_eq!(poses[1][0], 9.);
        assert_eq!(pred.branch().unwrap().x, 9.);
        assert_eq!(pred.corrections, 1);
        assert_eq!(pred.replayed - before, 2);
        assert_eq!(pred.pending(), 6);
        for _ in 0..2 {
            pred.project(&recovered, 2, 0, 7, 0., 6);
        }
        assert_eq!(pred.replay_backlog(), 0);
        assert_eq!(pred.corrections, 1);
        assert_eq!(
            pred.branch()
                .unwrap()
                .batches
                .iter()
                .flatten()
                .filter(|f| f[0] == 7)
                .count(),
            6
        );
    }

    #[test]
    fn delayed_sequence_and_changing_remote_do_not_starve_local_acceleration() {
        for delay in [12, 24] {
            let config = Config {
                max_pending_ticks: 36,
                max_lead_ticks: 32,
                max_new_ticks_per_draw: 4,
                ..test_config()
            };
            let mut pred = BranchPrediction::<DefaultSim, 2>::new(config).with_replay_budget(8);
            assert!(pred.note_local_sequence(0, 1));
            for tick in 0..delay {
                assert!(pred.confirm_sequenced(&[0, tick], &[0, tick as u64]));
                let before = pred.replayed;
                pred.project(&(), 2, 0, 1, config.tick_seconds, 1);
                assert!(pred.replayed - before <= 8);
                let acceleration: i32 = pred
                    .branch()
                    .unwrap()
                    .batches
                    .iter()
                    .flatten()
                    .map(|frame| frame[0])
                    .sum();
                assert_eq!(
                    acceleration,
                    tick + 1,
                    "stalled at tick {tick} under delay {delay}"
                );
            }
            for _ in 0..12 {
                let before = pred.replayed;
                pred.project(&(), 2, 0, 1, 0., 1);
                assert!(pred.replayed - before <= 8);
            }
            assert_eq!(pred.replay_backlog(), 0);
            assert!(!pred.is_invalid());
            let solved: Vec<_> = pred
                .branch()
                .unwrap()
                .batches
                .iter()
                .flatten()
                .cloned()
                .collect();
            assert_eq!(solved, vec![[1, delay - 1]; delay as usize]);
        }
    }

    #[test]
    fn replay_slices_resume_across_matching_confirm_and_restart_on_divergence() {
        let mut pred = BranchPrediction::<DefaultSim, 2>::new(test_config()).with_replay_budget(2);
        pred.project(&(), 2, 0, 1, 0., 3);
        pred.project(&(), 2, 0, 2, 0., 6);
        pred.invalidate();
        pred.project(&(), 2, 0, 3, 0., 6);
        assert_eq!((pred.replayed, pred.replay_backlog()), (2, 4));
        assert_eq!(pred.advance_immediate(0, 9), None);
        pred.confirm(&[1, 0]);
        pred.preview_remote(0, 1, 4, 1, 4);
        assert!(pred.is_invalid());
        pred.project(&(), 2, 0, 3, 0., 6);
        assert_eq!((pred.replayed, pred.replay_backlog()), (4, 3));
        pred.confirm(&[1, 5]);
        assert!(pred.is_invalid());
        for (replayed, backlog) in [(6, 1), (7, 0), (9, 3), (11, 1), (12, 0)] {
            pred.project(&(), 2, 0, 3, 0., 5);
            assert_eq!((pred.replayed, pred.replay_backlog()), (replayed, backlog));
        }
        let solved: Vec<_> = pred
            .branch()
            .unwrap()
            .batches
            .iter()
            .flatten()
            .cloned()
            .collect();
        assert_eq!(solved, [[1, 5], [2, 5], [2, 5], [2, 4], [3, 5]]);
    }

    #[test]
    fn default_project_remote_preserves_batching_and_input() {
        let mut pred = BranchPrediction::<DefaultSim, 2>::new(test_config());
        pred.confirm(&[1, 10]);
        assert_eq!(pred.project(&(), 2, 0, 2, 0., 3), Some(3));
        assert_eq!(
            pred.branch().unwrap().batches,
            vec![vec![vec![2, 10], vec![2, 10], vec![2, 10]]]
        );

        pred.invalidate();
        assert_eq!(pred.project(&(), 2, 0, 2, 0., 3), None);
        assert_eq!(pred.corrections, 1);
        assert_eq!(pred.replayed, 3);
        assert_eq!(
            pred.branch().unwrap().batches,
            vec![vec![vec![2, 10], vec![2, 10], vec![2, 10]]]
        );

        pred.confirm(&[2, 10]);
        assert!(!pred.is_invalid());
        assert_eq!(pred.advance_immediate(0, 4), Some(3));
        assert_eq!(
            pred.branch().unwrap().batches.last(),
            Some(&vec![vec![4, 10]])
        );
        assert!(!pred.is_invalid());
    }

    #[test]
    fn preview_remote_guards_malformed_and_own_seat() {
        let mut pred = BranchPrediction::<DefaultSim, 4>::new(test_config());
        assert!(!pred.preview_remote(0, 1, 0, 0, 5));
        assert!(!pred.preview_remote(1, 1, 0, 1, 5));
        assert!(!pred.preview_remote(4, 1, 0, 1, 5));
        assert!(!pred.preview_remote(0, 4, 0, 1, 5));
        assert!(!pred.preview_remote(0, 1, 6, 1, 5));
        assert!(pred.preview_remote(0, 1, 0, 1, 5));
        assert!(!pred.preview_remote(1, 0, 0, 1, 5));

        pred.confirm(&[0, 0]);
        assert!(!pred.preview_remote(0, 2, 0, 1, 5));
        assert!(!pred.preview_remote(2, 0, 0, 1, 5));
        assert!(pred.preview_remote(0, 1, 0, 1, 5));

        pred.clear_projection();
        assert!(pred.preview_remote(1, 0, 0, 1, 5));
    }

    #[test]
    fn preview_remote_before_first_project_and_expires_on_confirm() {
        let mut pred = BranchPrediction::<DefaultSim, 2>::new(test_config());
        assert!(pred.preview_remote(0, 1, 0, 2, 7));
        assert_eq!(pred.project(&(), 2, 0, 1, 0., 3), Some(3));
        assert_eq!(
            pred.branch().unwrap().batches,
            vec![vec![vec![1, 7], vec![1, 7], vec![1, 0]]]
        );

        pred.confirm(&[1, 7]);
        assert!(!pred.is_invalid());
        pred.confirm(&[1, 99]);
        assert!(pred.is_invalid());
        assert_eq!(pred.project(&(), 2, 0, 1, 0., 1), None);
        assert_eq!(pred.branch().unwrap().batches, vec![vec![vec![1, 99]]]);

        let mut before = BranchPrediction::<DefaultSim, 2>::new(test_config());
        assert!(before.preview_remote(0, 1, 0, 2, 7));
        before.confirm(&[0, 5]);
        assert_eq!(before.project(&(), 2, 0, 1, 0., 2), Some(2));
        assert_eq!(
            before.branch().unwrap().batches,
            vec![vec![vec![1, 7], vec![1, 5]]]
        );
    }

    #[test]
    fn preview_remote_invalidates_only_affected_pending_tail_and_retains_local() {
        let mut pred = BranchPrediction::<DefaultSim, 2>::new(test_config());
        pred.confirm(&[1, 10]);
        assert_eq!(pred.project(&(), 2, 0, 2, 0., 1), Some(1));
        assert_eq!(pred.project(&(), 2, 0, 3, 1. / 60., 1), Some(2));
        assert_eq!(pred.project(&(), 2, 0, 4, 1. / 60., 1), Some(3));

        assert!(pred.preview_remote(0, 1, 3, 2, 50));
        assert!(!pred.is_invalid());

        assert!(pred.preview_remote(0, 1, 1, 1, 10));
        assert!(!pred.is_invalid());

        assert!(pred.preview_remote(0, 1, 1, 1, 77));
        assert!(pred.is_invalid());
        assert_eq!(pred.project(&(), 2, 0, 4, 0., 1), None);
        assert_eq!(pred.corrections, 1);
        assert_eq!(pred.replayed, 3);
        assert_eq!(
            pred.branch().unwrap().batches,
            vec![vec![vec![2, 10], vec![3, 77], vec![4, 10]]]
        );

        assert!(pred.preview_remote(0, 1, 1, 1, 77));
        assert!(!pred.is_invalid());

        pred.clear_projection();
        assert_eq!(pred.project(&(), 2, 0, 5, 0., 3), Some(3));
        assert_eq!(
            pred.branch().unwrap().batches,
            vec![vec![vec![5, 10], vec![5, 10], vec![5, 10]]]
        );
    }

    #[test]
    fn preview_remote_is_bounded_to_max_pending_ticks() {
        let mut cfg = test_config();
        cfg.max_pending_ticks = 4;
        cfg.max_lead_ticks = 4;
        let mut pred = BranchPrediction::<DefaultSim, 2>::new(cfg);
        assert!(!pred.preview_remote(0, 1, 4, 1, 9));
        assert!(pred.preview_remote(0, 1, 0, usize::MAX, 9));
        assert_eq!(pred.remote_previews.seats[1].len(), 4);
        assert!(pred.preview_remote(0, 1, 2, usize::MAX, 8));
        assert_eq!(pred.remote_previews.seats[1].len(), 4);
        assert_eq!(pred.project(&(), 2, 0, 1, 0., 4), Some(4));
        assert_eq!(
            pred.branch().unwrap().batches,
            vec![vec![vec![1, 9], vec![1, 9], vec![1, 8], vec![1, 8]]]
        );
    }

    #[test]
    fn project_remote_hook_runs_only_for_stale_remote_with_1_based_ahead() {
        let mut pred = BranchPrediction::<HookSim, 2>::new(test_config());
        let auth = TestAuth::new(100);
        pred.confirm(&[1, 2]);
        assert!(pred.preview_remote(0, 1, 1, 1, 99));
        assert_eq!(pred.project(&auth, 2, 0, 5, 0., 3), Some(3));
        assert_eq!(
            pred.branch().unwrap().batches,
            vec![vec![vec![5, 112], vec![5, 99], vec![5, 132]]]
        );
        assert_eq!(auth.take_calls(), vec![(0, 1, 1, 2), (0, 1, 3, 2)]);

        let auth2 = TestAuth::new(200);
        pred.invalidate();
        assert_eq!(pred.project(&auth2, 2, 0, 5, 0., 3), None);
        assert_eq!(
            pred.branch().unwrap().batches,
            vec![vec![vec![5, 212], vec![5, 99], vec![5, 232]]]
        );
        assert_eq!(auth2.take_calls(), vec![(0, 1, 1, 2), (0, 1, 3, 2)]);

        assert_eq!(pred.advance_immediate(0, 6), Some(4));
        assert_eq!(
            pred.branch().unwrap().batches.last(),
            Some(&vec![vec![6, 232]])
        );

        let mut with_hint = BranchPrediction::<HookSim, 2>::new(test_config());
        let auth3 = TestAuth::new(100);
        with_hint.confirm(&[1, 2]);
        assert_eq!(with_hint.project(&auth3, 2, 0, 5, 0., 2), Some(2));
        assert!(with_hint.preview_remote(0, 1, 2, 1, 77));
        assert!(!with_hint.is_invalid());
        assert_eq!(with_hint.advance_immediate(0, 8), Some(3));
        assert_eq!(
            with_hint.branch().unwrap().batches.last(),
            Some(&vec![vec![8, 77]])
        );

        let mut after_confirm = BranchPrediction::<HookSim, 2>::new(test_config());
        let auth4 = TestAuth::new(100);
        after_confirm.confirm(&[1, 2]);
        assert_eq!(after_confirm.project(&auth4, 2, 0, 5, 0., 2), Some(2));
        after_confirm.confirm(&[5, 112]);
        assert!(!after_confirm.is_invalid());
        assert_eq!(after_confirm.advance_immediate(0, 9), Some(2));
        assert_eq!(
            after_confirm.branch().unwrap().batches.last(),
            Some(&vec![vec![9, 112]])
        );

        let mut rebuilt_with_hints = BranchPrediction::<HookSim, 2>::new(test_config());
        let auth5 = TestAuth::new(100);
        rebuilt_with_hints.confirm(&[1, 2]);
        assert_eq!(rebuilt_with_hints.project(&auth5, 2, 0, 5, 0., 2), Some(2));
        assert!(rebuilt_with_hints.preview_remote(0, 1, 0, 2, 88));
        assert!(rebuilt_with_hints.is_invalid());
        assert_eq!(rebuilt_with_hints.project(&auth5, 2, 0, 5, 0., 2), None);
        assert_eq!(rebuilt_with_hints.advance_immediate(0, 9), Some(3));
        assert_eq!(
            rebuilt_with_hints.branch().unwrap().batches.last(),
            Some(&vec![vec![9, 2]])
        );
    }

    #[test]
    fn project_remote_authority_is_deterministic() {
        let mut a = BranchPrediction::<HookSim, 2>::new(test_config());
        let mut b = BranchPrediction::<HookSim, 2>::new(test_config());
        let auth_a = TestAuth::new(50);
        let auth_b = TestAuth::new(50);

        a.confirm(&[1, 3]);
        b.confirm(&[1, 3]);
        assert!(a.preview_remote(0, 1, 1, 1, 42));
        assert!(b.preview_remote(0, 1, 1, 1, 42));
        assert_eq!(a.project(&auth_a, 2, 0, 7, 0., 3), Some(3));
        assert_eq!(b.project(&auth_b, 2, 0, 7, 0., 3), Some(3));
        assert_eq!(a.branch().unwrap().batches, b.branch().unwrap().batches);
        assert_eq!(auth_a.take_calls(), auth_b.take_calls());

        a.invalidate();
        assert_eq!(a.project(&auth_a, 2, 0, 7, 0., 3), None);
        assert_eq!(a.branch().unwrap().batches, b.branch().unwrap().batches);
    }

    #[test]
    fn set_contact_pairs_delegates_to_smoothing() {
        let mut pred = BranchPrediction::<DefaultSim, 2>::new(test_config());
        pred.confirm(&[0, 0]);
        pred.project(&(), 2, 0, 1, 0., 1);
        pred.set_contact_pairs(&[(0, 1)]);
        let mut poses = [[0.; 3]; 2];
        pred.render(&mut poses, 1. / 60.);
    }

    #[test]
    fn advance_immediate_rejects_mismatched_local_without_advancing() {
        let mut pred = BranchPrediction::<DefaultSim, 2>::new(test_config());
        pred.confirm(&[1, 10]);
        assert_eq!(pred.project(&(), 2, 0, 2, 0., 2), Some(2));
        assert_eq!(pred.advance_immediate(1, 4), None);
        assert!(!pred.is_invalid());
        assert_eq!(
            pred.branch().unwrap().batches,
            vec![vec![vec![2, 10], vec![2, 10]]]
        );
        assert_eq!(pred.advance_immediate(0, 4), Some(3));
        assert_eq!(
            pred.branch().unwrap().batches.last(),
            Some(&vec![vec![4, 10]])
        );
    }
}

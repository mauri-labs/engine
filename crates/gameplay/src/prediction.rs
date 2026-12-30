//! Speculative fixed-step simulation driven by ordered authoritative inputs.
use std::collections::VecDeque;

mod delay;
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
}

type Pose<S> = <<S as Simulation>::Layout as PoseLayout>::Pose;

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

/// Retains a confirmed prefix in the caller's authority solver and keeps only
/// the speculative tail here. An ordered mismatching confirmation invalidates
/// the branch, so the next draw restores current authority and replays the
/// pending tail with updated remote input and the original local input.
pub struct BranchPrediction<S: Simulation, const SLOTS: usize> {
    config: Config,
    branch: Option<S>,
    remaining: VecDeque<[S::Input; SLOTS]>,
    confirmed: [S::Input; SLOTS],
    roster: usize,
    invalid: bool,
    phase: f32,
    borrowed: bool,
    received: bool,
    smoothing: PoseCorrection<SLOTS>,
    input_delay: bool,
    delay: delay::DelayState<S::Input>,
    /// Number of branch invalidations handled.
    pub corrections: u32,
    /// Number of speculative ticks replayed after a restore.
    pub replayed: u32,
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
            remaining: VecDeque::new(),
            confirmed: [S::Input::default(); SLOTS],
            roster: 0,
            invalid: false,
            phase: 0.,
            borrowed: false,
            received: false,
            smoothing: PoseCorrection::new(config.teleport_distance, config.correction_seconds),
            input_delay: false,
            delay: delay::DelayState::new(),
            corrections: 0,
            replayed: 0,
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

    pub fn branch(&self) -> Option<&S> {
        self.branch.as_ref()
    }

    pub fn pending(&self) -> usize {
        self.remaining.len()
    }

    pub fn is_invalid(&self) -> bool {
        self.invalid
    }

    /// Call once for each ordered authority frame, after advancing the
    /// authority simulation with precisely those inputs.
    pub fn confirm(&mut self, inputs: &[S::Input]) {
        let count = inputs.len();
        if !(1..=SLOTS).contains(&count) {
            return;
        }
        if self.roster != 0 && self.roster != count {
            self.invalid = true;
            return;
        }

        self.roster = count;
        self.confirmed = [S::Input::default(); SLOTS];
        self.confirmed[..count].copy_from_slice(inputs);
        self.received = true;

        if self.input_delay {
            self.confirm_delayed(inputs, count);
            return;
        }

        if self.branch.is_some()
            && !self
                .remaining
                .pop_front()
                .is_some_and(|frame| frame[..count] == *inputs)
        {
            self.invalid = true;
        }
    }

    fn confirm_delayed(&mut self, inputs: &[S::Input], count: usize) {
        let local = self
            .delay
            .local_slot(count)
            .map(|slot| (slot, inputs[slot]));

        if self.branch.is_none() {
            if let Some((_, confirmed_local)) = local {
                self.delay.observe_confirm(
                    confirmed_local,
                    true,
                    None,
                    self.config.max_lead_ticks,
                );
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
            .remaining
            .pop_front()
            .is_some_and(|frame| frame[..count] == *inputs);
        if !matched {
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
        if self.branch.is_some() {
            self.invalid = true;
        }
    }

    /// Suspend projection, retaining the latest confirmation and counters.
    pub fn clear_projection(&mut self) {
        self.branch = None;
        self.remaining.clear();
        self.roster = 0;
        self.invalid = false;
        self.phase = 0.;
        self.borrowed = false;
        self.smoothing.clear();
        if self.input_delay {
            self.delay.reset();
        }
    }

    /// Borrow a single future draw tick for a low-latency local input event.
    pub fn advance_immediate(&mut self, slot: usize, input: S::Input) -> Option<usize> {
        if self.invalid || self.borrowed {
            return None;
        }
        let at_cap = self.remaining.len() >= self.config.max_pending_ticks;
        if at_cap && (!self.input_delay || self.remaining.is_empty()) {
            return None;
        }
        let branch = self.branch.as_mut()?;
        let count = branch.active_slots();
        if branch.is_finished() || count != self.roster || slot >= count {
            return None;
        }
        let mut frame = self.confirmed;
        frame[slot] = input;
        branch.advance([&frame[..count]]);
        if at_cap {
            *self.remaining.back_mut().expect("pending queue is at cap") = frame;
            self.invalid = true;
        } else {
            self.remaining.push_back(frame);
        }
        self.borrowed = true;
        if self.input_delay {
            self.delay.note_slot(slot);
        }
        Some(self.remaining.len())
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
            self.branch = None;
            self.remaining.clear();
            self.invalid = false;
            if self.input_delay {
                self.delay.reset();
            }
        }
        self.roster = count;
        if self.input_delay {
            self.delay.note_slot(slot);
            self.delay.note_base(lead);
        }
        let pending = self.remaining.len();
        self.remaining
            .reserve(self.config.max_pending_ticks - pending);

        let lead = if self.input_delay {
            self.delay
                .effective_lead(lead, self.config.max_lead_ticks)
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
        let rate = if received && steady && pending > lead {
            0.92
        } else {
            1.
        };
        let budget = self.config.max_new_ticks_per_draw;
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

        let mut old = None;
        if self.invalid {
            if pending > 0 {
                if let Some(branch) = self.branch.as_mut() {
                    let mut poses = [S::Layout::EMPTY; SLOTS];
                    branch.write_poses(&mut poses[..count]);
                    old = Some(poses);
                }
            }
            self.branch = None;
            self.corrections += 1;
            self.invalid = false;
        }

        let rebuild = self.branch.is_none();
        let branch = self.branch.get_or_insert_with(|| S::fork(authority));
        if rebuild && pending != 0 {
            for frame in &mut self.remaining {
                let local = frame[slot];
                *frame = self.confirmed;
                frame[slot] = local;
            }
            branch.advance(self.remaining.iter().map(|frame| &frame[..count]));
            self.replayed += pending as u32;
        }
        if let Some(old) = old {
            let mut corrected = [S::Layout::EMPTY; SLOTS];
            branch.write_poses(&mut corrected[..count]);
            self.smoothing
                .correct::<S::Layout>(&old[..count], &corrected[..count]);
        }

        let added = desired - pending;
        if added == 0 {
            return None;
        }
        let mut frame = self.confirmed;
        frame[slot] = input;
        branch.advance((0..added).map(|_| &frame[..count]));
        for _ in 0..added {
            self.remaining.push_back(frame);
        }
        Some(desired)
    }

    /// Write speculative poses and apply the current visual residual in place.
    pub fn render(&mut self, poses: &mut [Pose<S>], dt: f32) {
        if let Some(branch) = &mut self.branch {
            let count = poses.len().min(branch.active_slots()).min(SLOTS);
            branch.write_poses(&mut poses[..count]);
            self.smoothing.apply::<S::Layout>(&mut poses[..count], dt);
        }
    }
}

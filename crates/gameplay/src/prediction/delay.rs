//! Optional local-input delay tracking for ordered authority echoes.
//!
//! Default [`super::BranchPrediction`] consumes every confirmation against the
//! speculative queue front. When local commands reach authority late, that
//! front still holds the new local input while the echo repeats the previous
//! one. This module recognises that stale echo, keeps the unconfirmed local
//! suffix, and raises visual lead by the extra ticks observed beyond the
//! caller's base lead.

/// Session state for [`super::BranchPrediction::with_input_delay`].
#[derive(Clone, Copy)]
pub(super) struct DelayState<I: Copy + PartialEq> {
    slot: usize,
    slot_known: bool,
    prev_local: Option<I>,
    learned: usize,
    wait_age: usize,
    waiting: bool,
    shortening: bool,
    last_synced: bool,
    base: usize,
}

impl<I: Copy + PartialEq> DelayState<I> {
    pub(super) fn new() -> Self {
        Self {
            slot: 0,
            slot_known: false,
            prev_local: None,
            learned: 0,
            wait_age: 0,
            waiting: false,
            shortening: false,
            last_synced: false,
            base: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Self::new();
    }

    pub(super) fn note_slot(&mut self, slot: usize) {
        if self.slot_known && self.slot != slot {
            self.reset();
        }
        self.slot = slot;
        self.slot_known = true;
    }

    pub(super) fn local_slot(&self, count: usize) -> Option<usize> {
        self.slot_known
            .then_some(self.slot)
            .filter(|&slot| slot < count)
    }

    #[cfg(test)]
    pub(super) fn learned(&self) -> usize {
        self.learned
    }

    #[cfg(test)]
    pub(super) fn waiting(&self) -> bool {
        self.waiting
    }

    #[cfg(test)]
    pub(super) fn wait_age(&self) -> usize {
        self.wait_age
    }

    pub(super) fn note_base(&mut self, base: usize) {
        self.base = base;
    }

    /// Confirmed local input is the previous echo, while the speculative front
    /// already holds a later local command.
    pub(super) fn is_stale_echo(&self, confirmed_local: I, front_local: I) -> bool {
        self.prev_local == Some(confirmed_local) && front_local != confirmed_local
    }

    /// Retain only a delayed suffix that diverged from a previously matched
    /// front. A repeated newer echo against an older unmatched front is a
    /// catch-up, so the queue must drain instead of waiting.
    pub(super) fn should_retain_stale(&self, confirmed_local: I, front_local: I) -> bool {
        self.is_stale_echo(confirmed_local, front_local) && (self.waiting || self.last_synced)
    }

    /// Keep the unconfirmed suffix only while the observed extra age is still
    /// inside the lead cap and the speculative front is not already covering it.
    pub(super) fn retain_stale(&mut self, pending: usize, max_lead: usize) -> bool {
        if pending >= max_lead || self.wait_age >= max_lead {
            self.waiting = false;
            return false;
        }
        self.waiting = true;
        self.shortening = false;
        self.wait_age = self.wait_age.saturating_add(1).min(max_lead);
        true
    }

    pub(super) fn observe_confirm(
        &mut self,
        confirmed_local: I,
        local_matched: bool,
        early_delay: Option<usize>,
        max_lead: usize,
    ) {
        if let Some(observed) = early_delay {
            self.reduce_toward(observed.saturating_sub(self.base), max_lead);
        }
        if let Some(prev) = self.prev_local {
            if confirmed_local != prev {
                self.learn_transition(local_matched, max_lead);
            }
        }
        if self.shortening && !self.waiting {
            self.learned = self.learned.saturating_sub(1);
            if self.learned == 0 {
                self.shortening = false;
            }
        }
        self.last_synced = local_matched;
        self.prev_local = Some(confirmed_local);
    }

    fn learn_transition(&mut self, local_matched: bool, max_lead: usize) {
        let extra_cap = max_lead.saturating_sub(self.base);
        if self.waiting && local_matched {
            // wait_age counted only the retained ticks beyond the base window.
            self.learned = self.wait_age.min(extra_cap);
            self.shortening = false;
        } else if !self.waiting && !local_matched {
            // Authority already moved to a newer local command than the front.
            self.reduce_toward(0, max_lead);
        }
        self.waiting = false;
        self.wait_age = 0;
    }

    fn reduce_toward(&mut self, target_extra: usize, max_lead: usize) {
        let target = target_extra.min(max_lead);
        if self.learned > target {
            self.shortening = true;
            self.learned = self.learned.saturating_sub(1).max(target);
        }
    }

    pub(super) fn give_up(&mut self) {
        self.waiting = false;
        self.wait_age = 0;
        if self.learned > 0 {
            self.shortening = true;
            self.learned = self.learned.saturating_sub(1);
        }
    }

    /// Hold base plus learned extra through later matches. While a local suffix
    /// is still unconfirmed, also cover the retained echo age.
    pub(super) fn effective_lead(&self, base: usize, max_lead: usize) -> usize {
        let extra = if self.waiting {
            self.learned.max(self.wait_age)
        } else {
            self.learned
        };
        base.saturating_add(extra)
            .min(max_lead)
            .max(base.min(max_lead))
    }
}

#[cfg(test)]
mod tests {
    use super::DelayState;

    #[test]
    fn stale_echo_requires_unchanged_confirm_and_changed_front() {
        let mut delay = DelayState::<i32>::new();
        delay.note_base(2);
        delay.observe_confirm(0, true, None, 32);
        assert!(delay.is_stale_echo(0, 10));
        assert!(!delay.is_stale_echo(10, 10));
        assert!(!delay.is_stale_echo(4, 10));
        assert!(delay.should_retain_stale(0, 10));
    }

    #[test]
    fn catch_up_echo_does_not_retain_an_older_front() {
        let mut delay = DelayState::<i32>::new();
        delay.note_base(2);
        delay.observe_confirm(0, true, None, 32);
        delay.observe_confirm(10, false, None, 32);
        assert!(delay.is_stale_echo(10, 0));
        assert!(!delay.should_retain_stale(10, 0));
        delay.observe_confirm(0, true, None, 32);
        assert!(delay.should_retain_stale(0, 10));
    }

    #[test]
    fn retain_stops_at_max_lead_or_covered_front() {
        let mut delay = DelayState::<i32>::new();
        delay.note_base(2);
        delay.observe_confirm(0, true, None, 4);
        assert!(delay.retain_stale(2, 4));
        assert!(delay.retain_stale(2, 4));
        assert!(delay.retain_stale(2, 4));
        assert!(delay.retain_stale(2, 4));
        assert!(!delay.retain_stale(2, 4));
        assert!(!delay.waiting());
        assert_eq!(delay.wait_age(), 4);

        let mut covered = DelayState::<i32>::new();
        covered.note_base(2);
        covered.observe_confirm(0, true, None, 4);
        assert!(!covered.retain_stale(4, 4));
        assert!(!covered.waiting());
    }

    #[test]
    fn learns_only_extra_from_retained_local_transition() {
        let mut delay = DelayState::<i32>::new();
        delay.note_base(2);
        delay.observe_confirm(0, true, None, 32);
        delay.retain_stale(2, 32);
        delay.observe_confirm(0, false, None, 32);
        delay.retain_stale(3, 32);
        delay.observe_confirm(0, false, None, 32);
        delay.observe_confirm(10, true, None, 32);
        assert_eq!(delay.learned(), 2);
        assert!(!delay.waiting());
    }

    #[test]
    fn matched_front_without_wait_does_not_learn_extra() {
        let mut delay = DelayState::<i32>::new();
        delay.note_base(2);
        delay.observe_confirm(0, true, None, 32);
        delay.observe_confirm(10, true, None, 32);
        assert_eq!(delay.learned(), 0);
        delay.observe_confirm(10, true, None, 32);
        assert_eq!(delay.effective_lead(2, 32), 2);
    }

    #[test]
    fn first_edge_extends_lead_with_observed_age() {
        let mut delay = DelayState::<i32>::new();
        delay.note_base(2);
        delay.observe_confirm(0, true, None, 32);
        delay.retain_stale(2, 32);
        delay.retain_stale(2, 32);
        delay.retain_stale(2, 32);
        assert_eq!(delay.effective_lead(2, 32), 5);
        assert_eq!(delay.effective_lead(2, 4), 4);
    }

    #[test]
    fn holds_learned_extra_through_later_matches() {
        let mut delay = DelayState::<i32>::new();
        delay.note_base(2);
        delay.observe_confirm(0, true, None, 32);
        delay.retain_stale(2, 32);
        delay.retain_stale(2, 32);
        delay.observe_confirm(10, true, None, 32);
        assert_eq!(delay.learned(), 2);
        delay.observe_confirm(10, true, None, 32);
        assert_eq!(delay.effective_lead(2, 32), 4);
    }

    #[test]
    fn remote_match_does_not_learn_without_local_change() {
        let mut delay = DelayState::<i32>::new();
        delay.note_base(2);
        delay.observe_confirm(0, true, None, 32);
        delay.observe_confirm(0, false, None, 32);
        assert_eq!(delay.learned(), 0);
    }

    #[test]
    fn seat_change_resets_learned_extra() {
        let mut delay = DelayState::<i32>::new();
        delay.note_slot(0);
        delay.note_base(2);
        delay.observe_confirm(0, true, None, 32);
        delay.retain_stale(2, 32);
        delay.observe_confirm(10, true, None, 32);
        assert_eq!(delay.learned(), 1);
        delay.note_slot(1);
        assert_eq!(delay.learned(), 0);
    }
}

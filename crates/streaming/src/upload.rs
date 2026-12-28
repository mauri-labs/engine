//! Bounded per-frame GPU upload budget. Hosts enqueue dirty byte ranges and
//! drain aligned copies. Generic buffer ids; no GPU backend is required.

use std::collections::HashMap;

/// wgpu/WebGPU buffer copies require 4-byte aligned offsets and lengths.
pub const UPLOAD_ALIGN: u64 = 4;

/// Opaque host buffer identity. The budget never inspects GPU handles.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct BufferId(pub u64);

/// Dirty byte range on one buffer. `generation` is the live resource generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DirtyRange {
    pub buffer: BufferId,
    pub generation: u64,
    pub source_offset: u64,
    pub dest_offset: u64,
    pub len: u64,
}

/// Per-frame byte and call caps plus a pending-range ceiling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UploadBudgetConfig {
    pub max_bytes: u64,
    pub max_calls: usize,
    /// Bounds pending ranges and distinct buffer slots for this surface.
    /// Reuse a slot with a higher generation when replacing a resource.
    pub max_ranges: usize,
}

/// Typed failures. Overload and stale work never drop ranges silently.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UploadError {
    InvalidConfig,
    InvalidRange,
    Unaligned,
    Overflow,
    RangeLimit,
    Outstanding,
    Stale,
}

/// One reserved copy the host may submit this frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UploadCall {
    pub buffer: BufferId,
    pub generation: u64,
    pub source_offset: u64,
    pub dest_offset: u64,
    pub len: u64,
    pub ticket: u64,
    pub epoch: u64,
}

/// Occupancy and lifetime totals. Frame fields reset at the start of each drain.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UploadCounters {
    pub pending_ranges: usize,
    pub pending_bytes: u64,
    pub reserved_ranges: usize,
    pub frame_bytes: u64,
    pub frame_calls: usize,
    pub total_bytes: u64,
    pub total_calls: u64,
    pub coalesced: u64,
    pub splits: u64,
    pub invalidated: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Pending {
    range: DirtyRange,
    seq: u64,
}

/// Pull-based upload queue. Drain only when [`Self::needs_drain`] is true.
pub struct UploadBudget {
    config: UploadBudgetConfig,
    epoch: u64,
    next_ticket: u64,
    next_seq: u64,
    generations: HashMap<BufferId, u64>,
    pending: Vec<Pending>,
    reserved: Vec<UploadCall>,
    counters: UploadCounters,
}

impl UploadBudget {
    pub fn new(config: UploadBudgetConfig) -> Result<Self, UploadError> {
        if config.max_bytes < UPLOAD_ALIGN
            || config.max_bytes % UPLOAD_ALIGN != 0
            || config.max_calls == 0
            || config.max_ranges == 0
        {
            return Err(UploadError::InvalidConfig);
        }
        Ok(Self {
            config,
            epoch: 1,
            next_ticket: 1,
            next_seq: 1,
            generations: HashMap::new(),
            pending: Vec::new(),
            reserved: Vec::new(),
            counters: UploadCounters::default(),
        })
    }

    pub fn config(&self) -> UploadBudgetConfig {
        self.config
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn counters(&self) -> UploadCounters {
        let mut counters = self.counters;
        counters.pending_ranges = self.pending.len();
        counters.pending_bytes = pending_bytes(&self.pending);
        counters.reserved_ranges = self.reserved.len();
        counters
    }

    /// True when changed resources still have undrained dirty ranges.
    pub fn needs_drain(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Buffers that still have undrained dirty ranges.
    pub fn changed_buffers(&self) -> Vec<BufferId> {
        let mut ids: Vec<BufferId> = self.pending.iter().map(|item| item.range.buffer).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Record a live generation. Newer values drop older pending and reserved work.
    pub fn set_generation(&mut self, buffer: BufferId, generation: u64) -> Result<(), UploadError> {
        self.check_generation(buffer, generation)?;
        if self
            .generations
            .get(&buffer)
            .is_some_and(|&live| live != generation)
        {
            self.drop_buffer(buffer);
        }
        self.generations.insert(buffer, generation);
        Ok(())
    }

    /// Enqueue a dirty range. Coalesces matching writes. Errors keep the queue intact.
    pub fn mark_dirty(&mut self, range: DirtyRange) -> Result<(), UploadError> {
        validate_range(range)?;
        self.check_generation(range.buffer, range.generation)?;
        let mut merged = range;
        let mut coalesced = 0u64;
        let mut kept = Vec::with_capacity(self.pending.len() + 1);
        let mut seq = self.next_seq;
        for &item in &self.pending {
            if item.range.buffer == range.buffer && item.range.generation != range.generation {
                continue;
            }
            if can_coalesce(item.range, merged) {
                merged = union_ranges(item.range, merged)?;
                coalesced = coalesced.saturating_add(1);
                seq = seq.min(item.seq);
            } else {
                kept.push(item);
            }
        }
        if kept.len() + 1 > self.config.max_ranges {
            return Err(UploadError::RangeLimit);
        }
        kept.push(Pending { range: merged, seq });
        kept.sort_by_key(|item| item.seq);
        // Commit the new generation only once the replacement fits.
        self.set_generation(range.buffer, range.generation)?;
        self.pending = kept;
        if coalesced > 0 {
            self.counters.coalesced = self.counters.coalesced.saturating_add(coalesced);
        }
        if seq == self.next_seq {
            self.next_seq = self.next_seq.saturating_add(1);
        }
        Ok(())
    }

    /// Reserve up to this frame's byte and call limits. Splits oversize ranges.
    /// An empty queue returns no calls. Leftover pending work stays queued.
    pub fn drain(&mut self) -> Result<Vec<UploadCall>, UploadError> {
        // Never issue a new frame over outstanding work. The caller can
        // commit the previous batch or invalidate it on cancellation.
        if !self.reserved.is_empty() {
            return Err(UploadError::Outstanding);
        }
        let limit = self.config.max_calls.min(self.pending.len());
        self.next_ticket
            .checked_add(limit as u64)
            .ok_or(UploadError::Overflow)?;
        self.counters.frame_bytes = 0;
        self.counters.frame_calls = 0;
        let mut calls = Vec::new();
        let mut used_bytes = 0u64;
        while calls.len() < self.config.max_calls && !self.pending.is_empty() {
            let room = self.config.max_bytes.saturating_sub(used_bytes);
            if room < UPLOAD_ALIGN {
                break;
            }
            let pending = self.pending[0];
            if pending.range.generation
                != self
                    .generations
                    .get(&pending.range.buffer)
                    .copied()
                    .unwrap_or(0)
            {
                self.pending.remove(0);
                self.counters.invalidated = self.counters.invalidated.saturating_add(1);
                continue;
            }
            let take = pending.range.len.min(room);
            let call = UploadCall {
                buffer: pending.range.buffer,
                generation: pending.range.generation,
                source_offset: pending.range.source_offset,
                dest_offset: pending.range.dest_offset,
                len: take,
                ticket: self.issue_ticket()?,
                epoch: self.epoch,
            };
            if take < pending.range.len {
                self.pending[0].range.source_offset = pending
                    .range
                    .source_offset
                    .checked_add(take)
                    .ok_or(UploadError::Overflow)?;
                self.pending[0].range.dest_offset = pending
                    .range
                    .dest_offset
                    .checked_add(take)
                    .ok_or(UploadError::Overflow)?;
                self.pending[0].range.len = pending.range.len - take;
                self.counters.splits = self.counters.splits.saturating_add(1);
            } else {
                self.pending.remove(0);
            }
            used_bytes = used_bytes.checked_add(take).ok_or(UploadError::Overflow)?;
            self.reserved.push(call);
            calls.push(call);
        }
        self.counters.frame_bytes = used_bytes;
        self.counters.frame_calls = calls.len();
        Ok(calls)
    }

    /// Confirm a reserved call is still live. Call this before GPU submission.
    pub fn validate(&self, call: &UploadCall) -> Result<(), UploadError> {
        if call.epoch != self.epoch {
            return Err(UploadError::Stale);
        }
        let live = self.generations.get(&call.buffer).copied().unwrap_or(0);
        if live != call.generation {
            return Err(UploadError::Stale);
        }
        if !self
            .reserved
            .iter()
            .any(|reserved| reserved.ticket == call.ticket && reserved == call)
        {
            return Err(UploadError::Stale);
        }
        Ok(())
    }

    /// Accept a validated submission and count the uploaded bytes.
    pub fn commit(&mut self, call: &UploadCall) -> Result<(), UploadError> {
        self.validate(call)?;
        self.counters.total_bytes = self
            .counters
            .total_bytes
            .checked_add(call.len)
            .ok_or(UploadError::Overflow)?;
        self.reserved
            .retain(|reserved| reserved.ticket != call.ticket);
        self.counters.total_calls = self.counters.total_calls.saturating_add(1);
        Ok(())
    }

    /// Drop pending and reserved work. Outstanding tickets become stale.
    pub fn invalidate(&mut self) {
        self.counters.invalidated = self
            .counters
            .invalidated
            .saturating_add((self.pending.len() + self.reserved.len()) as u64);
        self.pending.clear();
        self.reserved.clear();
        self.epoch = self.epoch.saturating_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
        }
    }

    /// Surface recreation discards every live upload ticket and dirty range.
    pub fn recreate_surface(&mut self) {
        self.invalidate();
        self.generations.clear();
    }

    fn check_generation(&self, buffer: BufferId, generation: u64) -> Result<(), UploadError> {
        if generation == 0 {
            return Err(UploadError::InvalidRange);
        }
        match self.generations.get(&buffer) {
            Some(&current) if generation < current => Err(UploadError::Stale),
            None if self.generations.len() >= self.config.max_ranges => {
                Err(UploadError::RangeLimit)
            }
            _ => Ok(()),
        }
    }

    fn drop_buffer(&mut self, buffer: BufferId) {
        let pending_before = self.pending.len();
        let reserved_before = self.reserved.len();
        self.pending.retain(|item| item.range.buffer != buffer);
        self.reserved.retain(|call| call.buffer != buffer);
        let dropped =
            (pending_before - self.pending.len()) + (reserved_before - self.reserved.len());
        self.counters.invalidated = self.counters.invalidated.saturating_add(dropped as u64);
    }

    fn issue_ticket(&mut self) -> Result<u64, UploadError> {
        let ticket = self.next_ticket;
        if ticket == 0 {
            return Err(UploadError::Overflow);
        }
        self.next_ticket = self
            .next_ticket
            .checked_add(1)
            .ok_or(UploadError::Overflow)?;
        Ok(ticket)
    }
}

fn validate_range(range: DirtyRange) -> Result<(), UploadError> {
    if range.len == 0 || range.generation == 0 {
        return Err(UploadError::InvalidRange);
    }
    if range.source_offset % UPLOAD_ALIGN != 0
        || range.dest_offset % UPLOAD_ALIGN != 0
        || range.len % UPLOAD_ALIGN != 0
    {
        return Err(UploadError::Unaligned);
    }
    range
        .source_offset
        .checked_add(range.len)
        .ok_or(UploadError::Overflow)?;
    range
        .dest_offset
        .checked_add(range.len)
        .ok_or(UploadError::Overflow)?;
    Ok(())
}

fn offset_delta(range: DirtyRange) -> i128 {
    range.dest_offset as i128 - range.source_offset as i128
}

fn can_coalesce(a: DirtyRange, b: DirtyRange) -> bool {
    a.buffer == b.buffer
        && a.generation == b.generation
        && offset_delta(a) == offset_delta(b)
        && ranges_touch(a.dest_offset, a.len, b.dest_offset, b.len)
}

fn ranges_touch(a_off: u64, a_len: u64, b_off: u64, b_len: u64) -> bool {
    let Some(a_end) = a_off.checked_add(a_len) else {
        return false;
    };
    let Some(b_end) = b_off.checked_add(b_len) else {
        return false;
    };
    a_off <= b_end && b_off <= a_end
}

fn union_ranges(a: DirtyRange, b: DirtyRange) -> Result<DirtyRange, UploadError> {
    let a_end = a
        .dest_offset
        .checked_add(a.len)
        .ok_or(UploadError::Overflow)?;
    let b_end = b
        .dest_offset
        .checked_add(b.len)
        .ok_or(UploadError::Overflow)?;
    let dest_offset = a.dest_offset.min(b.dest_offset);
    let dest_end = a_end.max(b_end);
    let len = dest_end
        .checked_sub(dest_offset)
        .ok_or(UploadError::Overflow)?;
    let delta = offset_delta(a);
    let source = dest_offset as i128 - delta;
    if source < 0 {
        return Err(UploadError::Overflow);
    }
    let source_offset = u64::try_from(source).map_err(|_| UploadError::Overflow)?;
    let merged = DirtyRange {
        buffer: a.buffer,
        generation: a.generation,
        source_offset,
        dest_offset,
        len,
    };
    validate_range(merged)?;
    Ok(merged)
}

fn pending_bytes(pending: &[Pending]) -> u64 {
    pending.iter().map(|item| item.range.len).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(bytes: u64, calls: usize, ranges: usize) -> UploadBudget {
        UploadBudget::new(UploadBudgetConfig {
            max_bytes: bytes,
            max_calls: calls,
            max_ranges: ranges,
        })
        .unwrap()
    }

    fn dirty(
        buffer: u64,
        generation: u64,
        source_offset: u64,
        dest_offset: u64,
        len: u64,
    ) -> DirtyRange {
        DirtyRange {
            buffer: BufferId(buffer),
            generation,
            source_offset,
            dest_offset,
            len,
        }
    }

    fn commit_all(budget: &mut UploadBudget, calls: &[UploadCall]) {
        for call in calls {
            budget.validate(call).unwrap();
            budget.commit(call).unwrap();
        }
    }

    #[test]
    fn empty_frames_drain_nothing_and_leave_counters_clear() {
        let mut budget = budget(64, 4, 8);
        assert!(!budget.needs_drain());
        assert!(budget.changed_buffers().is_empty());
        let calls = budget.drain().unwrap();
        assert!(calls.is_empty());
        let counters = budget.counters();
        assert_eq!(counters.pending_ranges, 0);
        assert_eq!(counters.pending_bytes, 0);
        assert_eq!(counters.frame_bytes, 0);
        assert_eq!(counters.frame_calls, 0);
        assert_eq!(counters.total_bytes, 0);
        let again = budget.drain().unwrap();
        assert!(again.is_empty());
    }

    #[test]
    fn overflow_and_unaligned_ranges_are_typed_errors() {
        let mut budget = budget(64, 4, 8);
        assert_eq!(
            budget.mark_dirty(dirty(1, 1, u64::MAX - 3, 0, 8)),
            Err(UploadError::Overflow)
        );
        assert_eq!(
            budget.mark_dirty(dirty(1, 1, 0, u64::MAX - 3, 8)),
            Err(UploadError::Overflow)
        );
        assert_eq!(
            budget.mark_dirty(dirty(1, 1, 2, 0, 4)),
            Err(UploadError::Unaligned)
        );
        assert_eq!(
            budget.mark_dirty(dirty(1, 1, 0, 0, 3)),
            Err(UploadError::Unaligned)
        );
        assert_eq!(
            budget.mark_dirty(dirty(1, 0, 0, 0, 4)),
            Err(UploadError::InvalidRange)
        );
        assert_eq!(
            budget.mark_dirty(dirty(1, 1, 0, 0, 0)),
            Err(UploadError::InvalidRange)
        );
        assert!(!budget.needs_drain());
        assert!(UploadBudget::new(UploadBudgetConfig {
            max_bytes: 3,
            max_calls: 1,
            max_ranges: 1,
        })
        .is_err());
    }

    #[test]
    fn stale_work_is_rejected_after_generation_or_surface_change() {
        let mut budget = budget(64, 4, 8);
        budget.mark_dirty(dirty(7, 1, 0, 0, 16)).unwrap();
        let first = budget.drain().unwrap();
        assert_eq!(first.len(), 1);
        budget.set_generation(BufferId(7), 2).unwrap();
        assert_eq!(budget.validate(&first[0]), Err(UploadError::Stale));
        assert_eq!(budget.commit(&first[0]), Err(UploadError::Stale));
        assert_eq!(
            budget.mark_dirty(dirty(7, 1, 0, 0, 16)),
            Err(UploadError::Stale)
        );
        budget.mark_dirty(dirty(7, 2, 0, 0, 16)).unwrap();
        let live = budget.drain().unwrap();
        assert_eq!(live[0].generation, 2);
        budget.recreate_surface();
        assert_eq!(budget.validate(&live[0]), Err(UploadError::Stale));
        assert!(!budget.needs_drain());
        let empty = budget.drain().unwrap();
        assert!(empty.is_empty());
        budget.mark_dirty(dirty(7, 1, 0, 0, 8)).unwrap();
        let restored = budget.drain().unwrap();
        budget.invalidate();
        assert_eq!(budget.commit(&restored[0]), Err(UploadError::Stale));
        assert_eq!(budget.counters().total_bytes, 0);
    }

    #[test]
    fn overlapping_and_adjacent_writes_coalesce_on_the_same_delta() {
        let mut budget = budget(128, 8, 8);
        budget.mark_dirty(dirty(1, 1, 0, 32, 16)).unwrap();
        budget.mark_dirty(dirty(1, 1, 16, 48, 16)).unwrap();
        budget.mark_dirty(dirty(1, 1, 8, 40, 16)).unwrap();
        assert_eq!(budget.counters().pending_ranges, 1);
        assert_eq!(budget.counters().pending_bytes, 32);
        let calls = budget.drain().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].source_offset, 0);
        assert_eq!(calls[0].dest_offset, 32);
        assert_eq!(calls[0].len, 32);
        commit_all(&mut budget, &calls);
        budget.mark_dirty(dirty(1, 1, 0, 32, 16)).unwrap();
        budget.mark_dirty(dirty(1, 1, 0, 64, 16)).unwrap();
        assert_eq!(budget.counters().pending_ranges, 2);
        budget.mark_dirty(dirty(1, 1, 32, 80, 16)).unwrap();
        assert_eq!(budget.counters().pending_ranges, 3);
    }

    #[test]
    fn range_cap_returns_an_error_without_dropping_queued_work() {
        let mut budget = budget(64, 4, 2);
        budget.mark_dirty(dirty(1, 1, 0, 0, 8)).unwrap();
        budget.mark_dirty(dirty(2, 1, 0, 0, 8)).unwrap();
        assert_eq!(
            budget.mark_dirty(dirty(3, 1, 0, 0, 8)),
            Err(UploadError::RangeLimit)
        );
        assert_eq!(budget.counters().pending_ranges, 2);
        assert_eq!(budget.changed_buffers(), vec![BufferId(1), BufferId(2)]);
        budget.mark_dirty(dirty(1, 1, 8, 8, 8)).unwrap();
        assert_eq!(budget.counters().pending_ranges, 2);
        assert_eq!(budget.counters().pending_bytes, 24);
    }

    #[test]
    fn frame_limits_split_oversize_and_defer_the_rest() {
        let mut budget = budget(16, 2, 8);
        budget.mark_dirty(dirty(1, 1, 0, 0, 40)).unwrap();
        budget.mark_dirty(dirty(2, 1, 0, 0, 8)).unwrap();
        let first = budget.drain().unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].len, 16);
        assert_eq!(first[0].buffer, BufferId(1));
        assert_eq!(budget.counters().frame_bytes, 16);
        assert_eq!(budget.counters().frame_calls, 1);
        assert!(budget.needs_drain());
        commit_all(&mut budget, &first);
        let second = budget.drain().unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].len, 16);
        assert_eq!(second[0].source_offset, 16);
        assert_eq!(second[0].buffer, BufferId(1));
        commit_all(&mut budget, &second);
        let third = budget.drain().unwrap();
        assert_eq!(third.len(), 2);
        assert_eq!(third[0].len, 8);
        assert_eq!(third[0].dest_offset, 32);
        assert_eq!(third[0].buffer, BufferId(1));
        assert_eq!(third[1].buffer, BufferId(2));
        assert_eq!(third[1].len, 8);
        commit_all(&mut budget, &third);
        assert!(!budget.needs_drain());
        assert!(budget.drain().unwrap().is_empty());
        assert_eq!(budget.counters().total_bytes, 48);
    }

    #[test]
    fn drain_emits_only_changed_resources() {
        let mut budget = budget(64, 4, 8);
        budget.mark_dirty(dirty(4, 1, 0, 0, 8)).unwrap();
        budget.mark_dirty(dirty(9, 1, 0, 16, 8)).unwrap();
        assert_eq!(budget.changed_buffers(), vec![BufferId(4), BufferId(9)]);
        let calls = budget.drain().unwrap();
        assert_eq!(calls.len(), 2);
        commit_all(&mut budget, &calls);
        assert!(!budget.needs_drain());
        assert!(budget.changed_buffers().is_empty());
        assert!(budget.drain().unwrap().is_empty());
        budget.mark_dirty(dirty(9, 1, 8, 24, 8)).unwrap();
        assert_eq!(budget.changed_buffers(), vec![BufferId(9)]);
        let next = budget.drain().unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].buffer, BufferId(9));
    }

    #[test]
    fn call_limit_stops_the_frame_before_byte_budget() {
        let mut budget = budget(64, 1, 8);
        budget.mark_dirty(dirty(1, 1, 0, 0, 8)).unwrap();
        budget.mark_dirty(dirty(2, 1, 0, 0, 8)).unwrap();
        let calls = budget.drain().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].buffer, BufferId(1));
        assert!(budget.needs_drain());
        commit_all(&mut budget, &calls);
        let next = budget.drain().unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].buffer, BufferId(2));
    }

    #[test]
    fn rejected_writes_never_register_unbounded_buffers() {
        let mut upload = budget(8, 1, 2);
        upload.mark_dirty(dirty(1, 1, 0, 0, 4)).unwrap();
        upload.mark_dirty(dirty(1, 1, 8, 8, 4)).unwrap();
        for id in 2..100 {
            assert_eq!(
                upload.mark_dirty(dirty(id, 1, 0, 0, 4)),
                Err(UploadError::RangeLimit)
            );
        }
        assert_eq!(upload.generations.len(), 1);
        upload.set_generation(BufferId(2), 1).unwrap();
        assert_eq!(
            upload.set_generation(BufferId(3), 1),
            Err(UploadError::RangeLimit)
        );
        upload.recreate_surface();
        upload.set_generation(BufferId(3), 1).unwrap();
    }

    #[test]
    fn a_stalled_submitter_cannot_accumulate_tickets() {
        let mut upload = budget(4, 1, 1);
        upload.mark_dirty(dirty(1, 1, 0, 0, 400)).unwrap();
        let first = upload.drain().unwrap()[0];
        for _ in 0..128 {
            assert!(upload.drain().is_err())
        }
        assert_eq!(upload.counters().reserved_ranges, 1);
        assert_eq!(upload.counters().pending_bytes, 396);
        upload.commit(&first).unwrap();
        assert_eq!(upload.drain().unwrap()[0].dest_offset, 4);
    }
}

//! Bounded coalescing of sorted dirty slots into at most `N` upload spans.
//!
//! Marks must arrive in non-decreasing slot order. A hole of at least `gap`
//! slots starts a new span while fewer than `N` spans are in use; later marks
//! extend the last span so the write count stays capped.

/// Allocation-free dirty spans for a sorted sequence of changed slots.
#[derive(Clone, Copy, Debug)]
pub struct DirtySpans<const N: usize> {
    gap: usize,
    ranges: [(usize, usize); N],
    n: usize,
    first: usize,
    end: usize,
}

impl<const N: usize> DirtySpans<N> {
    /// `gap` is the smallest `slot - span_end` that opens another span.
    pub fn new(gap: usize) -> Self {
        assert!(N > 0);
        Self {
            gap,
            ranges: [(0, 0); N],
            n: 0,
            first: usize::MAX,
            end: 0,
        }
    }

    /// Record every slot in `start..end` as one dirty span on an empty tracker.
    pub fn cover(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        self.n = 0;
        self.first = start;
        self.end = end;
    }

    /// Include `slot`. Slots must be marked in non-decreasing order.
    pub fn mark(&mut self, slot: usize) {
        if self.end > self.first
            && slot.saturating_sub(self.end) >= self.gap
            && self.n + 1 < N
        {
            self.ranges[self.n] = (self.first, self.end);
            self.n += 1;
            self.first = slot;
        }
        self.first = self.first.min(slot);
        self.end = slot + 1;
    }

    pub fn iter(&self) -> DirtySpanIter<'_, N> {
        DirtySpanIter { dirty: self, i: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0 && self.first >= self.end
    }
}

impl<'a, const N: usize> IntoIterator for &'a DirtySpans<N> {
    type Item = (usize, usize);
    type IntoIter = DirtySpanIter<'a, N>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

pub struct DirtySpanIter<'a, const N: usize> {
    dirty: &'a DirtySpans<N>,
    i: usize,
}

impl<const N: usize> Iterator for DirtySpanIter<'_, N> {
    type Item = (usize, usize);
    fn next(&mut self) -> Option<Self::Item> {
        if self.i < self.dirty.n {
            let span = self.dirty.ranges[self.i];
            self.i += 1;
            Some(span)
        } else if self.i == self.dirty.n && self.dirty.first < self.dirty.end {
            self.i += 1;
            Some((self.dirty.first, self.dirty.end))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans<const N: usize>(gap: usize, slots: &[usize]) -> Vec<(usize, usize)> {
        let mut dirty = DirtySpans::<N>::new(gap);
        for &slot in slots {
            dirty.mark(slot);
        }
        dirty.iter().collect()
    }

    fn covers(ranges: &[(usize, usize)], slots: &[usize]) {
        for &slot in slots {
            assert!(
                ranges.iter().any(|&(first, end)| first <= slot && slot < end),
                "slot {slot} missing from {ranges:?}"
            );
        }
    }

    #[test]
    fn consecutive_marks_and_tail_form_one_span() {
        assert_eq!(spans::<8>(8, &[0, 1, 2]), vec![(0, 3)]);
        assert_eq!(spans::<8>(8, &[7]), vec![(7, 8)]);
        assert!(DirtySpans::<8>::new(8).is_empty());
    }

    #[test]
    fn short_gaps_coalesce_until_the_gap_threshold() {
        // After slot 0 the open end is 1. Slot 8 is 7 away and still coalesces.
        assert_eq!(spans::<8>(8, &[0, 8]), vec![(0, 9)]);
        assert_eq!(spans::<8>(8, &[0, 9]), vec![(0, 1), (9, 10)]);
    }

    #[test]
    fn grow_appends_new_tail_slots() {
        assert_eq!(spans::<4>(1, &[0, 1, 2]), vec![(0, 3)]);
        assert_eq!(spans::<4>(1, &[0, 1, 2, 3, 4]), vec![(0, 5)]);
        let mut dirty = DirtySpans::<4>::new(1);
        dirty.cover(0, 6);
        assert_eq!(dirty.iter().collect::<Vec<_>>(), vec![(0, 6)]);
    }

    #[test]
    fn truncate_with_no_marks_stays_empty() {
        assert!(spans::<4>(1, &[]).is_empty());
        let dirty = DirtySpans::<8>::new(8);
        assert_eq!(dirty.iter().count(), 0);
    }

    #[test]
    fn repeated_frames_rebuild_the_same_spans() {
        let slots = [1usize, 2, 12, 13];
        let first = spans::<8>(8, &slots);
        let second = spans::<8>(8, &slots);
        assert_eq!(first, second);
        assert_eq!(first, vec![(1, 3), (12, 14)]);
        assert!(spans::<8>(8, &[]).is_empty());
    }

    #[test]
    fn sparse_writes_keep_distant_slots_apart() {
        assert_eq!(spans::<4>(1, &[0, 2, 4]), vec![(0, 1), (2, 3), (4, 5)]);
        assert_eq!(
            spans::<8>(8, &[0, 10, 20]),
            vec![(0, 1), (10, 11), (20, 21)]
        );
    }

    #[test]
    fn saturation_caps_writes_and_covers_every_mark() {
        let slots = [0usize, 2, 4, 6, 8, 10];
        let four = spans::<4>(1, &slots);
        assert_eq!(four.len(), 4);
        covers(&four, &slots);
        assert_eq!(four, vec![(0, 1), (2, 3), (4, 5), (6, 11)]);

        let many: Vec<usize> = (0..12).map(|i| i * 10).collect();
        let eight = spans::<8>(8, &many);
        assert_eq!(eight.len(), 8);
        covers(&eight, &many);
        let last = *eight.last().unwrap();
        assert_eq!(last, (70, 111));
    }
}

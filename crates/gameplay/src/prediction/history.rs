//! Exact solver snapshots and inexpensive, tick-addressed render samples.
use super::{PoseCorrection, Simulation};
use std::collections::VecDeque;

type Positions<const N: usize> = [Option<[f32; 3]>; N];

pub(super) struct History<S, const N: usize> {
    snapshots: VecDeque<(u64, S)>,
    samples: VecDeque<(u64, Positions<N>)>,
    sampling: bool,
    stride: u64,
    capacity: usize,
    pub committed: u64,
    pub visible: u64,
    pub aligned: bool,
}

impl<S: Simulation, const N: usize> History<S, N> {
    pub fn new() -> Self {
        Self {
            snapshots: VecDeque::new(),
            samples: VecDeque::new(),
            sampling: false,
            stride: 0,
            capacity: 0,
            committed: 0,
            visible: 0,
            aligned: false,
        }
    }

    pub fn configure(&mut self, stride: usize, capacity: usize) {
        if self.sampling && self.stride == stride as u64 && self.capacity == capacity {
            return;
        }
        self.sampling = true;
        self.stride = stride as u64;
        self.capacity = capacity;
        self.snapshots.clear();
    }

    pub fn reset(&mut self) {
        self.diverge();
        self.samples.clear();
    }

    pub fn diverge(&mut self) {
        self.aligned = false;
        self.snapshots.clear();
    }

    pub fn confirm(&mut self) {
        self.committed += 1;
        while self
            .snapshots
            .front()
            .is_some_and(|(t, _)| *t <= self.committed)
        {
            self.snapshots.pop_front();
        }
    }

    pub fn checkpoint(&mut self, solver: &mut S, tick: u64) {
        if self.capacity == 0
            || tick < self.committed + self.stride
            || self
                .snapshots
                .back()
                .is_some_and(|(last, _)| tick < last + self.stride)
        {
            return;
        }
        if let Some(snapshot) = solver.checkpoint() {
            if self.snapshots.len() == self.capacity {
                self.snapshots.pop_front();
            }
            self.snapshots.push_back((tick, snapshot));
        }
    }

    // Move the latest usable state directly into replay. A checkpoint past
    // the common prefix is invalid even if a later command happens to match.
    pub fn take_prefix(&mut self, common: usize) -> Option<(usize, S)> {
        while let Some((tick, solver)) = self.snapshots.pop_back() {
            if tick > self.committed && tick <= self.committed + common as u64 {
                return Some(((tick - self.committed) as usize, solver));
            }
        }
        None
    }

    pub fn sample(
        &mut self,
        solver: &S,
        count: usize,
        limit: usize,
        correction: &mut PoseCorrection<N>,
    ) {
        if !self.sampling {
            return;
        }
        let positions = std::array::from_fn(|slot| {
            if slot < count {
                solver.branch_position(slot)
            } else {
                None
            }
        });
        while self.samples.back().is_some_and(|(t, _)| *t >= self.visible) {
            self.samples.pop_back();
        }
        if let Some((_, previous)) = self.samples.back() {
            for slot in 0..count {
                if let (Some(prev), Some(now)) = (previous[slot], positions[slot]) {
                    correction.set_direction(slot, std::array::from_fn(|i| now[i] - prev[i]));
                }
            }
        }
        if self.samples.len() >= limit {
            self.samples.pop_front();
        }
        self.samples.push_back((self.visible, positions));
    }

    pub fn guide(
        &self,
        solver: &S,
        tick: u64,
        count: usize,
        correction: &mut PoseCorrection<N>,
    ) -> bool {
        let Some((_, old)) = self.samples.iter().rev().find(|(t, _)| *t == tick) else {
            return false;
        };
        let mut changed = false;
        for (slot, prev) in old.iter().enumerate().take(count) {
            if let (Some(prev), Some(now)) = (prev, solver.branch_position(slot)) {
                changed |= correction.guide(slot, std::array::from_fn(|i| now[i] - prev[i]));
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::super::{translate_xyz, BranchPrediction, Config, PoseLayout, Simulation};

    struct Layout;
    impl PoseLayout for Layout {
        type Pose = [f32; 3];
        const EMPTY: Self::Pose = [0.; 3];
        fn position(p: &Self::Pose) -> Self::Pose {
            *p
        }
        fn translate(p: &mut Self::Pose, delta: Self::Pose) {
            translate_xyz(p, delta)
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Lanes {
        x: [i32; 8],
        coupled: bool,
    }

    impl Simulation for Lanes {
        type Input = i32;
        type Authority = Self;
        type Layout = Layout;
        fn fork(a: &Self) -> Self {
            a.clone()
        }
        fn active_slots(&self) -> usize {
            8
        }
        fn is_finished(&self) -> bool {
            false
        }
        fn checkpoint(&mut self) -> Option<Self> {
            Some(self.clone())
        }
        fn branch_position(&self, slot: usize) -> Option<[f32; 3]> {
            Some([self.x[slot] as f32 * 0.01, 0., 0.])
        }
        fn write_poses(&mut self, poses: &mut [[f32; 3]]) {
            for (i, p) in poses.iter_mut().enumerate() {
                *p = self.branch_position(i).unwrap();
            }
        }
        fn advance<'a>(&mut self, frames: impl IntoIterator<Item = &'a [i32]>) {
            for frame in frames {
                let shared = if self.coupled { frame.iter().sum() } else { 0 };
                for (x, velocity) in self.x.iter_mut().zip(frame) {
                    *x += velocity + shared;
                }
            }
        }
        fn replay_island<'a>(
            &mut self,
            previous: &Self,
            frames: impl IntoIterator<Item = &'a [i32]>,
            slots: &[usize],
        ) -> bool {
            if self.coupled {
                return false;
            }
            let mut result = previous.clone();
            for &i in slots {
                result.x[i] = self.x[i];
            }
            for frame in frames {
                for &i in slots {
                    result.x[i] += frame[i];
                }
            }
            *self = result;
            true
        }
    }

    fn prediction() -> BranchPrediction<Lanes, 8> {
        BranchPrediction::new(Config {
            tick_seconds: 1. / 60.,
            max_pending_ticks: 24,
            max_lead_ticks: 24,
            max_new_ticks_per_draw: 4,
            teleport_distance: 5.,
            correction_seconds: 0.05,
        })
        .with_replay_budget(8)
        .with_correction_speed(2.)
    }

    #[test]
    fn bounded_suffix_matches_full_solve_and_uses_only_independent_islands() {
        for coupled in [false, true] {
            let mut auth = Lanes { x: [0; 8], coupled };
            let mut full = prediction();
            let mut cached = prediction().with_checkpoints(4, 4);
            for p in [&mut full, &mut cached] {
                for _ in 0..6 {
                    p.project(&auth, 8, 0, 1, 0., 24);
                }
                p.preview_remote(0, 3, 21, 3, 2);
                for _ in 0..3 {
                    p.project(&auth, 8, 0, 1, 0., 24);
                }
            }
            assert_eq!(full.branch(), cached.branch());
            assert_eq!(cached.history.snapshots.len(), 2);
            assert_eq!(cached.island_replays, u64::from(!coupled));
            assert_eq!(
                (full.replayed, cached.replayed, cached.reused_ticks),
                (24, 4, 20)
            );
            // A differing committed prefix must evict every future state.
            let frame = [1, 1, 0, 0, 0, 0, 0, 0];
            auth.advance([&frame[..]]);
            cached.confirm(&frame);
            cached.project(&auth, 8, 0, 1, 0., 23);
            assert_eq!(cached.reused_ticks, 20);
            assert_eq!(cached.replay_backlog(), 15);
            for _ in 0..2 {
                cached.project(&auth, 8, 0, 1, 0., 23);
            }
            let mut expected = auth.clone();
            expected.advance(cached.remaining.iter().map(|frame| &frame[..]));
            assert_eq!(cached.branch(), Some(&expected));
        }
    }

    #[test]
    fn matched_authority_shifts_snapshot_offsets_and_manual_reset_evicts_all() {
        let mut auth = Lanes {
            x: [0; 8],
            coupled: true,
        };
        let mut pred = prediction().with_checkpoints(4, 4);
        for _ in 0..6 {
            pred.project(&auth, 8, 0, 1, 0., 24);
        }
        assert_eq!(pred.history.snapshots.len(), 4);
        for _ in 0..3 {
            let frame = pred.remaining[0];
            auth.advance([&frame[..]]);
            pred.confirm(&frame);
        }
        pred.preview_remote(0, 4, 18, 1, 2);
        pred.project(&auth, 8, 0, 1, 0., 21);
        assert_eq!(pred.reused_ticks, 17);
        assert_eq!(pred.replayed, 4);
        let mut expected = auth.clone();
        expected.advance(pred.remaining.iter().map(|f| &f[..]));
        assert_eq!(pred.branch(), Some(&expected));
        pred.invalidate();
        assert!(pred.history.snapshots.is_empty());
        pred.project(&auth, 8, 0, 1, 0., 21);
        assert_eq!(pred.reused_ticks, 17);
        assert_eq!(pred.replay_backlog(), 13);
    }

    #[test]
    fn mixed_preview_and_confirmation_stream_preserves_exact_endpoint() {
        let mut pred = prediction().with_checkpoints(3, 4);
        let mut auth = Lanes {
            x: [0; 8],
            coupled: false,
        };
        for _ in 0..6 {
            pred.project(&auth, 8, 0, 1, 0., 24);
        }
        for i in 0..96 {
            let mut next = pred.remaining[0];
            if i % 13 == 0 {
                next[5] += 2;
            }
            auth.advance([&next[..]]);
            pred.confirm(&next);
            pred.preview_remote(0, 1 + i % 7, (17 * i) % 23, 2, i as i32 % 9);
            pred.project(&auth, 8, 0, i as i32 % 5, 0., 24);
            assert!(pred.history.snapshots.len() <= 4);
            assert!(pred.history.samples.len() <= 24);
            if i % 16 == 15 {
                for _ in 0..8 {
                    pred.project(&auth, 8, 0, 1, 0., 24);
                }
                assert_eq!(pred.replay_backlog(), 0);
                assert!(!pred.is_invalid());
                let mut expected = auth.clone();
                expected.advance(pred.remaining.iter().map(|f| &f[..]));
                assert_eq!(pred.branch(), Some(&expected));
            }
        }
    }

    #[test]
    fn guide_uses_same_tick_before_restore_finishes_and_keeps_speed_cap() {
        let auth = Lanes {
            x: [0; 8],
            coupled: false,
        };
        let mut pred = prediction().with_checkpoints(0, 0);
        for _ in 0..6 {
            pred.project(&auth, 8, 0, 1, 0., 24);
        }
        assert!(pred.history.snapshots.is_empty());
        pred.configure_checkpoints(4, 4);
        pred.preview_remote(0, 3, 0, 24, 5);
        let mut last = 0.;
        for slice in 1..=3 {
            pred.project(&auth, 8, 0, 1, 0., 24);
            let mut poses = [[0.; 3]; 8];
            pred.render(&mut poses, 1. / 60.);
            assert!(poses[3][0] > last);
            assert!(poses[3][0] - last <= 2. / 60. + 1e-6);
            // Comparing against the visible endpoint instead of the same tick
            // would incorrectly pull this unchanged moving lane backwards.
            assert!((poses[0][0] - 0.24).abs() < 1e-6);
            assert_eq!(pred.replayed, slice * 8);
            last = poses[3][0];
        }
        assert_eq!(pred.guided_slices, 2);
        assert_eq!(pred.replay_backlog(), 0);
    }
}

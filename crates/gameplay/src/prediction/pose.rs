/// Reading and translating a consumer's visual pose without affecting its
/// authoritative state, orientation, or pose metadata.
pub trait PoseLayout {
    type Pose: Copy;
    const EMPTY: Self::Pose;
    fn position(pose: &Self::Pose) -> [f32; 3];
    fn translate(pose: &mut Self::Pose, offset: [f32; 3]);
}

/// Translate XYZ coordinates while preserving nonfinite source fields.
pub fn translate_xyz(position: &mut [f32; 3], offset: [f32; 3]) {
    for (component, shift) in position.iter_mut().zip(offset) {
        let next = *component + shift;
        if next.is_finite() {
            *component = next;
        }
    }
}

/// Bounded translation residual per slot, decayed during rendering.
pub struct PoseCorrection<const SLOTS: usize> {
    residual: [[f32; 3]; SLOTS],
    target: [[f32; 3]; SLOTS],
    direction: [[f32; 3]; SLOTS],
    max_distance: f32,
    decay_seconds: f32,
    correction_speed: Option<f32>,
    contacts: Vec<(usize, usize)>,
}

impl<const SLOTS: usize> PoseCorrection<SLOTS> {
    pub fn new(max_distance: f32, decay_seconds: f32) -> Self {
        assert!(max_distance > 0. && (max_distance * max_distance).is_finite());
        assert!(decay_seconds.is_finite() && decay_seconds > 0.);
        Self {
            residual: [[0.; 3]; SLOTS],
            max_distance,
            target: [[0.; 3]; SLOTS],
            direction: [[0.; 3]; SLOTS],
            decay_seconds,
            correction_speed: None,
            contacts: Vec::new(),
        }
    }

    /// Limit how fast a residual may catch up to the raw pose.
    ///
    /// `units_per_second` must be finite and greater than zero. Unconfigured
    /// corrections keep the previous translate-then-decay behaviour.
    pub fn with_correction_speed(mut self, units_per_second: f32) -> Self {
        assert!(units_per_second.is_finite() && units_per_second > 0.);
        self.correction_speed = Some(units_per_second);
        self
    }

    /// Opt in to joint render correction for nearby contact pairs.
    ///
    /// Replaces the previous pair list. An empty list disables the joint pass.
    /// Invalid, self, and duplicate pairs are ignored. Default sessions keep
    /// independent per-slot residuals.
    pub fn set_contact_pairs(&mut self, pairs: &[(usize, usize)]) {
        self.contacts.clear();
        for &(a, b) in pairs {
            if a == b || a >= SLOTS || b >= SLOTS {
                continue;
            }
            let pair = if a < b { (a, b) } else { (b, a) };
            if !self.contacts.contains(&pair) {
                self.contacts.push(pair);
            }
        }
    }

    pub fn clear(&mut self) {
        self.residual.fill([0.; 3]);
        self.target.fill([0.; 3]);
        self.direction.fill([0.; 3]);
        self.contacts.clear();
    }

    /// Drop the residual for one slot. Out-of-range slots are ignored.
    pub fn snap_slot(&mut self, slot: usize) {
        if let Some(residual) = self.residual.get_mut(slot) {
            *residual = [0.; 3];
            self.target[slot] = [0.; 3];
            self.direction[slot] = [0.; 3];
        }
    }

    pub(super) fn set_direction(&mut self, slot: usize, movement: [f32; 3]) {
        let mag = length(movement);
        self.direction[slot] = if mag.is_finite() && mag > 1e-5 {
            scale(movement, mag.recip())
        } else {
            [0.; 3]
        };
    }

    // A same-tick discrepancy is an interim target, never an instantaneous
    // translation. It shares the normal speed limit with final reconciliation.
    pub(super) fn guide(&mut self, slot: usize, offset: [f32; 3]) -> bool {
        let mag = length2(offset);
        self.target[slot] =
            if self.correction_speed.is_some() && mag <= self.max_distance * self.max_distance {
                offset
            } else {
                [0.; 3]
            };
        self.target[slot] != [0.; 3]
    }

    pub(super) fn clear_guides(&mut self) {
        self.target.fill([0.; 3]);
    }

    /// Accumulate small corrections. A teleport or invalid pose clears the
    /// residual for that slot. Missing slots also lose their residual.
    pub fn correct<L: PoseLayout>(&mut self, old: &[L::Pose], new: &[L::Pose]) {
        self.correct_positions(old.iter().map(L::position), new.iter().map(L::position));
    }

    pub(super) fn correct_positions(
        &mut self,
        old: impl ExactSizeIterator<Item = [f32; 3]>,
        new: impl ExactSizeIterator<Item = [f32; 3]>,
    ) {
        self.clear_guides();
        let count = old.len().min(new.len()).min(SLOTS);
        self.residual[count..].fill([0.; 3]);
        let limit2 = self.max_distance * self.max_distance;
        for (residual, (before, after)) in self.residual.iter_mut().zip(old.zip(new)) {
            let jump = std::array::from_fn(|axis| before[axis] - after[axis]);
            let n2 = length2(jump);
            if !n2.is_finite() || n2 > limit2 {
                *residual = [0.; 3];
                continue;
            }
            for axis in 0..3 {
                residual[axis] += jump[axis];
            }
            bound(residual, self.max_distance);
        }
    }

    /// Apply and decay visible slots. Temporarily omitted slots keep their
    /// residual for the next draw that includes them.
    pub fn apply<L: PoseLayout>(&mut self, poses: &mut [L::Pose], dt: f32) {
        if self.contacts.is_empty() {
            self.apply_independent::<L>(poses, dt);
            return;
        }
        let count = poses.len().min(SLOTS);
        let mut raw = [[0.; 3]; SLOTS];
        for (slot, pose) in poses.iter().enumerate().take(count) {
            raw[slot] = L::position(pose);
        }
        let mut available = [f32::INFINITY; SLOTS];
        if let Some(speed) = self.correction_speed {
            // Reserve part of each participating slot's allowance for the
            // contact solve. All links and passes share the unused balance.
            let mut paired = [false; SLOTS];
            for &(a, b) in &self.contacts {
                if a >= count || b >= count {
                    continue;
                }
                let distance_sq = length2(sub(raw[a], raw[b]));
                if distance_sq > 1e-12 && distance_sq <= self.max_distance * self.max_distance {
                    paired[a] = true;
                    paired[b] = true;
                }
            }
            let decay = decay_factor(dt, self.decay_seconds);
            for (slot, pose) in poses.iter_mut().take(count).enumerate() {
                let initial = self.residual[slot];
                let rate = if paired[slot] { speed * 0.5 } else { speed };
                Self::apply_limited_slot::<L>(
                    &mut self.residual[slot],
                    pose,
                    self.max_distance,
                    decay,
                    rate * dt,
                    self.target[slot],
                    self.direction[slot],
                );
                let spent = length(sub(initial, self.residual[slot]));
                available[slot] = (speed * dt - spent).max(0.);
            }
        } else {
            self.apply_independent::<L>(poses, dt);
        }
        self.reconcile_contacts::<L>(poses, &raw, count, dt, available);
    }

    fn apply_independent<L: PoseLayout>(&mut self, poses: &mut [L::Pose], dt: f32) {
        if let Some(speed) = self.correction_speed {
            self.apply_limited::<L>(poses, dt, speed);
            return;
        }
        let decay = decay_factor(dt, self.decay_seconds);
        for (residual, pose) in self.residual.iter_mut().zip(poses) {
            bound(residual, self.max_distance);
            if *residual != [0.; 3] {
                L::translate(pose, *residual);
            }
            decay_residual(residual, decay);
        }
    }

    fn apply_limited<L: PoseLayout>(&mut self, poses: &mut [L::Pose], dt: f32, speed: f32) {
        let decay = decay_factor(dt, self.decay_seconds);
        for (slot, (residual, pose)) in self.residual.iter_mut().zip(poses).enumerate() {
            Self::apply_limited_slot::<L>(
                residual,
                pose,
                self.max_distance,
                decay,
                speed * dt,
                self.target[slot],
                self.direction[slot],
            );
        }
    }

    fn apply_limited_slot<L: PoseLayout>(
        residual: &mut [f32; 3],
        pose: &mut L::Pose,
        max_distance: f32,
        decay: f32,
        step: f32,
        target: [f32; 3],
        direction: [f32; 3],
    ) {
        let max_move = if step.is_finite() && step > 0. {
            step
        } else {
            0.
        };
        bound(residual, max_distance);
        if *residual == [0.; 3] && target == [0.; 3] {
            return;
        }
        let error = sub(target, *residual);
        // Prioritize transverse correction only while the speed cap binds.
        // Keep normal axial decay and fade the bias continuously to zero as
        // the ordinary step fits the budget, avoiding a long settlement tail.
        let mut movement = scale(error, 1. - decay);
        if direction != [0.; 3] && max_move > 0. && length2(movement) > max_move * max_move {
            let bias = (length(movement) / max_move - 1.).min(1.);
            let lateral = sub(error, scale(direction, dot(error, direction)));
            let gain = ((1. - decay) * decay.sqrt()).min(decay);
            movement = add(movement, scale(lateral, bias * gain));
        }
        bound(&mut movement, max_move);
        *residual = add(*residual, movement);
        bound(residual, max_distance);
        if *residual != [0.; 3] {
            L::translate(pose, *residual);
        }
    }

    fn reconcile_contacts<L: PoseLayout>(
        &mut self,
        poses: &mut [L::Pose],
        raw: &[[f32; 3]; SLOTS],
        count: usize,
        dt: f32,
        mut budget: [f32; SLOTS],
    ) {
        if count == 0 || !(dt.is_finite() && dt > 0.) {
            return;
        }
        let mut shown = [[0.; 3]; SLOTS];
        let mut before = [[0.; 3]; SLOTS];
        for slot in 0..count {
            let visual = L::position(&poses[slot]);
            if !finite3(raw[slot]) || !finite3(visual) {
                shown[slot] = [0.; 3];
                before[slot] = [0.; 3];
                continue;
            }
            shown[slot] = sub(visual, raw[slot]);
            before[slot] = shown[slot];
        }

        for slot in 0..count {
            budget[slot] = budget[slot].min(self.slot_budget(shown[slot], dt));
        }

        let passes = SLOTS.max(2);
        for _ in 0..passes {
            for &(a, b) in &self.contacts {
                self.reconcile_pair(a, b, count, raw, dt, &mut shown, &mut budget);
            }
        }

        let decay = decay_factor(dt, self.decay_seconds);
        for slot in 0..count {
            let delta = sub(shown[slot], before[slot]);
            if delta == [0.; 3] || !finite3(delta) {
                continue;
            }
            L::translate(&mut poses[slot], delta);
            if self.correction_speed.is_some() {
                self.residual[slot] = shown[slot];
                bound(&mut self.residual[slot], self.max_distance);
            } else {
                let mut stored = shown[slot];
                bound(&mut stored, self.max_distance);
                decay_residual(&mut stored, decay);
                self.residual[slot] = stored;
            }
        }
    }

    fn reconcile_pair(
        &self,
        a: usize,
        b: usize,
        count: usize,
        raw: &[[f32; 3]; SLOTS],
        dt: f32,
        shown: &mut [[f32; 3]; SLOTS],
        budget: &mut [f32; SLOTS],
    ) {
        if a >= count || b >= count || a >= SLOTS || b >= SLOTS {
            return;
        }
        let a_live = shown[a] != [0.; 3];
        let b_live = shown[b] != [0.; 3];
        if !a_live && !b_live {
            return;
        }
        if !finite3(raw[a]) || !finite3(raw[b]) || !finite3(shown[a]) || !finite3(shown[b]) {
            return;
        }
        let normal = sub(raw[b], raw[a]);
        let dist2 = length2(normal);
        if !dist2.is_finite() || dist2 <= 1e-12 {
            return;
        }
        let dist = dist2.sqrt();
        if dist > self.max_distance {
            return;
        }
        let n = [normal[0] / dist, normal[1] / dist, normal[2] / dist];
        let error = dot(sub(shown[b], shown[a]), n);
        if !error.is_finite() || error.abs() < 1e-6 {
            return;
        }
        let rate = self.shared_rate(shown[a], shown[b], error);
        if !rate.is_finite() || rate <= 0. {
            return;
        }
        let max_step = rate * dt;
        if a_live && b_live {
            let step = budget[a].min(budget[b]).min(max_step);
            if !step.is_finite() || step <= 0. {
                return;
            }
            let half = (error * 0.5).clamp(-step, step);
            if half == 0. {
                return;
            }
            shown[a] = add(shown[a], scale(n, half));
            shown[b] = add(shown[b], scale(n, -half));
            bound(&mut shown[a], self.max_distance);
            bound(&mut shown[b], self.max_distance);
            budget[a] = (budget[a] - half.abs()).max(0.);
            budget[b] = (budget[b] - half.abs()).max(0.);
            return;
        }
        // A recovered or snapped slot stays pinned; only the live partner moves.
        if a_live {
            let step = budget[a].min(max_step);
            if !step.is_finite() || step <= 0. {
                return;
            }
            let delta = error.clamp(-step, step);
            shown[a] = add(shown[a], scale(n, delta));
            bound(&mut shown[a], self.max_distance);
            budget[a] = (budget[a] - delta.abs()).max(0.);
        } else {
            let step = budget[b].min(max_step);
            if !step.is_finite() || step <= 0. {
                return;
            }
            let delta = error.clamp(-step, step);
            shown[b] = add(shown[b], scale(n, -delta));
            bound(&mut shown[b], self.max_distance);
            budget[b] = (budget[b] - delta.abs()).max(0.);
        }
    }

    fn shared_rate(&self, shown_a: [f32; 3], shown_b: [f32; 3], error: f32) -> f32 {
        let large = length(shown_a).max(length(shown_b)).max(error.abs());
        if !large.is_finite() || large <= 0. {
            return 0.;
        }
        let rate = large / self.decay_seconds;
        let cap = self
            .correction_speed
            .unwrap_or(self.max_distance / self.decay_seconds);
        if cap.is_finite() && cap > 0. {
            rate.min(cap)
        } else {
            0.
        }
    }

    fn slot_budget(&self, shown: [f32; 3], dt: f32) -> f32 {
        let mag = length(shown);
        let rate = self.shared_rate(shown, shown, mag);
        let step = rate * dt;
        if step.is_finite() && step > 0. {
            step
        } else {
            0.
        }
    }
}

fn length2(v: [f32; 3]) -> f32 {
    v[0] * v[0] + v[1] * v[1] + v[2] * v[2]
}

fn bound(residual: &mut [f32; 3], limit: f32) {
    let n2 = length2(*residual);
    if !n2.is_finite() {
        *residual = [0.; 3];
    } else if n2 > limit * limit {
        let scale = limit / n2.sqrt();
        for component in residual {
            *component *= scale;
        }
    }
}

fn decay_factor(dt: f32, decay_seconds: f32) -> f32 {
    if dt.is_finite() && dt > 0. {
        (-dt / decay_seconds).exp()
    } else {
        1.
    }
}

fn decay_residual(residual: &mut [f32; 3], decay: f32) {
    for component in residual {
        let next = *component * decay;
        *component = if next.abs() >= 1e-6 { next } else { 0. };
    }
}

fn length(v: [f32; 3]) -> f32 {
    length2(v).sqrt()
}

fn finite3(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Xyz;

    impl PoseLayout for Xyz {
        type Pose = [f32; 3];
        const EMPTY: Self::Pose = [0.; 3];

        fn position(pose: &Self::Pose) -> [f32; 3] {
            *pose
        }

        fn translate(pose: &mut Self::Pose, offset: [f32; 3]) {
            translate_xyz(pose, offset);
        }
    }

    fn limited(speed: f32) -> PoseCorrection<2> {
        PoseCorrection::new(4., 0.05).with_correction_speed(speed)
    }

    fn apply_slot(correction: &mut PoseCorrection<2>, raw: [f32; 3], dt: f32) -> [f32; 3] {
        let mut poses = [raw, Xyz::EMPTY];
        correction.apply::<Xyz>(&mut poses, dt);
        poses[0]
    }

    fn separation(a: [f32; 3], b: [f32; 3]) -> f32 {
        length(sub(b, a))
    }

    #[test]
    fn stacked_corrections_accumulate_until_apply() {
        let mut correction = limited(1.);
        correction.correct::<Xyz>(&[[1., 0., 0.]], &[[0.8, 0., 0.]]);
        correction.correct::<Xyz>(&[[0.8, 0., 0.]], &[[0.5, 0., 0.]]);
        let visual = apply_slot(&mut correction, [0.5, 0., 0.], 0.);
        assert!((visual[0] - 1.).abs() < 1e-6);
        assert_eq!(visual[1], 0.);
        assert_eq!(visual[2], 0.);
    }

    #[test]
    fn stacked_corrections_keep_unconfigured_full_offset() {
        let mut correction = PoseCorrection::<2>::new(4., 0.05);
        correction.correct::<Xyz>(&[[1., 0., 0.]], &[[0.8, 0., 0.]]);
        correction.correct::<Xyz>(&[[0.8, 0., 0.]], &[[0.5, 0., 0.]]);
        let mut poses = [[0.5, 0., 0.], Xyz::EMPTY];
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        assert!((poses[0][0] - 1.).abs() < 1e-6);
    }

    #[test]
    fn bystander_slot_keeps_its_residual() {
        let mut correction = limited(0.2);
        correction.correct::<Xyz>(
            &[[1., 0., 0.], [0., 2., 0.]],
            &[[0.6, 0., 0.], [0., 1.5, 0.]],
        );
        let mut poses = [[0.6, 0., 0.], [0., 1.5, 0.]];
        correction.apply::<Xyz>(&mut poses, 0.);
        assert!((poses[0][0] - 1.).abs() < 1e-6);
        assert!((poses[1][1] - 2.).abs() < 1e-6);

        correction.snap_slot(0);
        let mut poses = [[0.6, 0., 0.], [0., 1.5, 0.]];
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        assert_eq!(poses[0], [0.6, 0., 0.]);
        let bystander = poses[1][1] - 1.5;
        assert!(bystander > 0.4);
        assert!(bystander <= 0.5 + 1e-6);
        assert!(poses[1][0].abs() < 1e-6);
        assert!(poses[1][2].abs() < 1e-6);
    }

    #[test]
    fn snap_slot_drops_residual_before_the_next_apply() {
        let mut correction = limited(1.);
        correction.correct::<Xyz>(&[[1., 0., 0.]], &[[0.4, 0., 0.]]);
        let held = apply_slot(&mut correction, [0.4, 0., 0.], 0.);
        assert!((held[0] - 1.).abs() < 1e-6);

        correction.snap_slot(0);
        let snapped = apply_slot(&mut correction, [0.4, 0., 0.], 1. / 60.);
        assert_eq!(snapped, [0.4, 0., 0.]);

        let again = apply_slot(&mut correction, [0.4, 0., 0.], 1. / 60.);
        assert_eq!(again, [0.4, 0., 0.]);

        correction.correct::<Xyz>(&[[0.4, 0., 0.]], &[[0.3, 0., 0.]]);
        let fresh = apply_slot(&mut correction, [0.3, 0., 0.], 0.);
        assert!((fresh[0] - 0.4).abs() < 1e-6);
    }

    #[test]
    fn dt_zero_holds_the_corrected_pose() {
        let mut correction = limited(3.);
        correction.correct::<Xyz>(
            &[[0., 0., 0.], [2., 0., 0.]],
            &[[0.5, 0., 0.], [2., 0., 0.]],
        );
        let first = apply_slot(&mut correction, [0.5, 0., 0.], 0.);
        let second = apply_slot(&mut correction, [0.5, 0., 0.], 0.);
        assert!((first[0] - 0.).abs() < 1e-6);
        assert_eq!(first, second);
    }

    #[test]
    fn directional_recovery_keeps_standard_axial_and_small_error_decay() {
        for dt in [1. / 120., 1. / 60., 1. / 30., 0.25] {
            for origin in [[3., 0., 0.], [0.02, 0.01, 0.]] {
                let mut direct = limited(1.);
                let mut guided = limited(1.);
                guided.set_direction(0, [1., 0., 0.]);
                for correction in [&mut direct, &mut guided] {
                    correction.correct::<Xyz>(&[origin], &[[0.; 3]]);
                }
                for _ in 0..400 {
                    let expected = apply_slot(&mut direct, [0.; 3], dt);
                    let actual = apply_slot(&mut guided, [0.; 3], dt);
                    assert!(
                        separation(expected, actual) < 1e-6,
                        "dt={dt} expected={expected:?} actual={actual:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn direction_softens_along_track_without_exceeding_combined_budget() {
        let mut correction = limited(1.);
        correction.set_direction(0, [1., 0., 0.]);
        correction.correct::<Xyz>(&[[0.4, 0.4, 0.]], &[[0.; 3]]);
        let mut previous = [0.4, 0.4, 0.];
        for dt in [0., 1. / 120., 1. / 60., 1. / 30.] {
            let pose = apply_slot(&mut correction, [0.; 3], dt);
            assert!(separation(previous, pose) <= dt + 1e-6);
            if dt > 0. {
                assert!(pose[0] > pose[1] && pose[1] >= 0.);
            }
            previous = pose;
        }
    }

    #[test]
    fn variable_fps_caps_catch_up_and_keeps_direction() {
        let speed = 0.2;
        let mut slow = limited(speed);
        let mut fast = limited(speed);
        let old = [[0.3, 0.4, 0.]];
        let new = [[0., 0., 0.]];
        slow.correct::<Xyz>(&old, &new);
        fast.correct::<Xyz>(&old, &new);

        let mut slow_pose = [0.; 3];
        let mut fast_pose = [0.; 3];
        let mut slow_prev = 0.5;
        let mut fast_prev = 0.5;
        for _ in 0..30 {
            slow_pose = [0.; 3];
            slow.apply::<Xyz>(std::slice::from_mut(&mut slow_pose), 1. / 30.);
            let left = length(slow_pose);
            assert!(slow_prev - left <= speed / 30. + 1e-5);
            assert!(left <= slow_prev + 1e-6);
            if left > 1e-6 {
                assert!((slow_pose[0] / left - 0.6).abs() < 1e-5);
                assert!((slow_pose[1] / left - 0.8).abs() < 1e-5);
            }
            slow_prev = left;
        }
        for _ in 0..60 {
            fast_pose = [0.; 3];
            fast.apply::<Xyz>(std::slice::from_mut(&mut fast_pose), 1. / 60.);
            let left = length(fast_pose);
            assert!(fast_prev - left <= speed / 60. + 1e-5);
            assert!(left <= fast_prev + 1e-6);
            if left > 1e-6 {
                assert!((fast_pose[0] / left - 0.6).abs() < 1e-5);
                assert!((fast_pose[1] / left - 0.8).abs() < 1e-5);
            }
            fast_prev = left;
        }

        let slow_left = length(slow_pose);
        let fast_left = length(fast_pose);
        assert!((slow_left - 0.3).abs() < 0.02);
        assert!((fast_left - 0.3).abs() < 0.02);
        assert!((slow_left - fast_left).abs() < 0.02);

        let mut jump = limited(speed);
        jump.correct::<Xyz>(&[[0., 0., 0.]], &[[5., 0., 0.]]);
        let mut poses = [[5., 0., 0.]];
        jump.apply::<Xyz>(&mut poses, 1. / 60.);
        assert_eq!(poses[0], [5., 0., 0.]);
    }

    fn contact_pair() -> PoseCorrection<4> {
        let mut correction = PoseCorrection::new(4., 0.05).with_correction_speed(2.);
        correction.set_contact_pairs(&[(0, 1)]);
        correction
    }

    fn seed_contact(correction: &mut PoseCorrection<4>) {
        correction.correct::<Xyz>(
            &[[0.4, 0., 0.], [1.1, 0., 0.], [0., 3., 0.]],
            &[[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.]],
        );
    }

    #[test]
    fn contact_pairs_stay_opt_in() {
        let mut independent = PoseCorrection::<4>::new(4., 0.05).with_correction_speed(2.);
        seed_contact(&mut independent);
        let mut poses = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        independent.apply::<Xyz>(&mut poses, 1. / 60.);
        let independent_sep = (poses[1][0] - poses[0][0]).abs();
        assert!((independent_sep - 0.7).abs() < 0.05);

        let mut joint = contact_pair();
        seed_contact(&mut joint);
        let mut poses = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        joint.apply::<Xyz>(&mut poses, 1. / 60.);
        let joint_sep = (poses[1][0] - poses[0][0]).abs();
        assert!(joint_sep > independent_sep);
        assert!(poses[2][0].abs() < 1e-6);
        assert!(poses[2][2].abs() < 1e-6);
        let bystander = poses[2][1] - 2.6;
        assert!(bystander > 0.3);
        assert!(bystander <= 0.4 + 1e-5);
    }

    #[test]
    fn nearby_pair_preserves_separation_along_normal() {
        let mut correction = contact_pair();
        seed_contact(&mut correction);
        let raw = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        let mut poses = raw;
        correction.apply::<Xyz>(&mut poses, 0.);
        let held = (poses[1][0] - poses[0][0]).abs();
        assert!((held - 0.7).abs() < 1e-5);

        let mut prev_error = (held - 1.).abs();
        for _ in 0..45 {
            poses = raw;
            correction.apply::<Xyz>(&mut poses, 1. / 60.);
            let sep = (poses[1][0] - poses[0][0]).abs();
            let error = (sep - 1.).abs();
            assert!(error <= prev_error + 0.02);
            assert!(poses[0][1].abs() < 1e-5);
            assert!(poses[1][1].abs() < 1e-5);
            prev_error = error.min(prev_error);
        }
        poses = raw;
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        assert!(((poses[1][0] - poses[0][0]).abs() - 1.).abs() < 0.05);
        assert!(poses[2][0].abs() < 1e-5);
        assert!(poses[2][2].abs() < 1e-5);
    }

    #[test]
    fn joint_correction_avoids_abrupt_jumps() {
        let mut correction = contact_pair();
        seed_contact(&mut correction);
        let raw = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        let mut poses = raw;
        correction.apply::<Xyz>(&mut poses, 0.);
        let mut prev = poses;
        let dt = 1. / 60.;
        let max_step = 2. * dt + 1e-4;
        for _ in 0..20 {
            poses = raw;
            correction.apply::<Xyz>(&mut poses, dt);
            for slot in 0..2 {
                let moved = separation(prev[slot], poses[slot]);
                assert!(moved <= max_step, "slot {slot} moved {moved} > {max_step}");
            }
            prev = poses;
        }
    }

    #[test]
    fn unrelated_slot_keeps_independent_residual() {
        let mut correction = contact_pair();
        seed_contact(&mut correction);
        let mut poses = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        assert!(poses[2][0].abs() < 1e-6);
        assert!(poses[2][2].abs() < 1e-6);
        let bystander = poses[2][1] - 2.6;
        assert!(bystander > 0.3);
        assert!(bystander <= 0.4 + 1e-5);
    }

    #[test]
    fn contact_chain_keeps_each_link() {
        let mut correction = PoseCorrection::<4>::new(4., 0.05).with_correction_speed(2.);
        correction.set_contact_pairs(&[(0, 1), (1, 2)]);
        correction.correct::<Xyz>(
            &[[0.3, 0., 0.], [0.9, 0., 0.], [2.2, 0., 0.]],
            &[[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]],
        );
        let raw = [[0., 0., 0.], [1., 0., 0.], [2., 0., 0.], Xyz::EMPTY];
        let mut first = raw;
        correction.apply::<Xyz>(&mut first, 1. / 60.);
        let first_ab = ((first[1][0] - first[0][0]).abs() - 1.).abs();
        let first_bc = ((first[2][0] - first[1][0]).abs() - 1.).abs();
        let mut previous = first;
        for _ in 0..50 {
            let mut poses = raw;
            correction.apply::<Xyz>(&mut poses, 1. / 60.);
            for slot in 0..3 {
                assert!(separation(previous[slot], poses[slot]) <= 2. / 60. + 1e-5);
            }
            previous = poses;
            assert!(((poses[1][0] - poses[0][0]).abs() - 1.).abs() <= first_ab + 0.02);
            assert!(((poses[2][0] - poses[1][0]).abs() - 1.).abs() <= first_bc + 0.02);
        }
        let mut poses = raw;
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        assert!(((poses[1][0] - poses[0][0]).abs() - 1.).abs() < 0.08);
        assert!(((poses[2][0] - poses[1][0]).abs() - 1.).abs() < 0.08);
    }

    #[test]
    fn invalid_pairs_are_ignored() {
        let mut correction = PoseCorrection::<4>::new(4., 0.05).with_correction_speed(2.);
        correction.set_contact_pairs(&[(0, 0), (1, 9), (9, 1), (2, 2)]);
        seed_contact(&mut correction);
        let mut poses = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        let independent = (poses[1][0] - poses[0][0]).abs();
        assert!((independent - 0.7).abs() < 0.05);

        correction.set_contact_pairs(&[(1, 0), (0, 1), (8, 0)]);
        let mut poses = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        assert!((poses[1][0] - poses[0][0]).abs() > independent);
    }

    #[test]
    fn snap_and_recovery_do_not_revive_a_slot() {
        let mut correction = contact_pair();
        seed_contact(&mut correction);
        correction.snap_slot(0);
        let mut poses = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        assert_eq!(poses[0], [0., 0., 0.]);
        assert!(poses[1][0] >= 1.);
        assert!(poses[1][0] <= 1.1 + 1e-5);

        let mut recovered = contact_pair();
        recovered.correct::<Xyz>(
            &[[0.4, 0., 0.], [1.1, 0., 0.]],
            &[[0., 0., 0.], [1., 0., 0.]],
        );
        recovered.correct::<Xyz>(&[[0., 0., 0.], [1., 0., 0.]], &[[5., 0., 0.], [1., 0., 0.]]);
        let mut poses = [[5., 0., 0.], [1., 0., 0.], Xyz::EMPTY, Xyz::EMPTY];
        recovered.apply::<Xyz>(&mut poses, 1. / 60.);
        assert_eq!(poses[0], [5., 0., 0.]);
        assert!(poses[1][0] >= 1.);
        assert!(poses[1][0] <= 1.1 + 1e-5);
    }

    #[test]
    fn reset_clears_pairs_and_residuals() {
        let mut correction = contact_pair();
        seed_contact(&mut correction);
        correction.clear();
        let mut poses = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        assert_eq!(poses[0], [0., 0., 0.]);
        assert_eq!(poses[1], [1., 0., 0.]);
        assert_eq!(poses[2], [0., 2.6, 0.]);

        seed_contact(&mut correction);
        let mut poses = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        correction.apply::<Xyz>(&mut poses, 1. / 60.);
        assert!((poses[1][0] - poses[0][0]).abs() < 0.75);
    }

    #[test]
    fn dt_zero_holds_contact_pair_poses() {
        let mut correction = contact_pair();
        seed_contact(&mut correction);
        let mut first = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        correction.apply::<Xyz>(&mut first, 0.);
        let mut second = [[0., 0., 0.], [1., 0., 0.], [0., 2.6, 0.], Xyz::EMPTY];
        correction.apply::<Xyz>(&mut second, 0.);
        assert_eq!(first, second);
        assert!((first[0][0] - 0.4).abs() < 1e-6);
        assert!((first[1][0] - 1.1).abs() < 1e-6);
    }

    #[test]
    fn large_residuals_decay_faster_than_small() {
        let mut large = PoseCorrection::<4>::new(4., 0.05).with_correction_speed(8.);
        let mut small = PoseCorrection::<4>::new(4., 0.05).with_correction_speed(8.);
        large.set_contact_pairs(&[(0, 1)]);
        small.set_contact_pairs(&[(0, 1)]);
        large.correct::<Xyz>(
            &[[0.8, 0., 0.], [1.3, 0., 0.]],
            &[[0., 0., 0.], [1., 0., 0.]],
        );
        small.correct::<Xyz>(
            &[[0.1, 0., 0.], [1.04, 0., 0.]],
            &[[0., 0., 0.], [1., 0., 0.]],
        );

        let mut large_poses = [[0., 0., 0.], [1., 0., 0.], Xyz::EMPTY, Xyz::EMPTY];
        let mut small_poses = [[0., 0., 0.], [1., 0., 0.], Xyz::EMPTY, Xyz::EMPTY];
        large.apply::<Xyz>(&mut large_poses, 0.);
        small.apply::<Xyz>(&mut small_poses, 0.);
        let large_before = large_poses[0][0].abs() + (large_poses[1][0] - 1.).abs();
        let small_before = small_poses[0][0].abs() + (small_poses[1][0] - 1.).abs();

        large_poses = [[0., 0., 0.], [1., 0., 0.], Xyz::EMPTY, Xyz::EMPTY];
        small_poses = [[0., 0., 0.], [1., 0., 0.], Xyz::EMPTY, Xyz::EMPTY];
        large.apply::<Xyz>(&mut large_poses, 1. / 60.);
        small.apply::<Xyz>(&mut small_poses, 1. / 60.);
        let large_after = large_poses[0][0].abs() + (large_poses[1][0] - 1.).abs();
        let small_after = small_poses[0][0].abs() + (small_poses[1][0] - 1.).abs();
        assert!(large_before - large_after > small_before - small_after);
    }
}

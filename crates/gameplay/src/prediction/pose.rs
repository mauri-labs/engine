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
    max_distance: f32,
    decay_seconds: f32,
    correction_speed: Option<f32>,
}

impl<const SLOTS: usize> PoseCorrection<SLOTS> {
    pub fn new(max_distance: f32, decay_seconds: f32) -> Self {
        assert!(max_distance > 0. && (max_distance * max_distance).is_finite());
        assert!(decay_seconds.is_finite() && decay_seconds > 0.);
        Self {
            residual: [[0.; 3]; SLOTS],
            max_distance,
            decay_seconds,
            correction_speed: None,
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

    pub fn clear(&mut self) {
        self.residual.fill([0.; 3]);
    }

    /// Drop the residual for one slot. Out-of-range slots are ignored.
    pub fn snap_slot(&mut self, slot: usize) {
        if let Some(residual) = self.residual.get_mut(slot) {
            *residual = [0.; 3];
        }
    }

    /// Accumulate small corrections. A teleport or invalid pose clears the
    /// residual for that slot. Missing slots also lose their residual.
    pub fn correct<L: PoseLayout>(&mut self, old: &[L::Pose], new: &[L::Pose]) {
        let count = old.len().min(new.len()).min(SLOTS);
        self.residual[count..].fill([0.; 3]);
        let limit2 = self.max_distance * self.max_distance;
        for (residual, (old, new)) in self.residual.iter_mut().zip(old.iter().zip(new)) {
            let before = L::position(old);
            let after = L::position(new);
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
        let dt_ok = dt.is_finite() && dt > 0.;
        let decay = decay_factor(dt, self.decay_seconds);
        let max_move = if dt_ok {
            let step = speed * dt;
            if step.is_finite() && step > 0. {
                step
            } else {
                0.
            }
        } else {
            0.
        };
        for (residual, pose) in self.residual.iter_mut().zip(poses) {
            bound(residual, self.max_distance);
            let before = *residual;
            let mag = length(before);
            decay_residual(residual, decay);
            if mag.is_finite() && mag > 0. {
                let floor = if max_move > 0. {
                    (mag - max_move).max(0.)
                } else {
                    mag
                };
                let after = length(*residual);
                if !after.is_finite() || after < floor {
                    if floor <= 0. {
                        *residual = [0.; 3];
                    } else {
                        let scale = floor / mag;
                        residual[0] = before[0] * scale;
                        residual[1] = before[1] * scale;
                        residual[2] = before[2] * scale;
                    }
                }
            } else {
                *residual = [0.; 3];
            }
            if *residual != [0.; 3] {
                L::translate(pose, *residual);
            }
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
        correction.correct::<Xyz>(&[[0., 0., 0.], [2., 0., 0.]], &[[0.5, 0., 0.], [2., 0., 0.]]);
        let first = apply_slot(&mut correction, [0.5, 0., 0.], 0.);
        let second = apply_slot(&mut correction, [0.5, 0., 0.], 0.);
        assert!((first[0] - 0.).abs() < 1e-6);
        assert_eq!(first, second);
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
}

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
}

impl<const SLOTS: usize> PoseCorrection<SLOTS> {
    pub fn new(max_distance: f32, decay_seconds: f32) -> Self {
        assert!(max_distance > 0. && (max_distance * max_distance).is_finite());
        assert!(decay_seconds.is_finite() && decay_seconds > 0.);
        Self {
            residual: [[0.; 3]; SLOTS],
            max_distance,
            decay_seconds,
        }
    }

    pub fn clear(&mut self) {
        self.residual.fill([0.; 3]);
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
        let decay = if dt.is_finite() && dt > 0. {
            (-dt / self.decay_seconds).exp()
        } else {
            1.
        };
        for (residual, pose) in self.residual.iter_mut().zip(poses) {
            bound(residual, self.max_distance);
            if *residual != [0.; 3] {
                L::translate(pose, *residual);
            }
            for component in residual {
                let next = *component * decay;
                *component = if next.abs() >= 1e-6 { next } else { 0. };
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

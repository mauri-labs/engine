//! Planar listener sampling for spatial audio.

/// A listener on the plane. `right` is used as given, without normalizing.
#[derive(Clone, Copy, Debug)]
pub struct Listener2 {
    position: [f32; 2],
    velocity: [f32; 2],
    right: [f32; 2],
}

fn sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn dot(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}

impl Listener2 {
    pub fn new(position: [f32; 2], velocity: [f32; 2], right: [f32; 2]) -> Self {
        Self {
            position,
            velocity,
            right,
        }
    }

    /// Returns `[distance, pan, radial_speed]` for a source.
    ///
    /// `delta` points from the listener to the source. `pan` divides by
    /// `distance.max(2.0)` and `radial_speed` by `distance.max(1.0)`.
    /// Positive `radial_speed` means the source is moving away.
    pub fn sample(&self, position: [f32; 2], velocity: [f32; 2]) -> [f32; 3] {
        let delta = sub(position, self.position);
        let distance = delta[0].hypot(delta[1]);
        let relative = sub(velocity, self.velocity);
        [
            distance,
            dot(delta, self.right) / distance.max(2.0),
            dot(delta, relative) / distance.max(1.0),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: [f32; 3], expected: [f32; 3]) {
        for (a, e) in actual.into_iter().zip(expected) {
            assert!(
                (a - e).abs() <= 1e-5 * e.abs().max(1.0),
                "got {actual:?}, expected {expected:?}"
            );
        }
    }

    #[test]
    fn client_cpu_listener_is_copy_and_debug() {
        fn check<T: Copy + std::fmt::Debug>(_: T) {}
        let listener = Listener2::new([0.0; 2], [0.0; 2], [1.0, 0.0]);
        check(listener);
        assert_eq!(listener.sample([4.0, 0.0], [0.0; 2]), [4.0, 1.0, 0.0]);
    }

    #[test]
    fn client_cpu_listener_samples_offset_source() {
        // delta = (3, 4), relative velocity = (1, 3)
        let listener = Listener2::new([10.0, -2.0], [1.0, 2.0], [1.0, 0.0]);
        assert_close(listener.sample([13.0, 2.0], [2.0, 5.0]), [5.0, 0.6, 3.0]);
    }

    #[test]
    fn client_cpu_listener_signs() {
        let listener = Listener2::new([0.0; 2], [0.0; 2], [1.0, 0.0]);
        assert_eq!(listener.sample([-4.0, 0.0], [3.0, 0.0]), [4.0, -1.0, -3.0]);
        assert_eq!(listener.sample([0.0, 4.0], [3.0, 0.0]), [4.0, 0.0, 0.0]);
    }

    #[test]
    fn client_cpu_listener_subtracts_own_velocity() {
        let listener = Listener2::new([0.0; 2], [2.0, 1.0], [0.0, 1.0]);
        assert_eq!(listener.sample([4.0, 0.0], [0.0, 1.0]), [4.0, 0.0, -2.0]);
        assert_eq!(listener.sample([4.0, 0.0], [2.0, 1.0]), [4.0, 0.0, 0.0]);
    }

    #[test]
    fn client_cpu_listener_coincident_source() {
        let listener = Listener2::new([3.0, 7.0], [1.0, -1.0], [1.0, 0.0]);
        assert_eq!(listener.sample([3.0, 7.0], [5.0, 9.0]), [0.0, 0.0, 0.0]);
    }

    #[test]
    fn client_cpu_listener_near_field_floors() {
        let listener = Listener2::new([0.0; 2], [0.0; 2], [1.0, 0.0]);
        let v = [4.0, 0.0];
        assert_eq!(listener.sample([0.5, 0.0], v), [0.5, 0.25, 2.0]);
        assert_eq!(listener.sample([1.0, 0.0], v), [1.0, 0.5, 4.0]);
        assert_eq!(listener.sample([1.5, 0.0], v), [1.5, 0.75, 4.0]);
        assert_eq!(listener.sample([2.0, 0.0], v), [2.0, 1.0, 4.0]);
    }

    #[test]
    fn client_cpu_listener_uses_right_unnormalized() {
        let listener = Listener2::new([0.0; 2], [0.0; 2], [0.0, -3.0]);
        assert_eq!(listener.sample([0.0, 4.0], [0.0; 2]), [4.0, -3.0, 0.0]);
        let degenerate = Listener2::new([0.0; 2], [0.0; 2], [0.0; 2]);
        assert_eq!(degenerate.sample([4.0, 0.0], [1.0, 0.0]), [4.0, 0.0, 1.0]);
    }

    #[test]
    fn client_cpu_listener_hypot_avoids_overflow_and_underflow() {
        let listener = Listener2::new([0.0; 2], [0.0; 2], [1.0, 0.0]);
        assert_close(listener.sample([3e20, 4e20], [5.0, 0.0]), [5e20, 0.6, 3.0]);

        let [distance, pan, radial] = listener.sample([3e-25, 4e-25], [5.0, 0.0]);
        assert!((distance / 5e-25 - 1.0).abs() < 1e-5);
        assert!((pan / 1.5e-25 - 1.0).abs() < 1e-5);
        assert!((radial / 1.5e-24 - 1.0).abs() < 1e-5);
    }
}

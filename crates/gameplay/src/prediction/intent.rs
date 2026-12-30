//! Cautious short-horizon extrapolation of remote driving input.
//!
//! Axes are `[steer, gas, brake]`: steer and gas in `[-1, 1]`, brake in
//! `[0, 1]`. Each axis follows only a sustained, consistent trend. The
//! correction fades back to the last confirmed input within six ticks.

const STEER: usize = 0;
const GAS: usize = 1;
const LOWER: [f32; 3] = [-1.0, -1.0, 0.0];

/// Consecutive consistent steps required before extrapolating.
const SUSTAINED_STEPS: u8 = 3;
/// Smaller per-tick changes count as holding still.
const MIN_STEP: f32 = 0.001;
/// Larger per-tick changes count as abrupt and break the trend.
const MAX_STEP: f32 = 0.25;
/// Largest ratio between the fastest and slowest step of one trend.
const MAX_SPREAD: f32 = 2.0;
/// Cap on the extrapolated change per tick.
const MAX_RATE: f32 = 0.05;
/// Share of the remaining pedal travel a falling trend may consume.
const PEDAL_RELEASE: f32 = 0.5;
/// Gas magnitude at or below which coast braking engages
/// (`CoastBrake::brake` in `crates/vehicle/src/driver.rs`).
const GAS_COAST: f32 = 1e-4;
/// Smallest `f32` strictly above `GAS_COAST`.
const GAS_ACTIVE_MIN: f32 = f32::from_bits(GAS_COAST.to_bits() + 1);

/// Offset in units of `rate` for `ahead` in `1..=5`; later ticks hold the
/// baseline. Neighbouring entries differ by at most one.
const ENVELOPE: [f32; 5] = [0.8, 1.3, 1.4, 1.0, 0.5];
const PEAK: f32 = 1.4;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Trend {
    /// Signed slowest step of the current run.
    slow: f32,
    /// Magnitude of the fastest step of the current run.
    fast: f32,
    streak: u8,
    /// Signed per-tick rate used for projection; zero holds the baseline.
    rate: f32,
}

impl Trend {
    fn next(self, axis: usize, prev: f32, now: f32) -> Self {
        let step = now - prev;
        let size = step.abs();
        let crossed = (prev > 0.0 && now < 0.0) || (prev < 0.0 && now > 0.0);
        let edge = axis != STEER && (prev == 0.0 || now == 0.0);
        if !(MIN_STEP..=MAX_STEP).contains(&size) || crossed || edge {
            return Self::default();
        }

        let slow = self.slow.abs().min(size);
        let fast = self.fast.max(size);
        let consistent = self.streak > 0
            && prev != 0.0
            && (self.slow > 0.0) == (step > 0.0)
            && fast <= slow * MAX_SPREAD;
        let mut trend = if consistent {
            Self {
                slow: slow.copysign(step),
                fast,
                streak: (self.streak + 1).min(SUSTAINED_STEPS),
                rate: 0.0,
            }
        } else {
            Self {
                slow: step,
                fast: size,
                streak: 1,
                rate: 0.0,
            }
        };
        if trend.streak >= SUSTAINED_STEPS && now != 0.0 {
            trend.rate = projected_rate(axis, now, trend.slow);
        }
        trend
    }
}

/// Bound the rate so the whole envelope stays inside the allowed range.
fn projected_rate(axis: usize, base: f32, slow: f32) -> f32 {
    let falling = (base > 0.0) != (slow > 0.0);
    let room = if !falling {
        1.0 - base.abs()
    } else if axis == STEER {
        base.abs()
    } else if axis == GAS {
        // Stay above the coast-braking edge; hold once inside it.
        (base.abs() - GAS_COAST).max(0.0) * PEDAL_RELEASE
    } else {
        base.abs() * PEDAL_RELEASE
    };
    let rate = slow.abs().min(MAX_RATE).min(room / PEAK);
    if rate > 0.0 {
        rate.copysign(slow)
    } else {
        0.0
    }
}

/// Fixed-size trend tracker for one driver's confirmed input.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrivingIntent {
    base: [f32; 3],
    trends: [Trend; 3],
    primed: bool,
}

impl DrivingIntent {
    /// Record one confirmed tick. Any non-finite or out-of-range axis resets
    /// the tracker.
    pub fn observe(&mut self, axes: [f32; 3]) {
        let valid = axes
            .iter()
            .zip(LOWER)
            .all(|(&value, lower)| (lower..=1.0).contains(&value));
        if !valid {
            self.reset();
            return;
        }
        if self.primed {
            for axis in 0..3 {
                self.trends[axis] = self.trends[axis].next(axis, self.base[axis], axes[axis]);
            }
        }
        self.base = axes;
        self.primed = true;
    }

    /// Input expected `ahead` ticks (1-based) after the last confirmed one.
    /// From the sixth tick on, this is exactly the last confirmed input.
    pub fn predict(&self, ahead: usize) -> [f32; 3] {
        let Some(&weight) = ahead.checked_sub(1).and_then(|i| ENVELOPE.get(i)) else {
            return self.base;
        };
        std::array::from_fn(|axis| {
            let base = self.base[axis];
            let rate = self.trends[axis].rate;
            if rate == 0.0 {
                return base;
            }
            let value = base + rate * weight;
            // Guard against rounding onto the coast-braking edge.
            let floor = if axis == GAS && base.abs() > GAS_COAST {
                GAS_ACTIVE_MIN
            } else {
                0.0
            };
            if base > 0.0 {
                value.clamp(floor, 1.0)
            } else {
                value.clamp(-1.0, -floor)
            }
        })
    }

    /// Forget all observed input.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fed(samples: impl IntoIterator<Item = [f32; 3]>) -> DrivingIntent {
        let mut intent = DrivingIntent::default();
        for sample in samples {
            intent.observe(sample);
        }
        intent
    }

    fn ramp(axis: usize, start: f32, step: f32, steps: usize) -> DrivingIntent {
        fed((0..=steps).map(|i| {
            let mut axes = [0.0; 3];
            axes[axis] = start + step * i as f32;
            axes
        }))
    }

    fn assert_held(intent: &DrivingIntent, expected: [f32; 3]) {
        for ahead in 1..=8 {
            assert_eq!(intent.predict(ahead), expected, "ahead {ahead}");
        }
    }

    #[test]
    fn stable_input_is_held() {
        assert_held(&DrivingIntent::default(), [0.0; 3]);
        let axes = [0.3, -0.6, 0.2];
        assert_held(&fed([axes; 10]), axes);
    }

    #[test]
    fn sustained_ramp_extrapolates_then_decays_to_baseline() {
        let intent = ramp(0, 0.1, 0.02, 5);
        let base = 0.1 + 0.02 * 5.0;
        let offsets: [f32; 5] = std::array::from_fn(|i| intent.predict(i + 1)[0] - base);
        assert!(offsets.iter().all(|&o| o > 0.0));
        assert!(offsets[4] < offsets[2]);
        for ahead in [0, 6, 7, usize::MAX] {
            assert_eq!(intent.predict(ahead), [base, 0.0, 0.0]);
        }

        let falling = ramp(2, 0.9, -0.03, 5);
        assert!(falling.predict(1)[2] < 0.9 - 0.03 * 5.0);
    }

    #[test]
    fn short_or_uneven_trends_are_held() {
        assert_held(&ramp(0, 0.1, 0.02, 2), [0.1 + 0.02 * 2.0, 0.0, 0.0]);
        let uneven = [0.1, 0.11, 0.2, 0.21, 0.3].map(|s| [s, 0.0, 0.0]);
        assert_held(&fed(uneven), [0.3, 0.0, 0.0]);
    }

    #[test]
    fn rates_and_range_are_bounded() {
        for (start, step) in [(-0.9, 0.2), (0.4, 0.1), (0.95, 0.01)] {
            let intent = ramp(0, start, step, 5);
            let mut prev = intent.predict(0)[0];
            for ahead in 1..=6 {
                let value = intent.predict(ahead)[0];
                assert!((value - prev).abs() <= MAX_RATE + 1e-5);
                assert!((-1.0..=1.0).contains(&value));
                prev = value;
            }
        }
        assert_held(&ramp(1, 0.5, 0.125, 4), [0.0, 1.0, 0.0]);
    }

    #[test]
    fn abrupt_turn_is_held() {
        let mut intent = fed([[0.0; 3]; 5]);
        intent.observe([1.0, 0.0, 0.0]);
        assert_held(&intent, [1.0, 0.0, 0.0]);

        let mut intent = ramp(0, 0.1, 0.02, 5);
        intent.observe([0.9, 0.0, 0.0]);
        assert_held(&intent, [0.9, 0.0, 0.0]);
    }

    #[test]
    fn abrupt_release_is_held() {
        for axis in 0..3 {
            let mut intent = ramp(axis, 0.5, 0.03, 5);
            intent.observe([0.0; 3]);
            assert_held(&intent, [0.0; 3]);
        }
    }

    #[test]
    fn reversal_is_held() {
        for axis in 0..2 {
            let mut intent = ramp(axis, 0.3, 0.03, 5);
            let mut axes = [0.0; 3];
            axes[axis] = -0.5;
            intent.observe(axes);
            assert_held(&intent, axes);

            let mut intent = ramp(axis, 0.3, 0.03, 5);
            axes[axis] = 0.42;
            intent.observe(axes);
            assert_held(&intent, axes);
        }
    }

    #[test]
    fn never_invents_reversal_or_pedal_edges() {
        for axis in 0..3 {
            for sign in [1.0, -1.0] {
                if axis == 2 && sign < 0.0 {
                    continue;
                }
                let intent = ramp(axis, sign * 0.21, -sign * 0.05, 4);
                for ahead in 1..=6 {
                    let value = intent.predict(ahead)[axis] * sign;
                    assert!(value >= 0.0);
                    if axis != STEER {
                        assert!(value > 0.0);
                    }
                }
            }
        }
        // An observed press does not count toward a pedal trend.
        assert_held(&ramp(1, 0.0, 0.05, 3), [0.0, 0.05 * 3.0, 0.0]);
        assert_held(&ramp(2, 0.0, 0.05, 3), [0.0, 0.0, 0.05 * 3.0]);
    }

    fn falling_gas(sign: f32, end: f32) -> DrivingIntent {
        fed([0.006, 0.004, 0.002, 0.0].map(|d| [0.0, sign * (end + d), 0.0]))
    }

    fn assert_gas_stays_active(intent: &DrivingIntent, sign: f32) {
        for ahead in 1..=6 {
            let gas = intent.predict(ahead)[GAS];
            assert!(gas.abs() > 1e-4, "ahead {ahead}: {gas}");
            assert!(gas * sign > 1e-4, "ahead {ahead}: {gas}");
        }
    }

    #[test]
    fn falling_forward_gas_avoids_coast_edge() {
        let trend = [0.00615, 0.00415, 0.00215, 0.00015].map(|g| [0.0, g, 0.0]);
        let intent = fed(trend);
        assert!(intent.predict(3)[GAS] < 0.00015);
        assert_gas_stays_active(&intent, 1.0);
    }

    #[test]
    fn falling_reverse_gas_avoids_coast_edge() {
        let trend = [-0.00615, -0.00415, -0.00215, -0.00015].map(|g| [0.0, g, 0.0]);
        let intent = fed(trend);
        assert!(intent.predict(3)[GAS] > -0.00015);
        assert_gas_stays_active(&intent, -1.0);
    }

    #[test]
    fn gas_coast_edge_survives_rounding() {
        for sign in [1.0, -1.0] {
            for ulps in 1..=64 {
                let end = f32::from_bits(GAS_COAST.to_bits() + ulps);
                let mut intent = falling_gas(sign, end);
                assert_gas_stays_active(&intent, sign);
                // An oversized rate must still be caught by the guard.
                intent.trends[GAS].rate = -sign * MAX_RATE;
                assert_gas_stays_active(&intent, sign);
            }
            for end in [GAS_COAST, 0.00005] {
                assert_held(&falling_gas(sign, end), [0.0, sign * end, 0.0]);
            }
        }
    }

    #[test]
    fn invalid_input_resets() {
        let invalid = [
            [f32::NAN, 0.0, 0.0],
            [0.0, f32::INFINITY, 0.0],
            [0.0, 0.0, f32::NEG_INFINITY],
            [1.5, 0.0, 0.0],
            [0.0, -1.5, 0.0],
            [0.0, 0.0, -0.1],
        ];
        for axes in invalid {
            let mut intent = ramp(0, 0.1, 0.02, 5);
            intent.observe(axes);
            assert_eq!(intent, DrivingIntent::default());
            assert_held(&intent, [0.0; 3]);
            intent.observe([0.3, 0.0, 0.0]);
            assert_held(&intent, [0.3, 0.0, 0.0]);
        }
    }

    #[test]
    fn reset_forgets_trend() {
        let mut intent = ramp(0, 0.1, 0.02, 5);
        intent.reset();
        assert_held(&intent, [0.0; 3]);
    }
}

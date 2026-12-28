//! Game-agnostic graphics quality: device tier and runtime auto adjustment.

use std::collections::VecDeque;

const WINDOW_MS: f64 = 3000.0;
const WARM_MS: f64 = 1000.0;
const SPAN_MS: f64 = 2800.0;
const DROP_WARM_MS: f64 = 1300.0;
const DROP_SPAN_MS: f64 = 1100.0;
const COOL_MS: f64 = 2500.0;
const GAP_MS: f64 = 250.0;
const GOOD_MS: f64 = 15000.0;
const PROBE_MS: f64 = 10000.0;
const BLOCK_MS: f64 = 20000.0;
const DEFAULT_CORES: u32 = 4;
const DEFAULT_MEMORY: f32 = 4.0;
const DEFAULT_PIXELS: u32 = 921_600;
const STARTUP_WARM_FRAMES: u32 = 3;
const STARTUP_MIN_MS: f64 = 400.0;
const STARTUP_MAX_MS: f64 = 650.0;
const STARTUP_KEEP_MS: f64 = 1000.0 / 45.0;
const STARTUP_DROP2_MS: f64 = 1000.0 / 28.0;
const STARTUP_MIN_SAMPLES: usize = 8;

/// Map hardware hints to a quality tier: 0 low, 1 medium, 2 high.
pub fn device_quality(cores: u32, memory: f32, touch: bool, pixels: u32, webgpu: bool) -> u8 {
    let c = if cores == 0 { DEFAULT_CORES } else { cores };
    let m = if !memory.is_finite() || memory == 0.0 {
        DEFAULT_MEMORY
    } else {
        memory
    };
    let p = if pixels == 0 { DEFAULT_PIXELS } else { pixels };
    if c <= 2 || m <= 2.0 || (p >= 4_000_000 && c < 8) || (touch && c < 4) {
        return 0;
    }
    if touch && (c < 6 || m < 4.0 || !webgpu) {
        return if c >= 4 && m >= 3.0 { 1 } else { 0 };
    }
    if (webgpu || c >= 8) && c >= 6 && m >= 4.0 && p <= 2_200_000 && !(touch && m < 6.0) {
        return 2;
    }
    1
}

/// Runtime quality stepper. Idle frames and long gaps reset the sample window
/// without clearing failed-upgrade hysteresis.
#[derive(Clone, Debug)]
pub struct AutoQuality {
    times: VecDeque<f64>,
    block_until: [f64; 3],
    fails: [u32; 3],
    last: f64,
    warm_at: f64,
    good_ms: f64,
    cool_until: f64,
    probe_at: f64,
    probe_q: i8,
}

impl Default for AutoQuality {
    fn default() -> Self {
        Self {
            times: VecDeque::new(),
            block_until: [0.0; 3],
            fails: [0; 3],
            last: 0.0,
            warm_at: 0.0,
            good_ms: 0.0,
            cool_until: 0.0,
            probe_at: 0.0,
            probe_q: -1,
        }
    }
}

impl AutoQuality {
    fn reset(&mut self, now: f64) {
        self.times.clear();
        self.warm_at = now;
        self.good_ms = 0.0;
        self.last = now;
    }

    fn window_fps(&self, now_ms: f64) -> Option<f64> {
        let oldest = *self.times.front()?;
        let span = now_ms - oldest;
        Some(if span > 0.0 {
            ((self.times.len() - 1) as f64 * 1000.0) / span
        } else {
            60.0
        })
    }

    fn drop_tier(&mut self, now_ms: f64, q: u8) -> u8 {
        if self.probe_q == q as i8 && now_ms - self.probe_at < PROBE_MS {
            let i = q as usize;
            self.fails[i] += 1;
            let exp = self.fails[i].saturating_sub(1).min(3);
            let mul = (1u32 << exp).min(8);
            self.block_until[i] = now_ms + BLOCK_MS * f64::from(mul);
        }
        self.probe_q = -1;
        self.cool_until = now_ms + COOL_MS;
        self.reset(now_ms);
        q - 1
    }

    /// Advance one frame. `q` is the current tier, `active` means the game is
    /// being driven. Returns the (possibly changed) tier in 0..=2.
    pub fn update(&mut self, now_ms: f64, q: u8, active: bool) -> u8 {
        let q = q.min(2);

        if !active {
            self.reset(0.0);
            self.last = 0.0;
            return q;
        }

        let dt = if self.last != 0.0 {
            now_ms - self.last
        } else {
            0.0
        };
        if dt > GAP_MS {
            self.reset(now_ms);
            self.times.push_back(now_ms);
            return q;
        }

        self.last = now_ms;
        self.times.push_back(now_ms);
        while self.times.front().is_some_and(|&t| now_ms - t > WINDOW_MS) {
            self.times.pop_front();
        }
        if self.warm_at == 0.0 {
            self.warm_at = now_ms;
        }
        let Some(&oldest) = self.times.front() else {
            return q;
        };
        let span = now_ms - oldest;
        let Some(fps) = self.window_fps(now_ms) else {
            return q;
        };
        if now_ms < self.cool_until {
            return q;
        }

        // A recovered frame rate should veto a drop driven by stale samples
        // at the start of a long rolling window (e.g. after a failed upgrade).
        if fps < 45.0
            && q > 0
            && now_ms - self.warm_at >= DROP_WARM_MS
            && self.times.len() >= 6
            && span >= DROP_SPAN_MS
            && self
                .times
                .iter()
                .rev()
                .take_while(|&&t| now_ms - t < 800.)
                .count()
                < 36
        {
            return self.drop_tier(now_ms, q);
        }

        if now_ms - self.warm_at < WARM_MS || self.times.len() < 8 || span < SPAN_MS {
            return q;
        }

        if fps >= 57.0 {
            self.good_ms += if dt > 0.0 { dt } else { 16.0 };
        } else {
            self.good_ms = 0.0;
        }

        if self.good_ms >= GOOD_MS && q < 2 {
            let next = q + 1;
            if now_ms < self.block_until[next as usize] {
                return q;
            }
            self.probe_at = now_ms;
            self.probe_q = next as i8;
            self.cool_until = now_ms + COOL_MS;
            self.reset(now_ms);
            return next;
        }

        q
    }
}

/// One-shot startup calibration from consecutive rendered frames.
/// Call `sample` after assets are ready, in menu/countdown or a direct race.
/// Never promotes; may drop one or two tiers when the short window is slow.
#[derive(Debug, Default)]
pub struct StartupProbe {
    last_ms: Option<f64>,
    seen: u32,
    window_start: Option<f64>,
    durations: Vec<f64>,
    done: bool,
}

impl StartupProbe {
    fn restart(&mut self, now_ms: f64) {
        self.last_ms = Some(now_ms);
        self.seen = 1;
        self.window_start = None;
        self.durations.clear();
    }

    fn decide(&mut self, tier: u8) -> Option<u8> {
        let mut next = tier.min(2);
        if let Some(frame_ms) = median_frame_ms(&self.durations) {
            if frame_ms > STARTUP_DROP2_MS {
                next = next.saturating_sub(2);
            } else if frame_ms > STARTUP_KEEP_MS {
                next = next.saturating_sub(1);
            }
        }
        self.done = true;
        Some(next)
    }

    /// Feed one actually rendered frame. Returns `Some(final tier)` once.
    pub fn sample(&mut self, now_ms: f64, tier: u8) -> Option<u8> {
        if self.done || !now_ms.is_finite() {
            return None;
        }
        let Some(prev) = self.last_ms else {
            self.restart(now_ms);
            return None;
        };
        let dt = now_ms - prev;
        if !dt.is_finite() || dt <= 0.0 || dt > GAP_MS {
            self.restart(now_ms);
            return None;
        }
        self.last_ms = Some(now_ms);
        self.seen = self.seen.saturating_add(1);
        if self.seen <= STARTUP_WARM_FRAMES {
            return None;
        }
        if self.window_start.is_none() {
            self.window_start = Some(prev);
        }
        self.durations.push(dt);
        let elapsed = now_ms - self.window_start.unwrap_or(now_ms);
        if elapsed < STARTUP_MIN_MS {
            return None;
        }
        if elapsed < STARTUP_MAX_MS && self.durations.len() < STARTUP_MIN_SAMPLES {
            return None;
        }
        self.decide(tier)
    }

    /// True after the probe has returned its final tier.
    pub fn complete(&self) -> bool {
        self.done
    }
}

fn median_frame_ms(samples: &[f64]) -> Option<f64> {
    let mut values: Vec<f64> = samples
        .iter()
        .copied()
        .filter(|dt| dt.is_finite() && *dt > 0.0 && *dt <= GAP_MS)
        .collect();
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[values.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(
        auto: &mut AutoQuality,
        now: &mut f64,
        q: &mut u8,
        ms: f64,
        count: u32,
        running: bool,
    ) {
        for _ in 0..count {
            *now += ms;
            *q = auto.update(*now, *q, running);
        }
    }

    fn probe_frames(
        probe: &mut StartupProbe,
        now: &mut f64,
        dt: f64,
        count: u32,
        tier: u8,
    ) -> Option<u8> {
        let mut decided = None;
        for _ in 0..count {
            *now += dt;
            if let Some(next) = probe.sample(*now, tier) {
                decided = Some(next);
            }
        }
        decided
    }

    #[test]
    fn device_quality_matches_js_tiers() {
        assert_eq!(device_quality(2, 2.0, true, 921_600, false), 0);
        assert_eq!(device_quality(8, 8.0, false, 921_600, true), 2);
        assert_eq!(device_quality(4, 4.0, false, 921_600, false), 1);
        assert_eq!(device_quality(8, 8.0, false, 921_600, false), 2);
        assert_eq!(device_quality(4, 4.0, true, 921_600, false), 1);
        assert_eq!(device_quality(4, 2.5, true, 921_600, true), 0);
        assert_eq!(device_quality(6, 4.0, true, 921_600, true), 1);
        assert_eq!(device_quality(6, 6.0, true, 921_600, true), 2);
        assert_eq!(device_quality(6, 8.0, false, 4_000_000, false), 0);
        assert_eq!(device_quality(0, 0.0, false, 0, false), 1);
        assert_eq!(device_quality(1, 8.0, false, 921_600, true), 0);
        assert_eq!(device_quality(3, 8.0, true, 921_600, true), 0);
    }

    #[test]
    fn auto_quality_ignores_gaps_idle_and_backs_off() {
        let mut auto = AutoQuality::default();
        let mut now = 10.0;
        let mut q = 2;
        frames(&mut auto, &mut now, &mut q, 40.0, 20, true);
        frames(&mut auto, &mut now, &mut q, 1200.0, 1, true);
        frames(&mut auto, &mut now, &mut q, 40.0, 20, true);
        assert_eq!(q, 2);
        frames(&mut auto, &mut now, &mut q, 40.0, 20, true);
        assert_eq!(q, 1);
        frames(&mut auto, &mut now, &mut q, 16.67, 1500, false);
        assert_eq!(q, 1);
        frames(&mut auto, &mut now, &mut q, 16.67, 1120, true);
        assert_eq!(q, 2);
        frames(&mut auto, &mut now, &mut q, 36.0, 99, true);
        assert_eq!(q, 1);
        frames(&mut auto, &mut now, &mut q, 16.67, 1050, true);
        assert_eq!(q, 1);
    }

    #[test]
    fn clamps_quality_and_holds_low_tier() {
        let mut auto = AutoQuality::default();
        assert_eq!(auto.update(16.0, 9, false), 2);
        let mut now = 0.0;
        let mut q = 0;
        frames(&mut auto, &mut now, &mut q, 40.0, 200, true);
        assert_eq!(q, 0);
    }

    #[test]
    fn upgrade_requires_fifteen_seconds_at_high_fps() {
        let mut auto = AutoQuality::default();
        let mut now = 0.0;
        let mut q = 1;
        frames(&mut auto, &mut now, &mut q, 16.67, 900, true);
        assert_eq!(q, 1);
        frames(&mut auto, &mut now, &mut q, 16.67, 200, true);
        assert_eq!(q, 2);
    }

    #[test]
    fn cooldown_holds_tier_after_a_change() {
        let mut auto = AutoQuality::default();
        let mut now = 0.0;
        let mut q = 2;
        frames(&mut auto, &mut now, &mut q, 40.0, 50, true);
        assert_eq!(q, 1);
        let dropped_at = now;
        frames(&mut auto, &mut now, &mut q, 40.0, 20, true);
        assert_eq!(q, 1);
        assert!(now - dropped_at < COOL_MS + 40.0 * 20.0);
    }

    #[test]
    fn auto_quality_drops_after_about_1_3s_including_severe() {
        let mut auto = AutoQuality::default();
        let mut now = 0.0;
        let mut q = 2;
        frames(&mut auto, &mut now, &mut q, 40.0, 25, true);
        assert_eq!(q, 2);
        frames(&mut auto, &mut now, &mut q, 40.0, 15, true);
        assert_eq!(q, 1);

        let mut severe = AutoQuality::default();
        let mut now = 0.0;
        let mut q = 2;
        frames(&mut severe, &mut now, &mut q, 80.0, 12, true);
        assert_eq!(q, 2);
        frames(&mut severe, &mut now, &mut q, 80.0, 8, true);
        assert_eq!(q, 1);
    }

    #[test]
    fn startup_probe_keeps_tier_on_fast_frames_and_never_promotes() {
        let mut probe = StartupProbe::default();
        assert!(!probe.complete());
        let mut now = 0.0;
        assert_eq!(probe_frames(&mut probe, &mut now, 16.67, 8, 1), None);
        assert!(!probe.complete());
        let decided = probe_frames(&mut probe, &mut now, 16.67, 40, 1);
        assert_eq!(decided, Some(1));
        assert!(probe.complete());
        assert_eq!(probe.sample(now + 16.67, 1), None);
        assert!(now >= 400.0);
        assert!(now <= 900.0);
    }

    #[test]
    fn startup_probe_drops_one_or_two_when_slow() {
        let mut probe = StartupProbe::default();
        let mut now = 0.0;
        let decided = probe_frames(&mut probe, &mut now, 28.0, 30, 2);
        assert_eq!(decided, Some(1));

        let mut severe = StartupProbe::default();
        let mut now = 0.0;
        let decided = probe_frames(&mut severe, &mut now, 48.0, 20, 2);
        assert_eq!(decided, Some(0));

        let mut low = StartupProbe::default();
        let mut now = 0.0;
        let decided = probe_frames(&mut low, &mut now, 48.0, 20, 0);
        assert_eq!(decided, Some(0));
    }

    #[test]
    fn startup_probe_ignores_outliers_and_resets_long_gaps() {
        let mut probe = StartupProbe::default();
        let mut now = 0.0;
        for _ in 0..4 {
            now += 16.67;
            assert_eq!(probe.sample(now, 2), None);
        }
        now += 90.0;
        assert_eq!(probe.sample(now, 2), None);
        let decided = probe_frames(&mut probe, &mut now, 16.67, 40, 2);
        assert_eq!(decided, Some(2));

        let mut gap = StartupProbe::default();
        let mut now = 0.0;
        assert_eq!(probe_frames(&mut gap, &mut now, 48.0, 10, 2), None);
        now += 400.0;
        assert_eq!(gap.sample(now, 2), None);
        assert!(!gap.complete());
        let decided = probe_frames(&mut gap, &mut now, 16.67, 50, 2);
        assert_eq!(decided, Some(2));
        assert!(gap.complete());
    }
}

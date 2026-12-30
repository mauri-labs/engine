pub const FIXED_SECONDS: f64 = 1. / 60.;

#[derive(Default)]
pub struct FixedClock {
    remainder: f64,
}

impl FixedClock {
    /// Accumulate one presentation frame. Eight simulation steps bound catch-up work.
    pub fn advance(&mut self, seconds: f64) -> u32 {
        if !seconds.is_finite() {
            return 0;
        }
        self.remainder += seconds.clamp(0., 8. * FIXED_SECONDS);
        let steps = ((self.remainder + 1.0e-12) / FIXED_SECONDS).floor() as u32;
        self.remainder = (self.remainder - f64::from(steps) * FIXED_SECONDS).max(0.);
        steps
    }
    pub fn alpha(&self) -> f32 {
        (self.remainder / FIXED_SECONDS) as f32
    }
    pub fn reset(&mut self) {
        self.remainder = 0.;
    }
}

pub const DT: f32 = FIXED_SECONDS as f32;

const NS_PER_SEC: u64 = 1_000_000_000;
const TICK_HZ: u64 = 60;
const MAX_CATCH_UP: u32 = 8;

/// One externally driven 60 Hz presentation batch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StepBatch {
    /// First simulation tick in this batch, numbered from 1.
    pub first_tick: u64,
    /// Simulated steps this frame, at most eight.
    pub steps: u32,
    /// Fractional tick phase in `[0, 1)`.
    pub alpha: f32,
    /// Whole ticks dropped after the catch-up cap.
    pub skipped: u64,
}

/// Absolute-time 60 Hz session clock. Independent of [`FixedClock`].
#[derive(Clone, Debug, Default)]
pub struct SessionClock {
    last_ns: u64,
    anchored: bool,
    paused: bool,
    rebase: bool,
    /// Last completed timeline tick. Zero means none have run.
    tick: u64,
    /// `(elapsed_ns * 60) % 1_000_000_000`, the leftover tick phase.
    frac: u64,
}

impl SessionClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// Consume absolute monotonic nanoseconds. The first sample only anchors.
    pub fn advance(&mut self, now_ns: u64) -> StepBatch {
        if self.paused {
            return self.batch(0, 0);
        }
        if !self.anchored || self.rebase {
            self.last_ns = now_ns;
            self.anchored = true;
            self.rebase = false;
            return self.batch(0, 0);
        }
        if now_ns <= self.last_ns {
            return self.batch(0, 0);
        }
        let delta = now_ns - self.last_ns;
        self.last_ns = now_ns;
        let numer = u128::from(self.frac) + u128::from(delta) * u128::from(TICK_HZ);
        let available = numer / u128::from(NS_PER_SEC);
        self.frac = (numer % u128::from(NS_PER_SEC)) as u64;
        let steps = available
            .min(u128::from(MAX_CATCH_UP))
            .min(u128::from(u64::MAX - self.tick)) as u32;
        let skipped = (available - u128::from(steps)).min(u128::from(u64::MAX)) as u64;
        let first_tick = self.tick.saturating_add(1);
        self.tick = self.tick.saturating_add(u64::from(steps));
        StepBatch {
            first_tick,
            steps,
            alpha: self.alpha(),
            skipped,
        }
    }

    pub fn alpha(&self) -> f32 {
        ((self.frac as f64 / NS_PER_SEC as f64) as f32).min(1.0_f32.next_down())
    }

    pub fn tick(&self) -> u64 {
        self.tick
    }

    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// Unpause at `now_ns` without catching up the paused interval.
    pub fn resume(&mut self, now_ns: u64) {
        self.paused = false;
        self.last_ns = now_ns;
        self.anchored = true;
        self.rebase = false;
    }

    /// Jump the 1-based timeline to `tick` for network resync. Phase clears.
    pub fn restore(&mut self, tick: u64) {
        self.tick = tick;
        self.frac = 0;
        self.rebase = true;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn batch(&self, steps: u32, skipped: u64) -> StepBatch {
        StepBatch {
            first_tick: self.tick.saturating_add(1),
            steps,
            alpha: self.alpha(),
            skipped,
        }
    }
}

/// Throttle for periodic work. Fires at most once per call.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cadence {
    started: bool,
    elapsed: f64,
}

impl Cadence {
    /// Advance by `dt` seconds and report whether work is due.
    ///
    /// The first call after creation or [`reset`](Self::reset) is always due
    /// and starts the interval. Later calls carry the fractional remainder and
    /// drop whole missed periods, so a hitch never causes a burst. Negative or
    /// non-finite `dt` counts as zero, and a non-positive `period` is due on
    /// every call.
    pub fn due(&mut self, dt: f32, period: f32) -> bool {
        if !self.started {
            self.started = true;
            self.elapsed = 0.;
            return true;
        }
        if period <= 0. {
            self.elapsed = 0.;
            return true;
        }
        if dt.is_finite() && dt > 0. {
            self.elapsed += f64::from(dt);
        }
        let period = f64::from(period);
        if self.elapsed >= period {
            self.elapsed %= period;
            true
        } else {
            false
        }
    }

    /// Forget elapsed time so the next call to [`due`](Self::due) fires.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[test]
fn client_cpu_cadence_fires_immediately_then_on_period() {
    let mut cadence = Cadence::default();
    assert!(cadence.due(0., 1.));
    assert!(!cadence.due(0., 1.));
    assert!(!cadence.due(0.5, 1.));
    assert!(!cadence.due(0.25, 1.));
    assert!(cadence.due(0.25, 1.));
    assert!(!cadence.due(0.75, 1.));
    assert!(cadence.due(0.25, 1.));
}

#[test]
fn client_cpu_cadence_carries_fractional_remainder() {
    let mut cadence = Cadence::default();
    assert!(cadence.due(0., 1.));
    assert!(!cadence.due(0.75, 1.));
    assert!(cadence.due(0.75, 1.)); // 0.5 carried
    assert!(!cadence.due(0.25, 1.));
    assert!(cadence.due(0.25, 1.));

    // Twenty seconds in 0.625 s steps yields exactly twenty firings.
    let fired = (0..32).filter(|_| cadence.due(0.625, 1.)).count();
    assert_eq!(fired, 20);
}

#[test]
fn client_cpu_cadence_does_not_burst_after_hitch() {
    let mut cadence = Cadence::default();
    assert!(cadence.due(0., 0.5));
    assert!(cadence.due(100., 0.5));
    for _ in 0..8 {
        assert!(!cadence.due(0., 0.5));
    }
    assert!(!cadence.due(0.25, 0.5));
    assert!(cadence.due(0.25, 0.5));

    assert!(cadence.due(f32::MAX, 0.5));
    assert!(!cadence.due(0., 0.5));
    assert!(!cadence.due(0.25, 0.5));
    assert!(cadence.due(0.25, 0.5));
}

#[test]
fn client_cpu_cadence_reset_rearms_and_clears_elapsed() {
    let mut cadence = Cadence::default();
    cadence.reset();
    assert!(cadence.due(0., 1.));
    assert!(!cadence.due(0.75, 1.));
    cadence.reset();
    assert!(cadence.due(0., 1.));
    assert!(!cadence.due(0.75, 1.));
    assert!(cadence.due(0.25, 1.));
}

#[test]
fn client_cpu_cadence_ignores_invalid_dt() {
    let mut cadence = Cadence::default();
    assert!(cadence.due(0., 1.));
    assert!(!cadence.due(0.5, 1.));
    for dt in [-1., -0., f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!cadence.due(dt, 1.));
    }
    assert!(!cadence.due(0.25, 1.));
    assert!(cadence.due(0.25, 1.));
}

#[test]
fn client_cpu_cadence_handles_extreme_and_changing_periods() {
    let mut cadence = Cadence::default();
    assert!(cadence.due(0., 1.));
    for period in [0., -1.] {
        assert!(cadence.due(0., period));
        assert!(cadence.due(0.5, period));
    }
    assert!(!cadence.due(0.75, 1.));
    // Shrinking the period below the elapsed time fires once.
    assert!(cadence.due(0., 0.25));
    assert!(!cadence.due(0., 0.25));

    assert!(!cadence.due(10., f32::INFINITY));
    assert!(!cadence.due(0., f32::NAN));
    assert!(cadence.due(0., 1.));

    cadence.reset();
    assert!(cadence.due(0., f32::MAX));
    assert!(!cadence.due(f32::MAX / 2., f32::MAX));
    assert!(cadence.due(f32::MAX, f32::MAX));
    assert!(!cadence.due(0., f32::MAX));

    let tiny = f32::MIN_POSITIVE;
    cadence.reset();
    assert!(cadence.due(0., tiny));
    assert!(cadence.due(f32::MAX, tiny));
    assert!(!cadence.due(0., tiny));
}

#[test]
fn client_cpu_cadence_is_copy_and_debug() {
    fn assert_traits<T: Copy + std::fmt::Debug + Default>() {}
    assert_traits::<Cadence>();
    let mut cadence = Cadence::default();
    assert!(cadence.due(0., 1.));
    let mut copy = cadence;
    assert!(copy.due(1., 1.));
    assert!(!cadence.due(0.5, 1.));
    assert!(!copy.due(0.5, 1.));
}

#[test]
fn fixed_rate_survives_frame_changes_and_caps_stalls() {
    for fps in [30, 60, 90, 120] {
        let mut clock = FixedClock::default();
        assert_eq!(
            (0..fps)
                .map(|_| clock.advance(1. / fps as f64))
                .sum::<u32>(),
            60
        );
        assert_eq!(clock.advance(f64::NAN), 0);
        assert_eq!(clock.advance(15.), 8);
        clock.reset();
        assert_eq!(clock.alpha(), 0.);
    }
}

#[cfg(test)]
fn drive(clock: &mut SessionClock, stamps: &[u64]) -> (u32, u64) {
    let mut steps = 0u32;
    let mut skipped = 0u64;
    for &now in stamps {
        let batch = clock.advance(now);
        assert!(batch.steps <= 8);
        assert!(batch.alpha >= 0.0 && batch.alpha < 1.0);
        steps += batch.steps;
        skipped += batch.skipped;
    }
    (steps, skipped)
}

#[cfg(test)]
fn even_stamps(fps: u64, frames: u64) -> Vec<u64> {
    (0..=frames)
        .map(|i| i.saturating_mul(NS_PER_SEC) / fps)
        .collect()
}

#[test]
fn session_clock_holds_sixty_hertz_across_30_60_120_and_irregular_frames() {
    for fps in [30, 60, 120] {
        let mut clock = SessionClock::new();
        let stamps = even_stamps(fps, fps);
        let first = clock.advance(stamps[0]);
        assert_eq!(first.steps, 0);
        assert_eq!(first.skipped, 0);
        assert_eq!(first.first_tick, 1);
        let (steps, skipped) = drive(&mut clock, &stamps[1..]);
        assert_eq!(skipped, 0);
        assert_eq!(steps, 60);
        assert_eq!(clock.tick(), 60);
    }

    let mut clock = SessionClock::new();
    let irregular = [
        0,
        4_000_000,
        19_000_000,
        21_500_000,
        40_000_000,
        73_000_000,
        90_000_000,
        140_000_000,
        210_000_000,
        333_333_333,
        430_000_000,
        520_000_000,
        610_000_000,
        700_000_000,
        790_000_000,
        880_000_000,
        950_000_000,
        1_000_000_000,
    ];
    let first = clock.advance(irregular[0]);
    assert_eq!(first.steps, 0);
    let (steps, skipped) = drive(&mut clock, &irregular[1..]);
    assert_eq!(skipped, 0);
    assert_eq!(steps, 60);
    assert_eq!(clock.tick(), 60);
}

#[test]
fn session_clock_caps_stalls_and_reports_skipped_steps() {
    let mut clock = SessionClock::new();
    assert_eq!(clock.advance(0).steps, 0);
    let stall = clock.advance(NS_PER_SEC);
    assert_eq!(stall.steps, 8);
    assert_eq!(stall.skipped, 52);
    assert_eq!(stall.first_tick, 1);
    assert_eq!(clock.tick(), 8);
    assert!(stall.alpha < 1.0);

    let mut clock = SessionClock::new();
    clock.advance(0);
    clock.advance(8_333_333);
    let phase = clock.alpha();
    assert!(phase > 0.4 && phase < 0.6);
    let stall = clock.advance(8_333_333 + NS_PER_SEC);
    assert_eq!(stall.steps, 8);
    assert_eq!(stall.skipped, 52);
    assert_eq!(stall.first_tick, 1);
    assert!((clock.alpha() - phase).abs() < 1.0e-5);
}

#[test]
fn session_clock_ignores_repeated_and_stale_time() {
    let mut clock = SessionClock::new();
    clock.advance(1_000);
    let stepped = clock.advance(1_000 + 16_666_667);
    assert_eq!(stepped.steps, 1);
    let tick = clock.tick();
    let alpha = clock.alpha();

    let repeated = clock.advance(1_000 + 16_666_667);
    assert_eq!(repeated.steps, 0);
    assert_eq!(repeated.skipped, 0);
    assert_eq!(clock.tick(), tick);
    assert_eq!(clock.alpha(), alpha);

    let stale = clock.advance(1_000);
    assert_eq!(stale.steps, 0);
    assert_eq!(clock.tick(), tick);
    assert_eq!(clock.alpha(), alpha);

    let again = clock.advance(1_000 + 16_666_667 + 16_666_667);
    assert_eq!(again.steps, 1);
    assert_eq!(again.first_tick, tick + 1);
}

#[test]
fn session_clock_reset_pause_resume_and_restore() {
    let mut clock = SessionClock::new();
    clock.advance(0);
    clock.advance(16_666_667);
    assert_eq!(clock.tick(), 1);
    clock.reset();
    assert_eq!(clock.tick(), 0);
    assert_eq!(clock.alpha(), 0.0);
    let anchored = clock.advance(50);
    assert_eq!(anchored.steps, 0);
    assert_eq!(anchored.first_tick, 1);
    assert_eq!(clock.advance(50 + 16_666_667).steps, 1);

    clock.advance(50 + 33_333_334);
    let tick = clock.tick();
    clock.pause();
    let paused = clock.advance(50 + NS_PER_SEC);
    assert_eq!(paused.steps, 0);
    assert_eq!(clock.tick(), tick);
    clock.resume(50 + NS_PER_SEC);
    let after = clock.advance(50 + NS_PER_SEC + 16_666_667);
    assert_eq!(after.steps, 1);
    assert_eq!(after.skipped, 0);
    assert_eq!(after.first_tick, tick + 1);

    clock.restore(100);
    assert_eq!(clock.tick(), 100);
    assert_eq!(clock.alpha(), 0.0);
    let sync = clock.advance(20 * NS_PER_SEC);
    assert_eq!(sync.steps, 0);
    assert_eq!(sync.first_tick, 101);
    let next = clock.advance(20 * NS_PER_SEC + 16_666_667);
    assert_eq!(next.first_tick, 101);
    assert_eq!(next.steps, 1);
    assert_eq!(clock.tick(), 101);
}

#[test]
fn session_clock_survives_overflowing_timestamps() {
    let mut clock = SessionClock::new();
    let start = u64::MAX - 1_000;
    assert_eq!(clock.advance(start).steps, 0);
    let tiny = clock.advance(u64::MAX);
    assert_eq!(tiny.steps, 0);
    assert_eq!(tiny.skipped, 0);
    assert_eq!(clock.advance(u64::MAX).steps, 0);
    assert_eq!(clock.advance(start).steps, 0);

    clock.reset();
    clock.advance(0);
    let huge = clock.advance(u64::MAX);
    assert_eq!(huge.steps, 8);
    assert!(huge.skipped > 0);
    assert_eq!(huge.first_tick, 1);
    assert_eq!(clock.tick(), 8);

    clock.restore(u64::MAX - 2);
    clock.advance(0);
    let near_end = clock.advance(NS_PER_SEC);
    assert!(near_end.steps <= 8);
    assert!(clock.tick() >= u64::MAX - 2);
}

#[test]
fn phase_never_rounds_up_and_tick_numbers_do_not_repeat() {
    let mut clock = SessionClock::new();
    clock.advance(0);
    assert!(clock.advance(16_666_666).alpha < 1.);
    clock.restore(u64::MAX - 2);
    clock.advance(0);
    assert_eq!(clock.advance(NS_PER_SEC).steps, 2);
    assert_eq!(clock.advance(2 * NS_PER_SEC).steps, 0);
}

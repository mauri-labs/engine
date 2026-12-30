//! Deterministic local-input delay checks for optional branch prediction.
use mauri_gameplay::prediction::{
    translate_xyz, BranchPrediction, Config, PoseLayout, Simulation,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Body<const N: usize> {
    position_cm: [i32; N],
    tick: u32,
    slots: usize,
}

impl<const N: usize> Body<N> {
    fn new(slots: usize) -> Self {
        Self {
            position_cm: [0; N],
            tick: 0,
            slots,
        }
    }

    fn step(&mut self, input: &[i32]) {
        self.tick += 1;
        for (position, delta) in self.position_cm.iter_mut().zip(input) {
            *position += delta;
        }
    }
}

struct Layout;

impl PoseLayout for Layout {
    type Pose = [f32; 3];
    const EMPTY: Self::Pose = [0.; 3];

    fn position(pose: &Self::Pose) -> [f32; 3] {
        *pose
    }

    fn translate(pose: &mut Self::Pose, offset: [f32; 3]) {
        translate_xyz(pose, offset);
    }
}

impl<const N: usize> Simulation for Body<N> {
    type Authority = Self;
    type Input = i32;
    type Layout = Layout;

    fn fork(authority: &Self) -> Self {
        authority.clone()
    }

    fn active_slots(&self) -> usize {
        self.slots
    }

    fn is_finished(&self) -> bool {
        false
    }

    fn advance<'a>(&mut self, frames: impl IntoIterator<Item = &'a [i32]>) {
        for frame in frames {
            self.step(frame);
        }
    }

    fn write_poses(&mut self, out: &mut [[f32; 3]]) {
        for (pose, x) in out.iter_mut().zip(self.position_cm) {
            *pose = [x as f32 / 100., 0., 0.];
        }
    }
}

fn config() -> Config {
    Config {
        tick_seconds: 1. / 60.,
        max_pending_ticks: 36,
        max_lead_ticks: 32,
        max_new_ticks_per_draw: 8,
        teleport_distance: 4.,
        correction_seconds: 0.05,
    }
}

fn session<const N: usize>(delayed: bool) -> BranchPrediction<Body<N>, N> {
    let prediction = BranchPrediction::<Body<N>, N>::new(config());
    if delayed {
        prediction.with_input_delay()
    } else {
        prediction
    }
}

fn remote_axis(slot: usize, tick: usize) -> i32 {
    if slot == 0 {
        0
    } else {
        ((tick / 17 + slot) % 3) as i32 - 1
    }
}

struct Sample {
    tick: usize,
    local: i32,
    branch_x: i32,
    pending: usize,
}

fn drive_stream<const N: usize>(
    delayed_solver: bool,
    delay: usize,
    ticks: usize,
    local_at: impl Fn(usize) -> i32,
    dt_at: impl Fn(usize) -> f32,
    reject_after: Option<usize>,
) -> (Vec<Sample>, Body<N>, u32) {
    let mut authority = Body::<N>::new(N);
    let mut prediction = session::<N>(delayed_solver);
    let mut history = vec![0; ticks + delay + 2];
    let mut samples = Vec::with_capacity(ticks);
    let dt_base = 1. / 60.;

    for tick in 0..ticks {
        let local = local_at(tick);
        history[tick] = local;
        let mut inputs = [0; N];
        for slot in 0..N {
            inputs[slot] = remote_axis(slot, tick);
        }
        let echoed = if tick >= delay { history[tick - delay] } else { 0 };
        inputs[0] = if reject_after.is_some_and(|start| tick >= start) {
            0
        } else {
            echoed
        };
        authority.step(&inputs[..N]);
        prediction.confirm(&inputs[..N]);
        prediction.project(&authority, N, 0, local, dt_at(tick), 2);
        let mut poses = [[0.; 3]; N];
        prediction.render(&mut poses, dt_base);
        let branch_x = prediction
            .branch()
            .map(|branch| branch.position_cm[0])
            .unwrap_or(0);
        samples.push(Sample {
            tick,
            local,
            branch_x,
            pending: prediction.pending(),
        });
        assert!(prediction.pending() <= 36);
    }
    (samples, authority, prediction.corrections)
}

fn max_stall(samples: &[Sample], from: usize, to: usize) -> usize {
    let mut stall = 0;
    let mut best = 0;
    for window in samples.iter().filter(|sample| sample.tick >= from && sample.tick < to) {
        if window.local != 0 {
            if window.tick > from {
                let prev = samples[window.tick - 1].branch_x;
                if window.branch_x == prev {
                    stall += 1;
                    best = best.max(stall);
                    continue;
                }
            }
        }
        stall = 0;
    }
    best
}

fn assert_progress(samples: &[Sample], change: usize, confirm_at: usize) {
    let before = samples[change.saturating_sub(1)].branch_x;
    let start = samples[change].branch_x;
    let later = samples[confirm_at.min(samples.len() - 1)].branch_x;
    assert!(
        start > before,
        "branch did not respond on the idle-to-drive tick {change}"
    );
    assert!(
        later > start,
        "branch stayed at {start} from tick {change} to {confirm_at}"
    );
    assert!(
        max_stall(samples, change + 1, confirm_at) <= 1,
        "stalled {} frames after the delayed local edge",
        max_stall(samples, change + 1, confirm_at)
    );
}

#[test]
fn default_session_keeps_legacy_confirm_mismatch() {
    let mut authority = Body::<2>::new(2);
    let mut prediction = session::<2>(false);
    for _ in 0..4 {
        prediction.project(&authority, 2, 0, 0, 1. / 60., 2);
        authority.step(&[0, 0]);
        prediction.confirm(&[0, 0]);
    }
    for _ in 0..3 {
        prediction.project(&authority, 2, 0, 10, 1. / 60., 2);
        authority.step(&[0, 0]);
        prediction.confirm(&[0, 0]);
    }
    prediction.project(&authority, 2, 0, 10, 1. / 60., 2);
    authority.step(&[0, 0]);
    prediction.confirm(&[0, 0]);
    assert!(prediction.is_invalid());
}

#[test]
fn delayed_solver_covers_two_three_and_eight_slots() {
    for delay in [12, 24] {
        let change = 20;
        let confirm_at = change + delay;
        let local = |tick: usize| if tick >= change { 10 } else { 0 };

        let (two, _, _) = drive_stream::<2>(true, delay, confirm_at + 16, local, |_| 1. / 60., None);
        assert_progress(&two, change, confirm_at);
        let (three, _, _) =
            drive_stream::<3>(true, delay, confirm_at + 16, local, |_| 1. / 60., None);
        assert_progress(&three, change, confirm_at);
        let (eight, _, _) =
            drive_stream::<8>(true, delay, confirm_at + 16, local, |_| 1. / 60., None);
        assert_progress(&eight, change, confirm_at);
    }
}

#[test]
fn host_repro_delay_twelve_does_not_stall_after_drive() {
    let (legacy, _, _) = drive_stream::<2>(false, 12, 48, |tick| if tick >= 20 { 10 } else { 0 }, |_| {
        1. / 60.
    }, None);
    assert!(
        max_stall(&legacy, 21, 32) >= 6,
        "legacy solver should still hitch on stale local echoes"
    );

    let (fixed, authority, _) =
        drive_stream::<2>(true, 12, 48, |tick| if tick >= 20 { 10 } else { 0 }, |_| 1. / 60., None);
    assert_progress(&fixed, 20, 32);
    assert_eq!(authority.tick, 48);
}

#[test]
fn changing_controls_keep_the_unconfirmed_suffix() {
    let local = |tick: usize| match tick {
        0..=19 => 0,
        20..=27 => 10,
        28..=35 => -10,
        _ => 4,
    };
    let (samples, _, _) = drive_stream::<3>(true, 12, 64, local, |_| 1. / 60., None);
    assert_progress(&samples, 20, 32);
    assert!(samples[36].branch_x < samples[30].branch_x + 40);
    assert!(samples.iter().all(|sample| sample.pending <= 36));
}

#[test]
fn one_shot_pulse_is_not_repeated() {
    let local = |tick: usize| if tick == 20 { 10 } else { 0 };
    let (samples, authority, _) = drive_stream::<2>(true, 12, 56, local, |_| 1. / 60., None);
    assert_eq!(authority.position_cm[0], 10);
    let settled = samples.last().unwrap().branch_x;
    assert!(
        (settled - 10).abs() <= 20,
        "one-shot settled at {settled}, expected a single pulse"
    );
    assert!(samples.iter().all(|sample| sample.branch_x <= 40));
}

#[test]
fn rejected_commands_stop_retaining_at_max_lead() {
    let (samples, authority, _) = drive_stream::<2>(
        true,
        12,
        80,
        |tick| if tick >= 20 { 10 } else { 0 },
        |_| 1. / 60.,
        Some(20),
    );
    assert_eq!(authority.position_cm[0], 0);
    assert!(samples.iter().all(|sample| sample.pending <= 36));
    assert!(samples.last().unwrap().pending <= 32);
}

#[test]
fn jittered_draws_still_advance_with_delay() {
    let (samples, _, _) = drive_stream::<2>(
        true,
        12,
        56,
        |tick| if tick >= 20 { 10 } else { 0 },
        |tick| {
            if tick % 3 == 0 {
                1. / 90.
            } else {
                1. / 50.
            }
        },
        None,
    );
    assert_progress(&samples, 20, 32);
}

#[test]
fn immediate_touch_keeps_delay_budgets() {
    let mut authority = Body::<2>::new(2);
    let mut prediction = session::<2>(true);
    let mut history = [0; 48];
    for tick in 0..40 {
        let local = if tick >= 20 { 10 } else { 0 };
        history[tick] = local;
        let echoed = if tick >= 12 { history[tick - 12] } else { 0 };
        authority.step(&[echoed, 0]);
        prediction.confirm(&[echoed, 0]);
        prediction.project(&authority, 2, 0, local, 1. / 60., 2);
        if tick == 20 {
            assert!(prediction.advance_immediate(0, 10).is_some());
        }
        assert!(prediction.pending() <= 36);
    }
    let mut poses = [[0.; 3]; 2];
    prediction.render(&mut poses, 1. / 60.);
    assert!(poses[0][0] > 0.2);
}

#[test]
fn normal_lan_with_delay_solver_matches_immediate_echo() {
    let (samples, authority, _) =
        drive_stream::<2>(true, 0, 40, |tick| if tick >= 12 { 10 } else { 0 }, |_| 1. / 60., None);
    assert_eq!(authority.position_cm[0], 28 * 10);
    let branch = samples.last().unwrap().branch_x;
    assert!((branch - authority.position_cm[0]).abs() <= 40);
}

#[test]
fn recovery_from_long_delay_sheds_pending() {
    let mut authority = Body::<2>::new(2);
    let mut prediction = session::<2>(true);
    let mut history = [0; 442];
    let mut pending_late = 0;
    let mut prev_x = 0;
    let mut stall = 0;
    let mut max_stall = 0;
    let mut moving = false;
    for tick in 0..440 {
        let delay = if tick < 80 { 24 } else { 0 };
        let local = if (20..50).contains(&tick) || tick >= 90 { 10 } else { 0 };
        history[tick] = local;
        let echoed = if tick >= delay { history[tick - delay] } else { 0 };
        authority.step(&[echoed, 1]);
        prediction.confirm(&[echoed, 1]);
        prediction.project(&authority, 2, 0, local, 1. / 60., 2);
        assert!(prediction.pending() <= 36);
        let branch_x = prediction
            .branch()
            .map(|branch| branch.position_cm[0])
            .unwrap_or(0);
        if tick >= 90 && local != 0 {
            let delta = branch_x - prev_x;
            assert!(
                delta.abs() <= 400,
                "branch teleported by {delta} cm at tick {tick}"
            );
            if moving {
                if branch_x == prev_x {
                    stall += 1;
                    max_stall = max_stall.max(stall);
                } else {
                    stall = 0;
                }
            }
            if branch_x > prev_x {
                moving = true;
            }
        } else {
            stall = 0;
        }
        prev_x = branch_x;
        if tick == 439 {
            pending_late = prediction.pending();
        }
    }
    assert!(pending_late <= 8, "pending stayed at {pending_late} after recovery");
    assert!(
        max_stall <= 1,
        "recovery paused {max_stall} consecutive frames while throttle was held"
    );
}

#[test]
fn remote_only_divergence_still_corrects() {
    let mut authority = Body::<2>::new(2);
    let mut prediction = session::<2>(true);
    for tick in 0..16 {
        prediction.project(&authority, 2, 0, 0, 1. / 60., 2);
        let remote = if tick >= 8 { 5 } else { 0 };
        authority.step(&[0, remote]);
        prediction.confirm(&[0, remote]);
    }
    prediction.project(&authority, 2, 0, 0, 1. / 60., 2);
    assert!(prediction.corrections >= 1);
    assert_eq!(prediction.branch().unwrap().position_cm[1] != 0, true);
}

#[test]
fn zero_lead_clear_and_seat_change_reset_cleanly() {
    let mut authority = Body::<2>::new(2);
    let mut prediction = session::<2>(true);
    prediction.project(&authority, 2, 0, 10, 1. / 60., 2);
    assert!(prediction.pending() > 0);
    assert_eq!(prediction.project(&authority, 2, 0, 10, 1. / 60., 0), None);
    assert_eq!(prediction.pending(), 0);
    assert!(prediction.branch().is_none());

    prediction.project(&authority, 2, 0, 0, 1. / 60., 2);
    prediction.clear_projection();
    assert_eq!(prediction.pending(), 0);

    let mut wide = Body::<3>::new(3);
    let mut delayed = session::<3>(true);
    delayed.project(&wide, 2, 0, 0, 1. / 60., 2);
    wide.slots = 3;
    delayed.project(&wide, 3, 0, 4, 1. / 60., 2);
    assert!(delayed.pending() <= 36);
    delayed.confirm(&[4, 0, 0]);
}

fn scalar_config() -> Config {
    Config {
        tick_seconds: 1. / 60.,
        max_pending_ticks: 36,
        max_lead_ticks: 32,
        max_new_ticks_per_draw: 4,
        teleport_distance: 4.,
        correction_seconds: 0.05,
    }
}

fn run_scalar_delay(
    delayed: bool,
    delay: usize,
    local_at: impl Fn(usize) -> i32,
) -> (u32, usize, bool, bool) {
    let mut authority = Body::<2>::new(2);
    let mut prediction = BranchPrediction::<Body<2>, 2>::new(scalar_config());
    if delayed {
        prediction = prediction.with_input_delay();
    }
    let mut history = vec![0; 720 + delay + 2];
    let mut max_pending = 0;
    let mut exact = true;
    let mut backwards = false;
    let mut prev_x = 0;
    for tick in 0..720 {
        let local = local_at(tick);
        history[tick] = local;
        let echoed = if tick >= delay {
            history[tick - delay]
        } else {
            local_at(0)
        };
        authority.step(&[echoed, 0]);
        prediction.confirm(&[echoed, 0]);
        if prediction.branch().is_some() && prediction.is_invalid() {
            exact = false;
        }
        prediction.project(&authority, 2, 0, local, 1. / 60., 2);
        max_pending = max_pending.max(prediction.pending());
        let branch_x = prediction
            .branch()
            .map(|branch| branch.position_cm[0])
            .unwrap_or(0);
        if branch_x < prev_x {
            backwards = true;
        }
        prev_x = branch_x;
        assert!(prediction.pending() <= 36);
    }
    (prediction.corrections, max_pending, exact, backwards)
}

fn pulse_then_cycle(tick: usize) -> i32 {
    if tick < 50 || tick > 490 {
        0
    } else {
        1 + (tick % 7) as i32
    }
}

#[test]
fn delay_two_matches_default_pending_without_corrections() {
    let (corrections, pending, exact, backwards) = run_scalar_delay(true, 2, pulse_then_cycle);
    assert_eq!(corrections, 0, "delay=2 produced {corrections} corrections");
    assert_eq!(pending, 2, "delay=2 max pending was {pending}");
    assert!(exact, "delay=2 confirmations were not exact matches");
    assert!(!backwards, "delay=2 rewound the predicted branch");
}

#[test]
fn delay_two_slow_and_fast_square_waves_stay_exact() {
    for local in [
        (|tick: usize| 1 + ((tick / 60) % 2) as i32) as fn(usize) -> i32,
        (|tick: usize| 1 + ((tick / 3) % 2) as i32) as fn(usize) -> i32,
    ] {
        let (corrections, pending, exact, backwards) = run_scalar_delay(true, 2, local);
        assert_eq!(corrections, 0);
        assert_eq!(pending, 2);
        assert!(exact);
        assert!(!backwards);
    }
}

#[test]
fn delay_twelve_and_twenty_four_respond_immediately() {
    for delay in [12, 24] {
        let change = 20;
        let confirm_at = change + delay;
        let (samples, _, _) = drive_stream::<2>(
            true,
            delay,
            confirm_at + 16,
            |tick| if tick >= change { 10 } else { 0 },
            |_| 1. / 60.,
            None,
        );
        assert_progress(&samples, change, confirm_at);
    }
}

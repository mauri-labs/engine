//! Restore and correct a two-slot kinematic simulation without game assets.
use mauri_gameplay::prediction::{translate_xyz, BranchPrediction, Config, PoseLayout, Simulation};

#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct State {
    position_cm: [i32; 2],
    tick: u32,
}

impl State {
    fn advance(&mut self, input: &[i32]) {
        self.tick += 1;
        for (position, delta) in self.position_cm.iter_mut().zip(input) {
            *position += delta;
        }
    }
}

struct KinematicPose;

impl PoseLayout for KinematicPose {
    type Pose = [f32; 3];
    const EMPTY: Self::Pose = [0.; 3];

    fn position(pose: &Self::Pose) -> [f32; 3] {
        *pose
    }

    fn translate(pose: &mut Self::Pose, offset: [f32; 3]) {
        translate_xyz(pose, offset);
    }
}

impl Simulation for State {
    type Authority = Self;
    type Input = i32;
    type Layout = KinematicPose;

    fn fork(authority: &Self) -> Self {
        authority.clone()
    }

    fn active_slots(&self) -> usize {
        self.position_cm.len()
    }

    fn is_finished(&self) -> bool {
        false
    }

    fn advance<'a>(&mut self, frames: impl IntoIterator<Item = &'a [i32]>) {
        for frame in frames {
            self.advance(frame);
        }
    }

    fn write_poses(&mut self, out: &mut [[f32; 3]]) {
        for (pose, x) in out.iter_mut().zip(self.position_cm) {
            *pose = [x as f32 / 100., 0., 0.];
        }
    }
}

fn main() {
    let mut projection = BranchPrediction::<State, 2>::new(Config {
        tick_seconds: 1. / 60.,
        max_pending_ticks: 8,
        max_lead_ticks: 6,
        max_new_ticks_per_draw: 4,
        teleport_distance: 1.,
        correction_seconds: 0.05,
    });
    let mut authority = State::default();
    assert_eq!(projection.project(&authority, 2, 0, 10, 0., 3), Some(3));
    assert_eq!(authority, State::default());

    let matched = [10, 0];
    authority.advance(&matched);
    projection.confirm(&matched);
    assert_eq!(projection.pending(), 2);
    assert!(!projection.is_invalid());

    let diverged = [10, 5];
    authority.advance(&diverged);
    projection.confirm(&diverged);
    assert!(projection.is_invalid());
    let checkpoint = authority.clone();
    let mut expected = checkpoint.clone();
    expected.advance(&diverged);

    assert_eq!(projection.project(&authority, 2, 0, 10, 0., 1), None);
    assert_eq!(projection.corrections, 1);
    assert_eq!(projection.replayed, 1);
    assert_eq!(projection.branch(), Some(&expected));
    assert_eq!(authority, checkpoint);

    let mut poses = [[0.; 3]; 2];
    projection.render(&mut poses, 0.05);
    assert_eq!(poses[1], [0.; 3]);
    projection.render(&mut poses, 0.05);
    assert!((poses[1][0] - 0.1 * (1. - (-1_f32).exp())).abs() < 1e-6);
    println!(
        "Restored tick {}, replayed one tick and smoothed the remote pose.",
        authority.tick
    );
}

#[test]
fn matches_authority_after_replaying_only_the_tail() {
    main();
}

//! Tick-based boarding for one already-authorized carrier.
//!
//! Units are metres, seconds and yaw in radians. The ground plane is XZ;
//! local +Z is forward and positive yaw turns toward +X. Rider poses are
//! world `[x, y, z, yaw]`. Distances on the hull use [`super::landing::Access`].
//!
//! Occupancy lives only in [`super::Crew`]. This controller does not integrate
//! a motor: the host supplies the carrier [`super::Pose`] each tick, a
//! previously validated approach, departure candidates, and a clear callback.
//! Seat 0 is the driver. Transitions use [`super::transfer`].
//!
//! # Public API
//! - [`Mode`] — walk / board / ride / exit
//! - [`Config`] — hull access, heights, duration and transfer kinds
//! - [`Boarding`] — one carrier, atomic seat claims, bounded transitions

use super::landing::Access;
use super::transfer::{self, Kind};
use super::{Crew, Pose};

const DT_MAX: f32 = 0.1;
const EPS: f32 = 1e-4;
const MOVE_EPS: f32 = 1e-3;
const APPROACH_TOL: f32 = 0.28;
const PATH_SAMPLES: usize = 6;
const MAX_RIDERS: usize = 16;
const MAX_CANDIDATES: usize = 16;

/// Rider locomotion relative to the carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Standing or swimming in the world, not holding a seat.
    Walk,
    /// Moving from a validated approach into a claimed seat.
    Board,
    /// Seated; world pose tracks the seat on the carrier.
    Ride,
    /// Leaving a claimed seat toward a departure pose.
    Exit,
}

/// Hull and transition tunables. Distances are metres; `duration` is seconds.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Capsule hull used to accept approaches and departures.
    pub access: Access,
    /// Seconds to complete a board or exit (`(0, 2]`).
    pub duration: f32,
    /// Seat height above the ground plane.
    pub seat_y: f32,
    /// Walk or swim height at approach and departure.
    pub walk_y: f32,
    /// Path from approach into the seat.
    pub board: Kind,
    /// Path from the seat to a departure pose.
    pub exit: Kind,
}

impl Config {
    /// Ground car: step on and off a standing dock or roadside.
    pub fn car(access: Access) -> Self {
        Self {
            access,
            duration: 0.4,
            seat_y: 0.55,
            walk_y: 0.,
            board: Kind::Step,
            exit: Kind::Step,
        }
    }

    /// Boat: climb from the water, jump back to swimming height.
    pub fn boat(access: Access) -> Self {
        Self {
            access,
            duration: 0.45,
            seat_y: 0.48,
            walk_y: -0.35,
            board: Kind::Climb,
            exit: Kind::Jump,
        }
    }

    fn usable(self) -> bool {
        access_usable(self.access)
            && self.duration.is_finite()
            && self.duration > 0.
            && self.duration <= 2.
            && self.seat_y.is_finite()
            && self.walk_y.is_finite()
    }
}

#[derive(Clone, Copy, Debug)]
struct Rider {
    actor: u32,
    mode: Mode,
    pose: [f32; 4],
    from: [f32; 4],
    to: [f32; 4],
    progress: f32,
    present: bool,
}

/// Boarding controller for a single carrier. Capacity is the [`Crew`] size.
#[derive(Clone, Debug)]
pub struct Boarding {
    crew: Crew,
    config: Config,
    carrier: Pose,
    moved: bool,
    riders: Vec<Rider>,
}

impl Boarding {
    /// Create an empty carrier at `carrier`. `capacity` is at least 1.
    pub fn new(capacity: usize, carrier: Pose, config: Config) -> Option<Self> {
        if capacity == 0 || capacity > MAX_RIDERS || !pose_finite(carrier) || !config.usable() {
            return None;
        }
        Some(Self {
            crew: Crew::new(capacity),
            config,
            carrier,
            moved: false,
            riders: Vec::new(),
        })
    }

    /// Seat occupancy. Seat 0 is the driver.
    pub fn crew(&self) -> &Crew {
        &self.crew
    }

    /// Last host-supplied carrier pose.
    pub fn carrier(&self) -> Pose {
        self.carrier
    }

    /// Tunables used by this controller.
    pub fn config(&self) -> Config {
        self.config
    }

    /// Register a walking actor. Fails if the pose is invalid or the actor
    /// is already tracked.
    pub fn join(&mut self, actor: u32, pose: [f32; 4]) -> bool {
        if !finite4(pose) || self.rider(actor).is_some() || self.riders.len() >= MAX_RIDERS {
            return false;
        }
        if self.crew.seat(actor).is_some() {
            return false;
        }
        self.riders.push(Rider {
            actor,
            mode: Mode::Walk,
            pose,
            from: pose,
            to: pose,
            progress: 0.,
            present: true,
        });
        true
    }

    /// Current mode, if the actor is tracked.
    pub fn mode(&self, actor: u32) -> Option<Mode> {
        self.rider(actor).map(|r| r.mode)
    }

    /// Current rider pose `[x, y, z, yaw]`.
    pub fn pose(&self, actor: u32) -> Option<[f32; 4]> {
        self.rider(actor).map(|r| r.pose)
    }

    /// Seat index from [`Crew`], if reserved.
    pub fn seat(&self, actor: u32) -> Option<usize> {
        self.crew.seat(actor)
    }

    /// Move a walking actor to `to` when `clear` accepts the destination.
    pub fn walk(
        &mut self,
        actor: u32,
        to: [f32; 4],
        mut clear: impl FnMut([f32; 4]) -> bool,
    ) -> bool {
        if !finite4(to) {
            return false;
        }
        let Some(i) = self.index(actor) else {
            return false;
        };
        if self.riders[i].mode != Mode::Walk || !self.riders[i].present {
            return false;
        }
        if !clear(to) {
            return false;
        }
        self.riders[i].pose = to;
        self.riders[i].from = to;
        self.riders[i].to = to;
        true
    }

    /// Claim a seat and start boarding from a host-validated `approach` `[x, z]`.
    ///
    /// The approach must lie in the hull reach band. The actor must already be
    /// walking near that point. A full crew rejects the claim. An actor who
    /// already holds a seat keeps that same seat.
    pub fn board(
        &mut self,
        actor: u32,
        approach: [f32; 2],
        mut clear: impl FnMut([f32; 4]) -> bool,
    ) -> Option<usize> {
        if !finite2(approach) {
            return None;
        }
        if let Some(seat) = self.crew.seat(actor) {
            return Some(seat);
        }
        let i = self.index(actor)?;
        if self.riders[i].mode != Mode::Walk || !self.riders[i].present {
            return None;
        }
        if !self.near_hull(approach) {
            return None;
        }
        let start = self.riders[i].pose;
        if xz_dist(start, approach) > APPROACH_TOL {
            return None;
        }
        let from = [
            approach[0],
            self.config.walk_y,
            approach[1],
            towards(approach, [self.carrier.x, self.carrier.z]),
        ];
        if !clear(from) {
            return None;
        }
        let seat = self.crew.board(actor)?;
        let to = self.seat_pose(seat);
        if !path_clear(self.config.board, from, to, 0., 1., &mut clear) {
            self.crew.leave(actor);
            return None;
        }
        let rider = &mut self.riders[i];
        rider.mode = Mode::Board;
        rider.from = from;
        rider.to = to;
        rider.pose = from;
        rider.progress = 0.;
        Some(seat)
    }

    /// Start an exit toward the first safe host candidate `[x, z]`.
    ///
    /// Rejects while the carrier is moving, when the actor is not riding, or
    /// when every candidate is blocked, inside the hull, or out of reach.
    /// The seat stays reserved until the exit finishes.
    pub fn exit(
        &mut self,
        actor: u32,
        candidates: &[[f32; 2]],
        mut clear: impl FnMut([f32; 4]) -> bool,
    ) -> bool {
        if self.moved || candidates.is_empty() || candidates.len() > MAX_CANDIDATES {
            return false;
        }
        let Some(i) = self.index(actor) else {
            return false;
        };
        if self.riders[i].mode != Mode::Ride || !self.riders[i].present {
            return false;
        }
        let Some(seat) = self.crew.seat(actor) else {
            return false;
        };
        let from = self.seat_pose(seat);
        let mut chosen = None;
        for &c in candidates {
            if !finite2(c) || !self.near_hull(c) {
                continue;
            }
            let to = [
                c[0],
                self.config.walk_y,
                c[1],
                towards([self.carrier.x, self.carrier.z], c),
            ];
            if path_clear(self.config.exit, from, to, 0., 1., &mut clear) {
                chosen = Some(to);
                break;
            }
        }
        let Some(to) = chosen else {
            return false;
        };
        let rider = &mut self.riders[i];
        rider.mode = Mode::Exit;
        rider.from = from;
        rider.to = to;
        rider.pose = from;
        rider.progress = 0.;
        true
    }

    /// Advance one fixed tick. `dt` is seconds in `(0, 0.1]`.
    ///
    /// `carrier` is the host motion after this tick. Riding poses snap to
    /// seats. Board and exit sample a bounded transfer path and keep the seat
    /// if a sample is blocked.
    pub fn tick(
        &mut self,
        dt: f32,
        carrier: Pose,
        mut clear: impl FnMut([f32; 4]) -> bool,
    ) -> bool {
        if !(dt.is_finite() && dt > 0. && dt <= DT_MAX && pose_finite(carrier)) {
            return false;
        }
        self.moved = carrier_moved(self.carrier, carrier);
        self.carrier = carrier;
        let duration = self.config.duration;
        let board_kind = self.config.board;
        let exit_kind = self.config.exit;
        let mut finished_board = Vec::new();
        let mut finished_exit = Vec::new();

        for i in 0..self.riders.len() {
            let actor = self.riders[i].actor;
            match self.riders[i].mode {
                Mode::Walk => {}
                Mode::Ride => {
                    if let Some(seat) = self.crew.seat(actor) {
                        self.riders[i].pose = self.seat_pose(seat);
                    }
                }
                Mode::Board => {
                    let Some(seat) = self.crew.seat(actor) else {
                        continue;
                    };
                    let from = self.riders[i].from;
                    let to = self.seat_pose(seat);
                    self.riders[i].to = to;
                    let next = (self.riders[i].progress + dt / duration).min(1.);
                    if !path_clear(board_kind, from, to, self.riders[i].progress, next, &mut clear)
                    {
                        continue;
                    }
                    self.riders[i].progress = next;
                    self.riders[i].pose = transfer::sample(board_kind, from, to, next);
                    if next >= 1. - EPS {
                        finished_board.push(i);
                    }
                }
                Mode::Exit => {
                    let from = self.riders[i].from;
                    let to = self.riders[i].to;
                    let next = (self.riders[i].progress + dt / duration).min(1.);
                    if !path_clear(exit_kind, from, to, self.riders[i].progress, next, &mut clear) {
                        continue;
                    }
                    self.riders[i].progress = next;
                    self.riders[i].pose = transfer::sample(exit_kind, from, to, next);
                    if next >= 1. - EPS {
                        finished_exit.push(i);
                    }
                }
            }
        }

        for i in finished_board {
            let actor = self.riders[i].actor;
            if let Some(seat) = self.crew.seat(actor) {
                self.riders[i].mode = Mode::Ride;
                self.riders[i].progress = 1.;
                self.riders[i].pose = self.seat_pose(seat);
            }
        }
        for i in finished_exit {
            let actor = self.riders[i].actor;
            self.crew.leave(actor);
            self.riders[i].mode = Mode::Walk;
            self.riders[i].progress = 0.;
            self.riders[i].pose = self.riders[i].to;
            self.riders[i].from = self.riders[i].pose;
        }
        true
    }

    /// Drop a disconnected actor. Occupying seats are released so the next
    /// occupant can become driver.
    pub fn lose(&mut self, actor: u32) -> bool {
        let Some(i) = self.index(actor) else {
            return false;
        };
        if self.crew.seat(actor).is_some() {
            self.crew.leave(actor);
        }
        self.riders.remove(i);
        true
    }

    /// Explicitly free a claim. Boarding is cancelled; a rider returns to walk
    /// at the current pose. Driver release promotes the next occupant.
    pub fn release(&mut self, actor: u32) -> bool {
        let Some(i) = self.index(actor) else {
            return false;
        };
        if self.crew.seat(actor).is_none() && self.riders[i].mode == Mode::Walk {
            return false;
        }
        if self.crew.seat(actor).is_some() {
            self.crew.leave(actor);
        }
        let pose = self.riders[i].pose;
        let rider = &mut self.riders[i];
        rider.mode = Mode::Walk;
        rider.progress = 0.;
        rider.from = pose;
        rider.to = pose;
        rider.present = true;
        true
    }

    /// Restore a returning owner. An actor who still holds a seat keeps that
    /// claim. A new join does not occupy a second seat.
    pub fn reconnect(&mut self, actor: u32, pose: [f32; 4]) -> bool {
        if !finite4(pose) {
            return false;
        }
        if let Some(i) = self.index(actor) {
            self.riders[i].present = true;
            if self.riders[i].mode == Mode::Walk && self.crew.seat(actor).is_none() {
                self.riders[i].pose = pose;
            }
            return true;
        }
        if let Some(seat) = self.crew.seat(actor) {
            if self.riders.len() >= MAX_RIDERS {
                return false;
            }
            let seated = self.seat_pose(seat);
            self.riders.push(Rider {
                actor,
                mode: Mode::Ride,
                pose: seated,
                from: seated,
                to: seated,
                progress: 1.,
                present: true,
            });
            return true;
        }
        self.join(actor, pose)
    }

    fn rider(&self, actor: u32) -> Option<&Rider> {
        self.riders.iter().find(|r| r.actor == actor)
    }

    fn index(&self, actor: u32) -> Option<usize> {
        self.riders.iter().position(|r| r.actor == actor)
    }

    fn near_hull(&self, p: [f32; 2]) -> bool {
        let gap = self.config.access.gap(self.carrier, p);
        gap.is_finite()
            && gap + EPS >= self.config.access.margin * 0.5
            && gap <= self.config.access.reach + EPS
    }

    fn seat_pose(&self, seat: usize) -> [f32; 4] {
        let [side, forward] = local_seat(seat);
        let [x, z] = self.carrier.local(side, forward);
        [x, self.config.seat_y, z, self.carrier.yaw]
    }
}

fn access_usable(a: Access) -> bool {
    a.half_width.is_finite()
        && a.half_length.is_finite()
        && a.margin.is_finite()
        && a.reach.is_finite()
        && a.half_width > 0.
        && a.half_length >= 0.
        && a.margin >= 0.
        && a.reach >= a.margin
}

fn pose_finite(p: Pose) -> bool {
    p.x.is_finite() && p.z.is_finite() && p.yaw.is_finite()
}

fn finite2(p: [f32; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

fn finite4(p: [f32; 4]) -> bool {
    p.iter().all(|v| v.is_finite())
}

fn xz_dist(pose: [f32; 4], p: [f32; 2]) -> f32 {
    (pose[0] - p[0]).hypot(pose[2] - p[1])
}

fn towards(from: [f32; 2], to: [f32; 2]) -> f32 {
    (to[0] - from[0]).atan2(to[1] - from[1])
}

fn carrier_moved(a: Pose, b: Pose) -> bool {
    a.distance([b.x, b.z]) > MOVE_EPS || super::difference(b.yaw, a.yaw).abs() > MOVE_EPS
}

fn local_seat(seat: usize) -> [f32; 2] {
    if seat == 0 {
        [0., 0.3]
    } else {
        let side = if seat % 2 == 1 { 0.22 } else { -0.22 };
        [side, 0.3 - 0.35 * seat as f32]
    }
}

fn path_clear(
    kind: Kind,
    from: [f32; 4],
    to: [f32; 4],
    t0: f32,
    t1: f32,
    clear: &mut impl FnMut([f32; 4]) -> bool,
) -> bool {
    (0..=PATH_SAMPLES).all(|i| {
        let u = i as f32 / PATH_SAMPLES as f32;
        let t = t0 + (t1 - t0) * u;
        let p = transfer::sample(kind, from, to, t);
        finite4(p) && clear(p)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1. / 60.;
    const START: Pose = Pose {
        x: 0.,
        z: 0.,
        yaw: 0.,
    };

    fn access() -> Access {
        Access {
            half_width: 0.8,
            half_length: 1.6,
            margin: 0.42,
            reach: 1.12,
        }
    }

    fn approach_point() -> [f32; 2] {
        [0.8 + 0.42, 0.]
    }

    fn departures() -> [[f32; 2]; 2] {
        [[0.8 + 0.42, 0.2], [-(0.8 + 0.42), 0.]]
    }

    fn open(_: [f32; 4]) -> bool {
        true
    }

    fn stand(xz: [f32; 2], y: f32) -> [f32; 4] {
        [xz[0], y, xz[1], 0.]
    }

    fn hull(kind: bool) -> Boarding {
        let config = if kind {
            Config::boat(access())
        } else {
            Config::car(access())
        };
        Boarding::new(2, START, config).unwrap()
    }

    fn finish_board(b: &mut Boarding, actor: u32) {
        for _ in 0..48 {
            let pose = b.carrier();
            assert!(b.tick(DT, pose, open));
            if b.mode(actor) == Some(Mode::Ride) {
                return;
            }
        }
        panic!("board did not finish");
    }

    fn finish_exit(b: &mut Boarding, actor: u32) {
        for _ in 0..48 {
            let pose = b.carrier();
            assert!(b.tick(DT, pose, open));
            if b.mode(actor) == Some(Mode::Walk) {
                return;
            }
        }
        panic!("exit did not finish");
    }

    fn cycle(boat: bool) {
        let mut b = hull(boat);
        let y = b.config().walk_y;
        let start = stand([2.4, 0.], y);
        assert!(b.join(7, start));
        assert_eq!(b.mode(7), Some(Mode::Walk));

        let near = stand(approach_point(), y);
        assert!(b.walk(7, near, open));
        let seat = b.board(7, approach_point(), open).expect("claim");
        assert_eq!(seat, 0);
        assert_eq!(b.mode(7), Some(Mode::Board));
        assert_eq!(b.crew().driver(), Some(7));
        finish_board(&mut b, 7);
        assert_eq!(b.mode(7), Some(Mode::Ride));

        let mut pose = START;
        for _ in 0..20 {
            pose.z += 0.04;
            assert!(b.tick(DT, pose, open));
        }
        let rider = b.pose(7).unwrap();
        let seat_z = pose.local(0., 0.3)[1];
        assert!((rider[2] - seat_z).abs() < 1e-4);
        assert!((rider[1] - b.config().seat_y).abs() < 1e-4);

        assert!(!b.exit(7, &departures(), open), "moving carrier is unsafe");
        assert_eq!(b.mode(7), Some(Mode::Ride));

        assert!(b.tick(DT, pose, open));
        assert!(b.exit(7, &departures(), open));
        assert_eq!(b.mode(7), Some(Mode::Exit));
        assert_eq!(b.crew().seat(7), Some(0));
        finish_exit(&mut b, 7);
        assert_eq!(b.mode(7), Some(Mode::Walk));
        assert!(b.crew().seat(7).is_none());
        assert!((b.pose(7).unwrap()[1] - y).abs() < 1e-4);
    }

    #[test]
    fn walk_board_ride_stop_exit_car() {
        cycle(false);
    }

    #[test]
    fn walk_board_ride_stop_exit_boat() {
        cycle(true);
    }

    #[test]
    fn driver_loss_promotes_passenger() {
        let mut b = hull(false);
        let y = b.config().walk_y;
        let a = approach_point();
        assert!(b.join(1, stand(a, y)));
        assert!(b.join(2, stand([-(0.8 + 0.42), 0.], y)));
        assert_eq!(b.board(1, a, open), Some(0));
        assert_eq!(b.board(2, [-(0.8 + 0.42), 0.], open), Some(1));
        finish_board(&mut b, 1);
        finish_board(&mut b, 2);
        assert_eq!(b.crew().driver(), Some(1));
        assert!(b.lose(1));
        assert_eq!(b.crew().driver(), Some(2));
        assert_eq!(b.crew().seat(2), Some(0));
        assert!(b.mode(1).is_none());
        assert!(b.tick(DT, START, open));
        let p = b.pose(2).unwrap();
        assert!((p[0] - START.local(0., 0.3)[0]).abs() < 1e-4);
    }

    #[test]
    fn seat_contention_keeps_first_claim() {
        let mut b = Boarding::new(1, START, Config::car(access())).unwrap();
        let y = 0.;
        let a = approach_point();
        assert!(b.join(1, stand(a, y)));
        assert!(b.join(2, stand(a, y)));
        assert_eq!(b.board(1, a, open), Some(0));
        assert!(b.board(2, a, open).is_none());
        assert_eq!(b.crew().occupants(), &[Some(1)]);
        assert_eq!(b.mode(2), Some(Mode::Walk));
        assert_eq!(b.board(1, a, open), Some(0), "repeat claim is the same seat");
    }

    #[test]
    fn blocked_exit_keeps_seat() {
        let mut b = hull(false);
        let y = 0.;
        let a = approach_point();
        assert!(b.join(3, stand(a, y)));
        assert_eq!(b.board(3, a, open), Some(0));
        finish_board(&mut b, 3);
        assert!(b.tick(DT, START, open));
        let blocked = |p: [f32; 4]| p[1] > 0.2;
        assert!(!b.exit(3, &departures(), blocked));
        assert_eq!(b.mode(3), Some(Mode::Ride));
        assert_eq!(b.crew().seat(3), Some(0));
    }

    #[test]
    fn reconnect_does_not_double_claim() {
        let mut b = hull(false);
        let y = 0.;
        let a = approach_point();
        assert!(b.join(9, stand(a, y)));
        assert_eq!(b.board(9, a, open), Some(0));
        finish_board(&mut b, 9);
        assert!(b.reconnect(9, stand(a, y)));
        assert_eq!(b.crew().seat(9), Some(0));
        assert_eq!(b.crew().occupants(), &[Some(9), None]);
        assert_eq!(b.mode(9), Some(Mode::Ride));
        assert!(b.release(9));
        assert!(b.crew().is_empty());
        assert_eq!(b.mode(9), Some(Mode::Walk));
    }

    #[test]
    fn rejects_invalid_setup_and_ticks() {
        assert!(Boarding::new(0, START, Config::car(access())).is_none());
        let mut b = hull(false);
        assert!(!b.tick(0., START, open));
        assert!(!b.tick(0.2, START, open));
        assert!(!b.join(1, [f32::NAN, 0., 0., 0.]));
    }
}

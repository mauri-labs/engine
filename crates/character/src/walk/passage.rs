//! Narrow passage arbitration in local metres. The host supplies only mutually
//! visible occupants, checks the proposed paths and owns the simulation clock.
mod detection;
pub use detection::{PassageDiscovery, PassageProbe, ProbePath, Walker};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
pub struct Occupant {
    pub id: u32,
    pub lateral: f32,
    pub depth: f32,
    /// Extents from the pivot, including any carried shape.
    pub left: f32,
    pub right: f32,
    pub length: f32,
    /// Signed requested speed along the inward axis.
    pub approach: f32,
    pub movable: bool,
}
impl Occupant {
    fn entering(self) -> bool {
        self.approach.abs() > 0.25 && self.approach * self.depth < 0.
    }
    fn inside(self) -> bool {
        self.depth.abs() <= self.length + 0.12
    }
    fn apart(self, b: Self) -> bool {
        self.lateral + self.right + 0.018 < b.lateral - b.left
            || b.lateral + b.right + 0.018 < self.lateral - self.left
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    Cross { lane: f32 },
    GiveWay { lane: f32, depth: f32 },
    Wait,
}
#[derive(Clone, Copy)]
struct Ticket {
    id: u32,
    sign: f32,
    since: u64,
    depth: f32,
    stalled: u64,
}
#[derive(Default)]
pub struct PassageQueue {
    active: Option<Ticket>,
    arrival: BTreeMap<u32, u64>,
    prefer: i8,
    lanes: BTreeMap<u32, f32>,
}
impl PassageQueue {
    pub fn owner(&self) -> Option<u32> {
        self.active.map(|t| t.id)
    }
    /// Increasing depth means entering. On the first tie, exits win. A
    /// completed crossing gives the opposite queue the next turn.
    pub fn plan(
        &mut self,
        tick: u64,
        delay: u64,
        bounds: [f32; 2],
        agents: &[Occupant],
    ) -> Vec<(u32, Order)> {
        let mut orders = Vec::new();
        self.arrival
            .retain(|id, _| agents.iter().any(|a| a.id == *id && a.entering()));
        for a in agents.iter().filter(|a| a.entering()) {
            self.arrival.entry(a.id).or_insert(tick);
        }
        if let Some(t) = self.active {
            let p = agents.iter().find(|a| a.id == t.id);
            let done = p.is_none_or(|a| a.depth * t.sign > a.length + 0.36);
            if done
                || p.is_some_and(|a| a.approach * t.sign <= 0.25)
                || tick.saturating_sub(t.since) > delay * 10
            {
                if done {
                    self.prefer = -t.sign as i8;
                }
                self.active = None;
                self.lanes.clear();
            }
        }
        if self.active.is_none() {
            let priority = if self.prefer == 0 { -1 } else { self.prefer };
            let winner = agents
                .iter()
                .filter(|a| a.entering() || a.inside() && a.approach.abs() > 0.25)
                .min_by_key(|a| {
                    (
                        !a.inside(),
                        a.approach.signum() as i8 != priority,
                        self.arrival.get(&a.id).copied().unwrap_or(tick),
                        a.id,
                    )
                });
            let Some(w) = winner else { return orders };
            if !agents
                .iter()
                .any(|b| b.id != w.id && !w.apart(*b) && (b.depth - w.depth) * w.approach > 0.)
            {
                return orders;
            }
            self.active = Some(Ticket {
                id: w.id,
                sign: w.approach.signum(),
                since: tick,
                depth: w.depth,
                stalled: tick,
            });
        }
        let t = self.active.as_mut().unwrap();
        let a = *agents.iter().find(|a| a.id == t.id).unwrap();
        if (a.depth - t.depth) * t.sign > 0.08 {
            t.stalled = tick;
            t.depth = a.depth;
        }
        let [lo, hi] = bounds;
        let mut lane = self.lanes.get(&a.id).copied().unwrap_or(a.lateral);
        let mut blockers: Vec<_> = agents
            .iter()
            .copied()
            .filter(|b| b.id != a.id && (b.depth - a.depth) * t.sign > -0.05)
            .collect();
        blockers.sort_by(|b, c| {
            ((b.depth - a.depth) * t.sign)
                .total_cmp(&((c.depth - a.depth) * t.sign))
                .then(b.id.cmp(&c.id))
        });
        let mut clearing_landing = false;
        for b in blockers {
            if (Occupant { lateral: lane, ..a }).apart(b) && !self.lanes.contains_key(&b.id) {
                continue;
            }
            if b.entering() && !b.inside() {
                orders.push((b.id, Order::Wait));
            }
            if !b.movable || (b.depth - a.depth).abs() > a.length + b.length + 0.36 {
                continue;
            }
            if tick.saturating_sub(t.stalled) < delay {
                continue;
            }
            // Prefer the least sideways displacement. Keep the same lanes
            // across ticks even if a blocker jitters or reverses direction.
            let mut options = Vec::new();
            for right in [true, false] {
                let mine = if right { hi - a.right } else { lo + a.left };
                let other = if right {
                    (mine - a.left - b.right - 0.025).min(b.lateral)
                } else {
                    (mine + a.right + b.left + 0.025).max(b.lateral)
                };
                if mine < lo + a.left
                    || mine > hi - a.right
                    || other < lo + b.left
                    || other > hi - b.right
                    || (other - b.lateral).abs() > 0.35
                    // Leave the same row before stepping into a third body.
                    || agents.iter().any(|c| {
                        c.id != b.id && c.id != a.id
                            && (c.depth - b.depth).abs() < b.length + c.length
                            && !(Occupant { lateral: other, ..b }).apart(*c)
                    })
                    || self
                        .lanes
                        .get(&a.id)
                        .is_some_and(|x| (mine - x).abs() > 0.01)
                {
                    continue;
                }
                options.push((mine, other));
            }
            orders.retain(|(id, _)| *id != b.id);
            if let Some((mine, other)) = options
                .into_iter()
                .min_by(|x, y| (x.1 - b.lateral).abs().total_cmp(&(y.1 - b.lateral).abs()))
            {
                lane = mine;
                self.lanes.insert(a.id, mine);
                let target = *self.lanes.entry(b.id).or_insert(other);
                orders.push((
                    b.id,
                    Order::GiveWay {
                        lane: target,
                        depth: b.depth,
                    },
                ));
            } else {
                // Two loads cannot fit abreast. Back out on the approach
                // side to a landing before attempting to move laterally.
                // Keep the requester back until the landing is clear. Otherwise
                // they follow the retreat, pinning the other player sideways.
                clearing_landing = true;
                let landing = t.sign * (b.length + 0.63);
                if b.depth * t.sign < landing * t.sign - 0.02 {
                    orders.push((
                        b.id,
                        Order::GiveWay {
                            lane: b.lateral,
                            depth: landing,
                        },
                    ));
                } else {
                    let lateral = if b.lateral < 0. { -1. } else { 1. };
                    orders.push((
                        b.id,
                        Order::GiveWay {
                            lane: lane
                                + lateral * (a.left.max(a.right) + b.left.max(b.right) + 0.06),
                            depth: b.depth,
                        },
                    ));
                }
            }
        }
        if clearing_landing {
            orders.push((a.id, Order::Wait));
        } else if self.lanes.contains_key(&a.id) {
            orders.push((a.id, Order::Cross { lane }));
        }
        orders
    }
}

/// A short-lived steering constraint. It cannot inject motion into an idle
/// controller. The host applies passive steps separately on its fixed clock.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Default)]
pub enum Guidance {
    #[default]
    Free,
    Lane {
        side: [f32; 2],
        goal: [f32; 2],
        forward: [f32; 2],
    },
    Wait {
        inward: [f32; 2],
    },
    Yield {
        goal: [f32; 2],
    },
}
impl Guidance {
    pub fn steer(self, p: [f32; 2], v: [f32; 2]) -> [f32; 2] {
        let dot = |a: [f32; 2], b: [f32; 2]| a[0] * b[0] + a[1] * b[1];
        match self {
            Self::Free => v,
            Self::Yield { .. } => [0.; 2],
            Self::Wait { inward: n } => {
                let d = dot(v, n).max(0.);
                [v[0] - d * n[0], v[1] - d * n[1]]
            }
            Self::Lane {
                side,
                goal,
                forward,
            } => {
                let d = dot(v, forward);
                if d <= 0.05 {
                    return v;
                }
                let speed = v[0].hypot(v[1]);
                let s = (dot([goal[0] - p[0], goal[1] - p[1]], side) * 12.).clamp(-speed, speed);
                let along = (speed * speed - s * s).max(0.).sqrt();
                [
                    forward[0] * along + side[0] * s,
                    forward[1] * along + side[1] * s,
                ]
            }
        }
    }
    pub fn passive_step(self, p: [f32; 2], max: f32) -> [f32; 2] {
        let Self::Yield { goal } = self else {
            return [0.; 2];
        };
        let d = [goal[0] - p[0], goal[1] - p[1]];
        let scale = (max / d[0].hypot(d[1]).max(1e-6)).clamp(0., 1.);
        d.map(|v| v * scale)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn user(id: u32, depth: f32, approach: f32) -> Occupant {
        Occupant {
            id,
            lateral: 0.,
            depth,
            approach,
            left: 0.24,
            right: 0.24,
            length: 0.24,
            movable: true,
        }
    }
    #[test]
    fn pressure_belongs_to_the_requester() {
        let mut q = PassageQueue::default();
        let mut row = [user(1, 0.49, -1.), user(2, 0., 0.)];
        assert!(q.plan(10, 36, [-0.55, 0.65], &row).is_empty());
        row[1].id = 3;
        let plan = q.plan(46, 36, [-0.55, 0.65], &row);
        assert!(plan
            .iter()
            .any(|(id, o)| *id == 3 && matches!(o,Order::GiveWay{lane,..} if lane.abs()<=0.35)));
        row[0].approach = 0.;
        assert!(q.plan(47, 36, [-0.55, 0.65], &row).is_empty());
        assert!(q.owner().is_none());
    }
    #[test]
    fn do_not_follow_a_retreating_blocker_onto_the_landing() {
        let mut q = PassageQueue::default();
        let mut row = [user(1, 0.43, -1.), user(2, 0., 0.), user(3, 0., 0.)];
        row[1].lateral = -0.26;
        row[2].lateral = 0.26;
        q.plan(0, 36, [-0.57, 0.65], &row);
        let plan = q.plan(36, 36, [-0.57, 0.65], &row);
        assert!(plan.contains(&(1, Order::Wait)));
        assert!(plan
            .iter()
            .any(|&(id, o)| id == 3 && matches!(o,Order::GiveWay{depth,..} if depth < -0.6)));
        row[2].depth = -0.87;
        let plan = q.plan(76, 36, [-0.57, 0.65], &row);
        assert!(plan
            .iter()
            .any(|&(id, o)| id == 1 && matches!(o, Order::Cross { .. })));
    }
    #[test]
    fn exit_wins_then_entry() {
        let mut q = PassageQueue::default();
        let mut row = [user(1, -0.7, 1.), user(2, 0.7, -1.)];
        q.plan(0, 36, [-0.6, 0.6], &row);
        assert_eq!(q.owner(), Some(2));
        row[1] = user(3, 0.7, -1.);
        q.plan(1, 36, [-0.6, 0.6], &row);
        assert_eq!(q.owner(), Some(1));
    }
}

/// Bias only converging, almost head-on walkers, never a stationary pivot.
/// X/Z is right handed, so right of +Z is -X when walking into the scene.
pub fn pass_right(v: [f32; 2], peers: impl IntoIterator<Item = ([f32; 2], [f32; 2])>) -> [f32; 2] {
    pass_with_clearance(v, peers, 0.484)
}

/// Requested clearance is the combined radius including the contact margin.
/// The final capsule sweep remains authoritative, including in dense traffic.
pub fn pass_with_clearance(
    v: [f32; 2],
    peers: impl IntoIterator<Item = ([f32; 2], [f32; 2])>,
    clearance: f32,
) -> [f32; 2] {
    let speed = v[0].hypot(v[1]);
    if speed < 0.1 || !clearance.is_finite() || clearance <= 0. {
        return v;
    }
    let [x, z] = v.map(|a| a / speed);
    let mut amount = 0f32;
    let mut tangent = [0_f32; 2];

    let mut flank = [0.0_f32; 2];
    let mut room = [f32::INFINITY; 2];
    for ([dx, dz], [vx, vz]) in peers {
        let forward = dx * x + dz * z;
        let across = -dx * z + dz * x;
        // A dodge towards an occupied shoulder can leave both walkers stuck.
        // Check the one-step swept corridor without allocating candidate lists.
        let longitudinal = (forward - forward.clamp(0., speed / 60.)).abs();
        if longitudinal < clearance && across.abs() > clearance * 0.5 {
            let side = usize::from(across > 0.);
            let needed = (clearance * clearance - longitudinal * longitudinal).sqrt();
            let free = (across.abs() - needed).max(0.);
            room[side] = room[side].min(free);
            // A parallel contact leaves no room to pass when the next
            // walker approaches. Open a shoulder-width channel gradually
            // while walking, and only if the far side has space.
            let margin = 0.28 * clearance;
            let weight = (1. - free / margin).max(0.) * (1. - longitudinal / clearance);
            flank[side] = flank[side].max(weight);
        }
        let opposing = -(x * vx + z * vz);
        // The last authoritative velocity of two walkers at contact may
        // be zero. Retain passing intent for a closing stride only; a
        // stationary bystander farther away must not pull us off course.
        let closing = (speed + opposing).max(0.) / 60.;
        let touching = forward <= clearance + closing
            && opposing.abs() < 0.35
            && (forward - closing).max(0.).powi(2) + across * across < clearance * clearance;
        if !(0.05..1.6).contains(&forward)
            || (!touching && opposing < 0.35)
            || across.abs() >= clearance
        {
            continue;
        }
        // Use the largest required turn. Equal conflicts always choose the
        // same side, independently of roster iteration order.
        let turn = if across > clearance * 0.1 { -1. } else { 1. };
        // Steer only as much as the missing lateral clearance requires.
        // Continuing a full head-on dodge during a glance cuts into adjacent traffic.
        let gap = clearance - across.abs();
        // At arm's length prefer a sidestep to a forward push. Fade the
        // extra deflection outside contact, keeping glancing paths straight.
        let near = ((1.5 * clearance - forward) / (0.5 * clearance)).clamp(0., 1.);
        // An inward velocity at contact makes the final sweep reject
        // even an otherwise free diagonal stride. The tangent to the
        // peer's clearance circle is the shallowest non-intersecting
        // direction. Apply this floor only inside a single closing step.
        let r2 = forward * forward + across * across;
        if r2 <= (clearance + closing).powi(2) {
            // Avoid amplifying coordinate rounding at exact contact.
            let gap2 = r2 - clearance * clearance;
            let leg = if gap2 <= 4. * f32::EPSILON * r2 {
                0.
            } else {
                gap2.sqrt()
            };
            let sin = (forward * clearance - across.abs() * leg) / r2;
            let side = usize::from(turn > 0.);
            tangent[side] = tangent[side].max(sin);
        }
        let strength = (gap / forward).min(((1.6 - forward) * 0.65).min(0.6) + 0.28 * near);
        if strength > amount.abs() || (strength == amount.abs() && turn > 0.) {
            amount = strength * turn;
        }
    }
    let spread = (flank[0] - flank[1]) * 0.42;
    amount = (amount + spread).clamp(-0.88, 0.88);
    // Keep a moving pair on its own side of a flanking contact. Do not
    // switch sides to avoid a walker who is already passing on the left.
    let side = usize::from(amount > 0.);
    let needed = if amount != 0. { tangent[side] } else { 0. };
    amount = amount.signum()
        * amount
            .abs()
            .max(needed)
            .min(0.88)
            .min(60. * room[side] / speed);
    let along = (1. - amount * amount).sqrt();
    [
        speed * (x * along - z * amount),
        speed * (z * along + x * amount),
    ]
}
#[test]
fn facing_walkers_bias_opposite_sides_without_speed_boost() {
    let a = pass_right([0., 2.], [([0., 0.7], [0., -2.])]);
    let b = pass_right([0., -2.], [([0., -0.7], [0., 2.])]);
    assert!(a[0] < 0. && b[0] > 0. && a[0].hypot(a[1]) <= 2.00001);
    assert_eq!(pass_right([0., 2.], [([0., 0.7], [0., 0.])]), [0., 2.]);
}

#[test]
fn clear_parallel_lanes_do_not_dodge_into_a_third_walker() {
    let v = [3., 0.];
    assert_eq!(pass_right(v, [([0.5, 0.51], [-3., 0.])]), v);
    // The two lanes already clear a pair of 24 cm radius capsules.
    let lanes = [([0.5, 0.51], [-3., 0.]), ([0.5, -0.51], [-3., 0.])];
    assert_eq!(pass_right(v, lanes), pass_right(v, lanes.into_iter().rev()));
    let right = pass_right(v, [([0.5, -0.14], [-3., 0.])]);
    assert!(right[1] > 0. && right[0] > 0. && right[0].hypot(right[1]) <= 3.00001);
}

#[test]
fn a_close_flanking_peer_limits_a_head_on_dodge() {
    let oncoming = ([0.7, 0.], [-3., 0.]);
    let beside = ([0.05, 0.49], [0., 0.]);
    let step = pass_right([3., 0.], [oncoming, beside]);
    assert!(
        (0.0..=0.36001).contains(&step[1]),
        "steers into a shoulder {step:?}"
    );
    assert!((0.05 - step[0] / 60.).hypot(0.49 - step[1] / 60.) >= 0.484);
    let grazing = ([0.6, -0.47], [-3., 0.]);
    assert_eq!(
        pass_right([3., 0.], [beside, oncoming, grazing]),
        pass_right([3., 0.], [grazing, oncoming, beside])
    );
    assert!(step[0] > 0.);
}

#[test]
fn stalled_opposing_pair_can_restart_without_steering_around_a_distant_bystander() {
    let v = [3., 0.];
    let glancing = pass_right(v, [([0.49, 0.08], [0., 0.])]);
    assert!(glancing[1] < 0. && glancing[0] > 0.);
    assert_eq!(pass_right(v, [([0.75, 0.08], [0., 0.])]), v);
    assert_eq!(pass_right(v, [([0.49, 0.08], [3., 0.])]), v);
}

#[test]
fn grazing_conflict_does_not_cut_across_the_next_lane() {
    let v = pass_right([3., 0.], [([0.82, 0.47], [-3., 0.])]);
    assert!(v[0] > 2.95 && (-0.2..0.).contains(&v[1]), "{v:?}");
}

#[test]
fn shoulder_pressure_cancels_in_a_balanced_row_and_never_pushes_an_idle_actor() {
    let row = [([0., -0.49], [2., 0.]), ([0., 0.49], [-2., 0.])];
    assert_eq!(pass_right([2., 0.], row), [2., 0.]);
    assert_eq!(pass_right([0., 0.], [row[0]]), [0., 0.]);
    assert!(pass_right([2., 0.], [row[0]])[1] > 0.);
}

#[test]
fn imminent_head_on_contact_prefers_an_open_shoulder_to_pushing_forward() {
    let v = pass_right([3., 0.], [([0.50, 0.], [-2., 0.])]);
    assert!(v[1] > v[0] && v[0] > 0.);
    assert!((v[0].hypot(v[1]) - 3.).abs() < 1e-5);
}

#[test]
fn a_contact_on_a_diagonal_opens_when_the_other_shoulder_is_clear() {
    let r = 0.484_f32;
    for x in [0.21_f32, 0.31, 0.37, 0.4] {
        for speed in [1., 2., 4.84] {
            for side in [-1., 1.] {
                let z = side * (r * r - x * x).sqrt();
                let v = pass_right([speed, 0.], [([x, z], [-1., 0.])]);
                assert!(
                    v[0] > 0. && x * v[0] + z * v[1] <= 1e-5,
                    "inward step {v:?} at {x},{z}"
                );
            }
        }
    }
}

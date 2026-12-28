//! On-demand clearance queries for passages without authored markers.
//! The host checks the swept footprint against the world, excluding the pair.
//! All positions, extents and velocities are in metres and seconds.
use super::Guidance;

type Point = [f32; 2];
fn shifted(p: Point, axis: Point, d: f32) -> Point {
    [p[0] + axis[0] * d, p[1] + axis[1] * d]
}
fn dot(a: Point, b: Point) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}
fn delta(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}
fn length(p: Point) -> f32 {
    p[0].hypot(p[1])
}

/// Conservative footprint measured about the pivot, including carried shapes.
#[derive(Clone, Copy, Debug)]
pub struct Walker {
    pub position: Point,
    pub velocity: Point,
    pub radius: f32,
    pub reach: f32,
}

#[derive(Clone, Copy)]
struct Route {
    forward: Point,
    side: Point,
    turn: Point,
    refuge: Point,
    lane: Point,
    clearance: f32,
    since: u64,
}
/// For Width, test the requester's footprint against geometry and free items
/// only. For actual routes, include bystanders as well. Other people alone
/// must never turn an open plaza into a passage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbePath {
    Width,
    Advance,
    Yield,
}
/// One directed encounter. Drop when either participant leaves the interest set.
/// Host path queries include both endpoints and all intermediate supports.
#[derive(Default)]
pub struct PassageProbe {
    pressure: Option<(u64, Point, Point)>,
    route: Option<Route>,
    next: u64,
}
impl PassageProbe {
    pub fn active(&self) -> bool {
        self.route.is_some()
    }
    pub fn since(&self) -> Option<u64> {
        self.pressure.map(|p| p.0)
    }
    pub fn update(
        &mut self,
        tick: u64,
        delay: u64,
        a: Walker,
        b: Walker,
        mut clear: impl FnMut(ProbePath, Point, Point) -> bool,
    ) -> Option<[Guidance; 2]> {
        let speed = length(a.velocity);
        if !speed.is_finite()
            || speed < 0.25
            || [a, b].iter().any(|p| {
                !p.radius.is_finite()
                    || p.radius <= 0.
                    || !p.reach.is_finite()
                    || p.reach <= 0.
                    || !length(p.position).is_finite()
                    || !length(p.velocity).is_finite()
            })
        {
            *self = Self::default();
            return None;
        }
        let forward = a.velocity.map(|x| x / speed);
        let side = [-forward[1], forward[0]];
        let separation = a.radius + b.radius + 0.025;
        let gap = delta(b.position, a.position);
        if let Some(r) = self.route {
            if dot(r.forward, forward) < 0.8
                || tick.saturating_sub(r.since) > 180
                || dot(delta(r.refuge, a.position), r.forward) < -a.reach - b.reach
                || (separation - r.clearance).abs() > 0.01
                || length(gap) > 2.6
            {
                *self = Self::default();
                return None;
            }
        } else {
            if dot(gap, forward) <= 0.
                || dot(gap, side).abs() >= separation
                || length(gap) > a.reach + b.reach + 0.085
                || dot(b.velocity, forward) > 0.2
            {
                *self = Self::default();
                return None;
            }
            let (since, start, axis) = *self.pressure.get_or_insert((tick, a.position, forward));
            if length(delta(a.position, start)) > 0.075 || dot(axis, forward) < 0.94 {
                self.pressure = Some((tick, a.position, forward));
                return None;
            }
            if tick.saturating_sub(since) < delay || tick < self.next {
                return None;
            }
            // Bound the cost for face-to-face conversations and immovable obstacles.
            self.next = tick + 12;
            let origin = b.position;
            let exit = shifted(origin, forward, a.reach.max(0.25));
            if !clear(ProbePath::Advance, a.position, origin)
                || !clear(ProbePath::Advance, origin, exit)
            {
                return None;
            }
            // The surface already includes the body's radius. Measure allowable
            // pivot travel, never inflate the map a second time.
            let mut best: Option<(f32, Route)> = None;
            for sign in [1., -1.] {
                let axis = side.map(|v| v * sign);
                let mut lo = 0.;
                let mut hi = separation;
                if clear(ProbePath::Width, origin, shifted(origin, axis, hi)) {
                    return None;
                }
                for _ in 0..6 {
                    let mid = (lo + hi) * 0.5;
                    if clear(ProbePath::Width, origin, shifted(origin, axis, mid)) {
                        lo = mid
                    } else {
                        hi = mid
                    }
                }
                // Leave a margin for contact skin and sample alternate lanes
                // if the route narrows just before or just beyond the blocker.
                for j in 0..=6 {
                    let lane = (lo - 0.012 - j as f32 * 0.04).max(0.);
                    let shift = separation - lane;
                    if shift > 0.35 {
                        break;
                    }
                    let refuge = shifted(origin, axis, -shift);
                    let across = shifted(origin, axis, lane);
                    let entry = shifted(
                        a.position,
                        axis,
                        lane - dot(delta(a.position, origin), axis),
                    );
                    if clear(ProbePath::Yield, origin, refuge)
                        && clear(ProbePath::Advance, a.position, entry)
                        && clear(ProbePath::Advance, entry, shifted(exit, axis, lane))
                    {
                        if best.is_none_or(|(cost, _)| shift < cost) {
                            best = Some((
                                shift,
                                Route {
                                    forward,
                                    side,
                                    turn: origin,
                                    refuge,
                                    lane: across,
                                    clearance: separation,
                                    since: tick,
                                },
                            ));
                        }
                        break;
                    }
                }
            }
            // Single file. Retreat only if there is a reachable pocket, never
            // march a stationary actor indefinitely down a long corridor.
            if best.is_none() {
                'search: for n in 1..=5 {
                    let turn = shifted(origin, forward, n as f32 * 0.22);
                    if !clear(ProbePath::Yield, origin, turn)
                        || !clear(ProbePath::Advance, origin, shifted(turn, forward, 0.25))
                    {
                        break;
                    }
                    for sign in [-1., 1.] {
                        let refuge = shifted(turn, side, sign * separation);
                        if clear(ProbePath::Yield, turn, refuge) {
                            best = Some((
                                separation,
                                Route {
                                    forward,
                                    side,
                                    turn,
                                    refuge,
                                    lane: origin,
                                    clearance: separation,
                                    since: tick,
                                },
                            ));
                            break 'search;
                        }
                    }
                }
            }
            self.route = Some(best?.1);
        }
        let r = self.route?;
        let retreat = dot(delta(r.turn, b.position), r.forward) > 0.005;
        let goal = if retreat { r.turn } else { r.refuge };
        let remaining = length(delta(goal, b.position));
        if remaining > 0.005
            && (!clear(ProbePath::Yield, b.position, goal)
                || (retreat && !clear(ProbePath::Yield, r.turn, r.refuge)))
        {
            *self = Self::default();
            return None;
        }
        let walker = if retreat || remaining > 0.005 {
            Guidance::Wait { inward: r.forward }
        } else {
            Guidance::Lane {
                side: r.side,
                goal: r.lane,
                forward: r.forward,
            }
        };
        Some([walker, Guidance::Yield { goal }])
    }
}
/// Keeps ongoing commitments ahead of new pairs. A host supplies only nearby,
/// mutually visible walkers on the same support. An omitted pair loses its place.
#[derive(Default)]
pub struct PassageDiscovery {
    probes: std::collections::BTreeMap<(u32, u32), PassageProbe>,
}
impl PassageDiscovery {
    pub fn plan(
        &mut self,
        tick: u64,
        delay: u64,
        mut pairs: Vec<[(u32, Walker); 2]>,
        mut clear: impl FnMut(u32, u32, ProbePath, Point, Point) -> bool,
    ) -> Vec<(u32, Guidance)> {
        pairs.sort_by_key(|[(i, _), (j, _)]| {
            let p = self.probes.get(&(*i, *j));
            (
                !p.is_some_and(PassageProbe::active),
                p.and_then(PassageProbe::since).unwrap_or(tick),
                *i,
                *j,
            )
        });
        let mut busy = std::collections::BTreeSet::new();
        let mut next = std::collections::BTreeMap::new();
        let mut out = Vec::new();
        for [(i, a), (j, b)] in pairs {
            if i == j || busy.contains(&i) || busy.contains(&j) || next.contains_key(&(i, j)) {
                continue;
            }
            let mut p = self.probes.remove(&(i, j)).unwrap_or_default();
            if let Some([first, second]) = p.update(tick, delay, a, b, |path, from, to| {
                if path == ProbePath::Yield {
                    clear(j, i, path, from, to)
                } else {
                    clear(i, j, path, from, to)
                }
            }) {
                busy.extend([i, j]);
                out.extend([(i, first), (j, second)]);
            }
            if p.since().is_some() {
                next.insert((i, j), p);
            }
        }
        self.probes = next;
        out
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn walker(x: f32, v: f32) -> Walker {
        Walker {
            position: [x, 0.],
            velocity: [v, 0.],
            radius: 0.24,
            reach: 0.24,
        }
    }
    fn ready() -> PassageProbe {
        let mut p = PassageProbe::default();
        assert!(p
            .update(0, 36, walker(-0.49, 1.), walker(0., 0.), |_, _, _| panic!())
            .is_none());
        p
    }
    #[test]
    fn competing_requests_are_exclusive_and_leave_no_stale_timer() {
        let mut p = PassageDiscovery::default();
        let pairs = vec![
            [(4, walker(-0.49, 1.)), (2, walker(0., 0.))],
            [(1, walker(0.49, -1.)), (2, walker(0., 0.))],
        ];
        let clear = |_: u32, _: u32, _: ProbePath, _: Point, to: Point| to[1].abs() < 0.39;
        assert!(p.plan(1, 36, pairs.clone(), clear).is_empty());
        let out = p.plan(37, 36, pairs.clone(), clear);
        assert_eq!(out.iter().map(|p| p.0).collect::<Vec<_>>(), [1, 2]);
        assert!(p.plan(38, 36, vec![], clear).is_empty());
        assert!(p.plan(39, 36, pairs, clear).is_empty());
    }
    #[test]
    fn open_space_one_wall_and_disconnected_rooms_leave_idle_people_alone() {
        let a = walker(-0.49, 1.);
        let b = walker(0., 0.);
        assert!(ready().update(36, 36, a, b, |_, _, _| true).is_none());
        assert!(ready().update(36, 36, a, b, |_, _, p| p[1] < 0.2).is_none());
        assert!(ready()
            .update(36, 36, a, b, |_, from, p| from[0] * p[0] > 0.
                && p[1].abs() < 0.4)
            .is_none());
    }
    #[test]
    fn a_crowd_is_not_a_corridor() {
        assert!(ready()
            .update(
                36,
                36,
                walker(-0.49, 1.),
                walker(0., 0.),
                |kind, _, to| kind == ProbePath::Width || to[1].abs() < 0.36
            )
            .is_none());
    }
    #[test]
    fn short_step_and_stable_lane_after_continuous_pressure() {
        let mut p = ready();
        let a = walker(-0.49, 1.);
        let mut b = walker(0., 0.);
        let query = |_: ProbePath, _: Point, to: Point| to[1].abs() <= 0.36;
        assert!(p.update(35, 36, a, b, query).is_none());
        let [Guidance::Wait { .. }, Guidance::Yield { goal }] =
            p.update(36, 36, a, b, query).unwrap()
        else {
            panic!()
        };
        assert!((0.15..0.18).contains(&goal[1].abs()));
        b.position = goal;
        let [Guidance::Lane { goal: g, .. }, _] = p.update(45, 36, a, b, query).unwrap() else {
            panic!()
        };
        assert!((g[1] - goal[1]).abs() > 0.5);
        assert!(p.update(46, 36, walker(-0.49, 0.), b, query).is_none());
    }
    #[test]
    fn single_file_requires_a_refuge_that_stays_clear() {
        let mut p = ready();
        let a = walker(-0.49, 1.);
        let b = walker(0., 0.);
        let aisle = |_: ProbePath, _: Point, to: Point| to[1].abs() < 0.15;
        assert!(p.update(36, 36, a, b, aisle).is_none());
        let [_, Guidance::Yield { goal }] = p
            .update(48, 36, a, b, |_, _, to| to[0] > 0.6 || to[1].abs() < 0.15)
            .unwrap()
        else {
            panic!()
        };
        assert!((0.6..0.7).contains(&goal[0]));
        assert!(p.update(49, 36, a, b, aisle).is_none());
    }
}

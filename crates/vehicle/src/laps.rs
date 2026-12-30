//! Lap timing from distinct route metres and a forward finish crossing.

use std::{collections::HashMap, sync::Arc};

/// Default share of the route that may be skipped and still count a lap.
pub const DEFAULT_MAX_CUT: f64 = 0.1;
/// Default search radius and finish-gate half-width, in metres.
pub const DEFAULT_VERGE: f64 = 16.0;

#[derive(Clone)]
struct Track {
    meters: Vec<f64>,
    length: f64,
    cells: HashMap<i64, Vec<usize>>,
    verge: f64,
}

fn cell_key(x: i32, z: i32) -> i64 {
    i64::from(x) * 65536 + i64::from(z)
}

impl Track {
    // Measure distinct metres of the route, not distance driven. A detour or a
    // spin cannot pay for an unrelated shortcut by running up the odometer.
    fn measure(route: &[[f64; 2]], verge: f64) -> Self {
        let mut meters = vec![0.0; route.len() + 1];
        let mut cells: HashMap<i64, Vec<usize>> = HashMap::new();
        for i in 0..route.len() {
            let [x, z] = route[i];
            let [u, v] = route[(i + 1) % route.len()];
            meters[i + 1] = meters[i] + libm::hypot(x - u, z - v);
            // Preindex the nearby ~1 m route samples once for the whole grid.
            let ax0 = (x / verge).floor() as i32 - 1;
            let ax1 = (x / verge).floor() as i32 + 1;
            let bz0 = (z / verge).floor() as i32 - 1;
            let bz1 = (z / verge).floor() as i32 + 1;
            for a in ax0..=ax1 {
                for b in bz0..=bz1 {
                    cells.entry(cell_key(a, b)).or_default().push(i);
                }
            }
        }
        let length = *meters.last().unwrap_or(&0.0);
        Self {
            meters,
            length,
            cells,
            verge,
        }
    }

    fn nearest(&self, route: &[[f64; 2]], x: f64, z: f64, verge: f64) -> i32 {
        let Some(candidates) = self.cells.get(&cell_key(
            (x / verge).floor() as i32,
            (z / verge).floor() as i32,
        )) else {
            return -1;
        };
        let mut best = verge * verge;
        let mut index = -1;
        for &i in candidates {
            let dx = x - route[i][0];
            let dz = z - route[i][1];
            let distance = dx * dx + dz * dz;
            if distance <= best {
                best = distance;
                index = i as i32;
            }
        }
        index
    }
}

#[derive(Clone)]
pub struct LapTimer {
    pub lap: u32,
    pub elapsed: f64,
    pub last: Option<f64>,
    pub best: Option<f64>,
    pub missed: bool,
    pub last_cut: f64,
    pub crossing: Option<f64>,
    /// Share of the route that may be skipped and still count a lap.
    pub max_cut: f64,
    /// Search radius and finish-gate half-width, in metres.
    pub verge: f64,
    finish: [f64; 4],
    #[allow(dead_code)]
    gates: Arc<[[f64; 4]]>,
    route: Arc<[[f64; 2]]>,
    track: Arc<Track>,
    visited: Vec<u8>,
    index: i32,
    tick: Option<f64>,
    covered: f64,
    position: f64,
    x: f64,
    z: f64,
    side: f64,
}

impl LapTimer {
    pub fn new(gates: &[[f64; 4]], route: &[[f64; 2]]) -> Self {
        let finish = gates.first().copied().unwrap_or([0.0; 4]);
        let mut timer = Self {
            lap: 0,
            elapsed: 0.0,
            last: None,
            best: None,
            missed: false,
            last_cut: 0.0,
            crossing: None,
            max_cut: DEFAULT_MAX_CUT,
            verge: DEFAULT_VERGE,
            finish,
            gates: Arc::from(gates),
            route: Arc::from(route),
            track: Arc::new(Track::measure(route, DEFAULT_VERGE)),
            visited: vec![0; route.len()],
            index: -1,
            tick: None,
            covered: 0.0,
            position: 0.0,
            x: 0.0,
            z: 0.0,
            side: 0.0,
        };
        timer.reset();
        timer
    }

    fn ensure_index(&mut self) {
        if self.track.verge != self.verge {
            self.track = Arc::new(Track::measure(&self.route, self.verge));
        }
    }

    pub fn reset(&mut self) {
        self.lap = 0;
        self.elapsed = 0.0;
        self.last = None;
        self.missed = false;
        self.last_cut = 0.0;
        self.crossing = None;
        self.index = -1;
        self.tick = None;
        self.covered = 0.0;
        self.position = 0.0;
        self.visited.fill(0);
    }

    // A recovery is not a driven segment or a finish-line crossing.
    pub fn discontinuity(&mut self) {
        self.tick = None;
        self.index = -1;
    }

    // Only credit a continuous, forward movement along the same branch.
    // The other arm of a hairpin may be very close in world coordinates.
    fn credit(&mut self, from: i32, to: i32, travel: f64) {
        if from < 0 || to <= from {
            return;
        }
        let from = from as usize;
        let to = to as usize;
        if self.track.meters[to] - self.track.meters[from] > (2.0 + travel * 3.0).min(6.0) {
            return;
        }
        for i in from..to {
            if self.visited[i] != 0 {
                continue;
            }
            self.visited[i] = 1;
            self.covered += self.track.meters[i + 1] - self.track.meters[i];
        }
    }

    pub fn step(&mut self, x: f32, z: f32, tick: f32) {
        self.ensure_index();
        let x = f64::from(x);
        let z = f64::from(z);
        let tick = f64::from(tick);
        let [gx, gz, fx, fz] = self.finish;
        let side = (x - gx) * fx + (z - gz) * fz;
        // A position just short of the finish can already round to sample zero.
        let sample = self.track.nearest(&self.route, x, z, self.verge);
        let next = if sample == 0 && side < 0.0 {
            self.visited.len() as i32
        } else {
            sample
        };
        if let Some(prev_tick) = self.tick {
            let travel = libm::hypot(x - self.x, z - self.z);
            let mut hit = false;
            if self.side < 0.0 && side >= 0.0 {
                let t = self.side / (self.side - side);
                let dx = self.x + (x - self.x) * t - gx;
                let dz = self.z + (z - self.z) * t - gz;
                if (dx * fz - dz * fx).abs() <= self.verge {
                    hit = true;
                    let crossing = prev_tick + (tick - prev_tick) * t;
                    if let Some(prev_crossing) = self.crossing {
                        self.credit(self.index, self.visited.len() as i32, travel);
                        self.last_cut = (1.0 - self.covered / self.track.length).max(0.0);
                        self.missed = self.last_cut > self.max_cut + 1e-9;
                        if !self.missed {
                            self.lap += 1;
                            let last = (crossing - prev_crossing) / 60.0;
                            self.last = Some(last);
                            self.best = Some(self.best.map_or(last, |best| best.min(last)));
                        }
                    }
                    self.crossing = Some(crossing);
                    self.visited.fill(0);
                    self.covered = 0.0;
                    self.position = 0.0;
                    self.credit(0, next, travel);
                }
            }
            if !hit && self.crossing.is_some() {
                self.credit(self.index, next, travel);
            }
        }
        self.x = x;
        self.z = z;
        self.side = side;
        self.tick = Some(tick);
        self.index = next;
        if let Some(crossing) = self.crossing {
            self.elapsed = (tick - crossing) / 60.0;
            if next >= 0 {
                // A reverse crossing or a jump to another branch can't take the lead.
                self.position = self.track.meters[next as usize]
                    .min(self.covered + self.max_cut * self.track.length);
            }
        } else {
            self.position = -libm::hypot(x - gx, z - gz);
        }
    }

    pub fn progress(&self) -> f64 {
        f64::from(self.lap) + self.position / self.track.length
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A 400 m square with start/finish midway down the first straight.
    fn road() -> Vec<[f64; 2]> {
        (0..400)
            .map(|i| {
                if i < 50 {
                    [i as f64, 0.0]
                } else if i < 150 {
                    [50.0, (i - 50) as f64]
                } else if i < 250 {
                    [(200 - i) as f64, 100.0]
                } else if i < 350 {
                    [-50.0, (350 - i) as f64]
                } else {
                    [(i - 400) as f64, 0.0]
                }
            })
            .collect()
    }

    fn timer() -> LapTimer {
        LapTimer::new(&[[0.0, 0.0, 1.0, 0.0]], &road())
    }

    #[test]
    fn checkpoint_shares_track_but_keeps_coverage_and_reindexing_private() {
        let source = timer();
        let mut branch = source.clone();
        assert!(Arc::ptr_eq(&source.track, &branch.track));
        assert!(Arc::ptr_eq(&source.route, &branch.route));
        assert!(Arc::ptr_eq(&source.gates, &branch.gates));
        branch.credit(0, 2, 2.);
        assert_eq!(source.covered, 0.);
        assert_eq!(source.visited[0], 0);
        assert_eq!(branch.visited[0], 1);
        branch.verge = 8.;
        branch.step(0., 0., 0.);
        assert!(!Arc::ptr_eq(&source.track, &branch.track));
        assert_eq!(source.track.verge, DEFAULT_VERGE);
        assert_eq!(branch.track.verge, 8.);
    }

    fn travel(t: &mut LapTimer, from: i32, to: i32, offset: f32) {
        let road = road();
        let dir = if to == from { 1 } else { (to - from).signum() };
        let mut i = from;
        while dir * (to - i) >= 0 {
            let p = road[((i + 400) % 400) as usize];
            t.step(p[0] as f32, p[1] as f32, offset + (i * dir) as f32);
            i += dir;
        }
    }

    fn close_to(actual: f64, expected: f64, digits: i32) {
        let tol = 0.5 * 10f64.powi(-digits);
        assert!(
            (actual - expected).abs() < tol,
            "{actual} is not close to {expected} within {digits} digits"
        );
    }

    #[test]
    fn forward_finish_interpolates_time_and_reset_preserves_personal_best() {
        let mut t = timer();
        t.step(-1.0, 0.0, 0.0);
        t.step(1.0, 0.0, 1.0);
        travel(&mut t, 2, 399, 0.0);
        t.step(3.0, 0.0, 400.0);
        assert_eq!(t.lap, 1);
        close_to(t.last.unwrap(), (399.25 - 0.5) / 60.0, 9);
        close_to(t.elapsed, 0.75 / 60.0, 9);
        let best = t.best;
        t.reset();
        assert_eq!(t.best, best);
        assert_eq!(t.last, None);
        assert_eq!(t.elapsed, 0.0);
        assert_eq!(t.lap, 0);
    }

    #[test]
    fn exactly_ten_percent_may_be_skipped_but_a_larger_cut_only_rejects_this_lap() {
        for skip in [40, 41] {
            let mut t = timer();
            travel(&mut t, -2, 80, 0.0);
            travel(&mut t, 80 + skip, 400, 0.0);
            assert_eq!(t.lap, if skip == 40 { 1 } else { 0 });
            close_to(t.last_cut, skip as f64 / 400.0, 8);
            if skip > 40 {
                assert_eq!(t.best, None);
            }
            travel(&mut t, 401, 800, 0.0);
            assert_eq!(t.lap, if skip == 40 { 2 } else { 1 });
            assert!(!t.missed);
            close_to(t.last.unwrap(), 400.0 / 60.0, 2);
        }
    }

    #[test]
    fn reverse_finish_and_repeated_distance_do_not_grant_a_lap() {
        let mut t = timer();
        t.step(1.0, 0.0, 0.0);
        t.step(-1.0, 0.0, 1.0);
        assert_eq!(t.crossing, None);
        travel(&mut t, 0, 180, 2.0);
        travel(&mut t, 179, 60, 362.0);
        travel(&mut t, 61, 180, 242.0);
        travel(&mut t, 250, 400, 242.0);
        assert_eq!(t.lap, 0);
        close_to(t.last_cut, 70.0 / 400.0, 2);
    }

    #[test]
    fn a_spin_reversing_and_returning_at_the_same_point_cost_time_only() {
        let mut t = timer();
        travel(&mut t, -1, 90, 0.0);
        t.step(97.0, 40.0, 91.0);
        t.step(50.0, 40.0, 122.0);
        travel(&mut t, 89, 81, 212.0);
        travel(&mut t, 82, 400, 50.0);
        assert_eq!(t.lap, 1);
        close_to(t.last_cut, 0.0, 2);
        close_to(t.last.unwrap(), 450.0 / 60.0, 2);
    }

    #[test]
    fn cloned_lap_timer_continues_independently() {
        let mut live = timer();
        travel(&mut live, -2, 180, 0.0);
        assert!(live.crossing.is_some());
        assert!(live.covered > 50.0);
        assert_eq!(live.lap, 0);

        let covered = live.covered;
        let index = live.index;
        let tick = live.tick;
        let visited = live.visited.clone();
        let mut fork = live.clone();
        let mut twin = live.clone();
        assert_eq!(fork.covered, covered);
        assert_eq!(fork.index, index);
        assert_eq!(fork.tick, tick);
        assert_eq!(fork.visited, visited);
        assert_eq!(fork.track.meters, live.track.meters);

        travel(&mut live, 181, 400, 0.0);
        travel(&mut twin, 181, 400, 0.0);
        assert_eq!(live.lap, 1);
        assert_eq!(live.lap, twin.lap);
        assert_eq!(live.last, twin.last);
        assert_eq!(live.best, twin.best);
        assert_eq!(live.covered, twin.covered);
        assert_eq!(fork.covered, covered);
        assert_eq!(fork.lap, 0);
        assert_eq!(fork.visited, visited);

        travel(&mut fork, 240, 400, 180.0);
        assert_eq!(fork.lap, 0);
        assert!(fork.missed);
        assert!(fork.last_cut > DEFAULT_MAX_CUT);
        assert_eq!(live.lap, 1);
        assert!(!live.missed);
    }
}

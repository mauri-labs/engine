//! Close-quarters pressure and rear-quarter nudge logic for pro/expert AI pilots.

fn clamp(x: f64, a: f64, b: f64) -> f64 {
    x.clamp(a, b)
}

#[derive(Clone, Copy, Debug)]
struct Rival {
    id: usize,
    gap: f64,
    off: f64,
    side: f64,
    spd: f64,
    score: f64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Attack {
    pub lane: f64,
    pub goal: f64,
}

#[derive(Clone, Debug)]
pub(super) struct Pressure {
    index: usize,
    level: usize,
    pub cool: i32,
    target: Option<usize>,
    pub hold: u32,
}

impl Pressure {
    pub fn new(index: usize, level: usize) -> Self {
        Self {
            index,
            level: level.min(3),
            cool: 0,
            target: None,
            hold: 0,
        }
    }

    fn abort(&mut self, wait: i32) -> Option<Attack> {
        self.target = None;
        self.hold = 0;
        self.cool = wait;
        None
    }

    fn pick<'a>(
        &self,
        route: &[[f64; 2]],
        frame: &[f32; 36],
        others: impl IntoIterator<Item = &'a (usize, [f32; 36])>,
        n: usize,
        my_lat: f64,
        v: f64,
    ) -> Option<Rival> {
        let mut best: Option<Rival> = None;
        let expert = self.level == 3;
        for &(id, ref o) in others {
            if let Some(target) = self.target {
                if id != target {
                    continue;
                }
            }
            let dist = (o[0] as f64 - frame[0] as f64).hypot(o[2] as f64 - frame[2] as f64);
            if !(1.1..=11.0).contains(&dist) {
                continue;
            }
            let (j, _) = super::nearest(route, o[0] as f64, o[2] as f64, n, 22);
            let gap = super::gap(route.len(), n, j);
            if gap < 0 || gap > if expert { 9 } else { 8 } {
                continue;
            }
            let (tx, tz) = super::tangent(route, j);
            let spd = o[7] as f64 * tx + o[9] as f64 * tz;
            let max_spd = v + if self.hold > 0 {
                2.5
            } else if expert {
                1.4
            } else {
                0.6
            };
            if spd < 3.5 || spd > max_spd {
                continue;
            }
            let off = super::lateral(route, j, o[0] as f64, o[2] as f64);
            let side = off - my_lat;
            if side.abs() < 0.18 || side.abs() > if expert { 4.6 } else { 4.0 } {
                continue;
            }
            let score = gap as f64 + side.abs() * 0.35;
            if best.map_or(true, |b| score < b.score) {
                best = Some(Rival {
                    id,
                    gap: gap as f64,
                    off,
                    side,
                    spd,
                    score,
                });
            }
        }
        best
    }

    fn aim(&self, rival: Rival, v: f64, width: f64, expert: bool) -> Attack {
        let toward = if rival.side < 0.0 { -1.0 } else { 1.0 };
        // Line up alongside the rear corner, then steer in as our front
        // bumper reaches the other car. The contact solver decides the outcome.
        let close = clamp((5.5 - rival.gap) / 3.0, 0.0, 1.0);
        let bite = (if expert { 0.73 } else { 1.18 }) - close * (if expert { 1.6 } else { 1.14 })
            + (self.index & 1) as f64 * 0.04;
        let lane = clamp(rival.off - toward * bite, -(width - 0.45), width - 0.45);
        let goal =
            (rival.spd + if expert { 3.4 } else { 2.1 }).max(v + if expert { 1.5 } else { 0.7 });
        Attack { lane, goal }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn choose<'a>(
        &mut self,
        route: &[[f64; 2]],
        width: f64,
        attack_wait: i32,
        frame: &[f32; 36],
        others: impl IntoIterator<Item = &'a (usize, [f32; 36])>,
        n: usize,
        my_lat: f64,
        v: f64,
        curve: f64,
    ) -> Option<Attack> {
        if self.cool > 0 {
            self.cool -= 1;
        }
        if self.level < 2 {
            return None;
        }
        let expert = self.level == 3;
        let width = if width > 0.0 { width } else { 5.2 };
        // JS adds signed style.attackWait and stores the sum on cool, including negatives.
        let wait = (if expert { 40 } else { 52 }) + attack_wait;
        let wall = my_lat.abs() > width - 1.1;
        let tight = curve.abs() > if expert { 0.57 } else { 0.39 };
        if tight || wall {
            return if self.hold > 0 {
                self.abort(wait)
            } else {
                None
            };
        }
        if self.hold == 0 && (self.cool != 0 || v < 11.0) {
            return None;
        }
        let rival = self.pick(route, frame, others, n, my_lat, v);
        if self.hold > 0 {
            self.hold -= 1;
            let Some(rival) = rival else {
                return self.abort(wait);
            };
            if self.hold == 0 {
                return self.abort(wait);
            }
            return Some(self.aim(rival, v, width, expert));
        }
        let rival = rival?;
        self.target = Some(rival.id);
        self.hold = if expert { 39 } else { 35 };
        Some(self.aim(rival, v, width, expert))
    }
}

//! Racing pilot with route planning, passing and obstacle avoidance.

#[path = "pressure.rs"]
mod pressure;

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

use crate::drivers::Style;
use crate::line::{predict_speed, racing_line, Skill};
use pressure::Pressure;

const DEFAULT_LANES: [f64; 5] = [-2.6, 2.8, 0.0, -1.55, 1.7];
const PLAN_CACHE_CAP: usize = 48;

fn clamp(x: f64, a: f64, b: f64) -> f64 {
    x.clamp(a, b)
}

fn f32_store(x: f64) -> f64 {
    f64::from(x as f32)
}

#[derive(Clone, Copy)]
struct PilotSkill {
    yaw: f64,
    max: f64,
    lateral: f64,
    min: f64,
    brake: f64,
    ahead: f64,
    preview: f64,
    apex: f64,
    entry: f64,
    look: usize,
    width: f64,
    paces: [f64; 5],
}

impl PilotSkill {
    fn line_skill(&self, max: f64) -> Skill {
        Skill {
            yaw: self.yaw,
            max,
            lateral: self.lateral,
            brake: self.brake,
            min: self.min,
        }
    }
}

// Limits in metres and seconds. All drivers use the same physical car.
// The faster profiles use a larger share of the road on corner entry.
const SKILLS: [PilotSkill; 4] = [
    PilotSkill {
        max: 27.5,
        yaw: 1.1,
        lateral: 25.0,
        min: 12.0,
        brake: 8.6,
        ahead: 4.4,
        preview: 0.28,
        apex: 0.85,
        entry: 0.7,
        look: 5,
        width: 4.15,
        paces: [0.8, 0.77, 0.82, 0.785, 0.795],
    },
    PilotSkill {
        max: 33.25,
        yaw: 1.35,
        lateral: 33.0,
        min: 13.5,
        brake: 12.0,
        ahead: 4.7,
        preview: 0.31,
        apex: 1.35,
        entry: 1.05,
        look: 3,
        width: 4.85,
        paces: [0.98, 0.945, 1.015, 0.962, 0.988],
    },
    PilotSkill {
        max: 33.25,
        yaw: 1.42,
        lateral: 35.0,
        min: 13.5,
        brake: 12.1,
        ahead: 4.9,
        preview: 0.32,
        apex: 1.62,
        entry: 1.28,
        look: 3,
        width: 5.25,
        paces: [1.0, 0.992, 1.012, 0.996, 1.004],
    },
    PilotSkill {
        max: 33.25,
        yaw: 1.51,
        lateral: 41.0,
        min: 14.0,
        brake: 13.0,
        ahead: 5.0,
        preview: 0.35,
        apex: 3.7,
        entry: 1.2,
        look: 3,
        width: 5.4,
        paces: [1.0, 1.0, 1.012, 0.965, 0.984],
    },
];

#[derive(Clone, Debug, PartialEq)]
struct Plan {
    speed: Vec<f64>,
    fast: Vec<f64>,
    bend: Vec<f64>,
    path: Option<Vec<f64>>,
}

#[derive(Clone)]
struct Nearby {
    gap: isize,
    offset: f64,
    speed: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PlanKey {
    level: u8,
    route: Vec<[u64; 2]>,
}

struct PlanCache {
    slots: HashMap<PlanKey, Plan>,
    order: VecDeque<PlanKey>,
}

fn route_key(route: &[[f64; 2]], level: usize) -> PlanKey {
    PlanKey {
        level: level as u8,
        route: route
            .iter()
            .map(|p| [p[0].to_bits(), p[1].to_bits()])
            .collect(),
    }
}

fn plan_cache() -> &'static Mutex<PlanCache> {
    static CACHE: OnceLock<Mutex<PlanCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(PlanCache {
            slots: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

fn cached_plan(route: &[[f64; 2]], level: usize) -> Plan {
    let key = route_key(route, level);
    {
        let cache = plan_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(plan) = cache.slots.get(&key) {
            return plan.clone();
        }
    }
    let plan = compute_plan(route, level);
    let mut cache = plan_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.slots.get(&key) {
        return existing.clone();
    }
    while cache.slots.len() >= PLAN_CACHE_CAP {
        if let Some(old) = cache.order.pop_front() {
            cache.slots.remove(&old);
        } else {
            break;
        }
    }
    cache.order.push_back(key.clone());
    cache.slots.insert(key, plan.clone());
    plan
}

fn wrap_index(n: usize, delta: isize, len: usize) -> usize {
    (n as isize + delta).rem_euclid(len as isize) as usize
}

// Three-point curvature over roughly 20 metres, then brake backwards
// from each apex. Two passes carry the limit across the finish line.
fn compute_plan(route: &[[f64; 2]], level: usize) -> Plan {
    let skill = &SKILLS[level];
    let (speed, curvature) = predict_speed(route, skill.line_skill(skill.max));
    let bend: Vec<f64> = curvature
        .iter()
        .map(|&k| f32_store(clamp(k * 30.0, -1.0, 1.0)))
        .collect();
    let (fast, _) = predict_speed(route, skill.line_skill(42.0));
    let path = if level >= 2 {
        Some(
            racing_line(route, skill.line_skill(skill.max))
                .into_iter()
                .map(f32_store)
                .collect(),
        )
    } else {
        None
    };
    Plan {
        speed: speed.into_iter().map(f32_store).collect(),
        fast: fast.into_iter().map(f32_store).collect(),
        bend,
        path,
    }
}

fn plan_difficulty(route: &[[f64; 2]], level: usize) -> Plan {
    cached_plan(route, level)
}

pub(super) fn pt(route: &[[f64; 2]], j: usize) -> [f64; 2] {
    route[j % route.len()]
}

pub(super) fn nearest(
    route: &[[f64; 2]],
    x: f64,
    z: f64,
    hint: usize,
    span: usize,
) -> (usize, f64) {
    let len = route.len();
    if len == 0 {
        return (hint, 1e9);
    }
    // The hint is inside either search window. Use its distance only as
    // an upper bound, preserving the first hit in traversal order on ties.
    let hint = hint % len;
    let bound = (route[hint][0] - x).hypot(route[hint][1] - z);
    let mut best = 1e9;
    let mut idx = hint;
    let mut scan = |start: usize, count: usize| {
        for (offset, &[px, pz]) in route[start..start + count].iter().enumerate() {
            let dx = px - x;
            let dz = pz - z;
            if dx.abs() > bound || dz.abs() > bound || dx.abs() >= best || dz.abs() >= best {
                continue;
            }
            let r = dx.hypot(dz);
            if r < best {
                best = r;
                idx = start + offset;
            }
        }
    };
    if span >= len {
        scan(0, len);
    } else {
        // A wrapped window can visit a point twice on a short circuit.
        let count = (span * 2 + 1).min(len);
        let start = (hint + len - span) % len;
        let first = count.min(len - start);
        scan(start, first);
        scan(0, count - first);
    }
    (idx, best)
}

pub(super) fn tangent(route: &[[f64; 2]], j: usize) -> (f64, f64) {
    let a = pt(route, j);
    let b = pt(route, j + 1);
    let tx = b[0] - a[0];
    let tz = b[1] - a[1];
    let len = tx.hypot(tz);
    let len = if len == 0.0 { 1.0 } else { len };
    (tx / len, tz / len)
}

pub(super) fn lateral(route: &[[f64; 2]], j: usize, x: f64, z: f64) -> f64 {
    let p = pt(route, j);
    let (tx, tz) = tangent(route, j);
    let rx = -tz;
    let rz = tx;
    (x - p[0]) * rx + (z - p[1]) * rz
}

pub(super) fn gap(len: usize, from: usize, to: usize) -> isize {
    let len_i = len as isize;
    let mut d = to as isize - from as isize;
    if 2 * d > len_i {
        d -= len_i;
    }
    if 2 * d < -len_i {
        d += len_i;
    }
    d
}

fn forward(frame: &[f32; 36]) -> (f64, f64) {
    let qx = frame[3] as f64;
    let qy = frame[4] as f64;
    let qz = frame[5] as f64;
    let qw = frame[6] as f64;
    let fx = -2.0 * (qx * qz + qw * qy);
    let fz = 2.0 * (qx * qx + qy * qy) - 1.0;
    let m = fx.hypot(fz);
    let m = if m == 0.0 { 1.0 } else { m };
    (fx / m, fz / m)
}

#[derive(Clone)]
pub struct Pilot {
    route: Vec<[f64; 2]>,
    index: usize,
    level: usize,
    n: usize,
    seeded: bool,
    stuck: u32,
    reverse_left: u32,
    plan: Plan,
    line: Option<f64>,
    skill: PilotSkill,
    style: Option<Style>,
    offsets: Option<Vec<f64>>,
    pressure: Pressure,
    nearby: Vec<Nearby>,
    pub lane: f64,
    pace: f64,
}

impl Pilot {
    pub fn new(route: &[[f64; 2]], index: usize, level: usize, style: Option<Style>) -> Self {
        let level = level.min(3);
        let plan = plan_difficulty(route, level);
        let skill = SKILLS[level];
        let offsets = style.as_ref().map(|s| s.line_offsets(&plan.bend));
        let pace_index = style.as_ref().map_or(index, |s| s.pace_index);
        let pressure = Pressure::new(pace_index, level);
        let lane = style.as_ref().map_or_else(
            || DEFAULT_LANES.get(index).copied().unwrap_or(0.0),
            |s| s.lane,
        );
        let pace = skill.paces.get(pace_index).copied().unwrap_or(1.0);
        Self {
            route: route.to_vec(),
            index,
            level,
            n: 0,
            seeded: false,
            stuck: 0,
            reverse_left: 0,
            plan,
            line: None,
            skill,
            style,
            offsets,
            pressure,
            nearby: Vec::new(),
            lane,
            pace,
        }
    }

    pub fn seed(&mut self, frame: &[f32; 36]) {
        let (n, _) = nearest(
            &self.route,
            frame[0] as f64,
            frame[2] as f64,
            0,
            self.route.len(),
        );
        self.n = n;
        self.seeded = true;
    }

    // Choose a reachable line before turning in. Cars on nearby sections of
    // the hairpin are ignored unless they are actually in this corridor.
    fn traffic<'a>(
        &mut self,
        frame: &[f32; 36],
        others: impl IntoIterator<Item = &'a (usize, [f32; 36])>,
        n: usize,
        lat: f64,
        ideal: f64,
        mut goal: f64,
    ) -> (f64, f64) {
        let len = self.route.len();
        let fx = frame[0] as f64;
        let fz = frame[2] as f64;
        let nearby = &mut self.nearby;
        nearby.clear();
        for &(_, ref o) in others {
            let ox = o[0] as f64;
            let oz = o[2] as f64;
            if (ox - fx).hypot(oz - fz) > 35.0 {
                continue;
            }
            let (j, d) = nearest(&self.route, ox, oz, n, 38);
            let gap = gap(len, n, j);
            if d > 8.8 || !(-4..=34).contains(&gap) {
                continue;
            }
            let (tx, tz) = tangent(&self.route, j);
            let vx = o[7] as f64;
            let vz = o[9] as f64;
            let speed = vx * tx + vz * tz;
            let drift = clamp((-vx * tz + vz * tx) * 0.24, -1.0, 1.0);
            let offset = lateral(&self.route, j, ox, oz) + drift;
            nearby.push(Nearby { gap, offset, speed });
        }
        let v = frame[10] as f64;
        let mut best = f64::INFINITY;
        let mut chosen = ideal;
        let previous = self.line.unwrap_or(lat);
        // Leave space for the exit on an S-bend. Avoid crossing a rival's path
        // to launch a new pass while already braking for a tight turn.
        let corner = self.plan.bend[n]
            .abs()
            .max(self.plan.bend[(n + 14) % len].abs());
        let width = self.skill.width - 2.0 * corner;
        let candidates = [
            ideal,
            clamp(previous, -width, width),
            -width,
            -width * 0.65,
            -1.6,
            0.0,
            1.6,
            width * 0.65,
            width,
        ];
        for lane in candidates {
            let mut cost = 0.66 * (lane - ideal).abs()
                + 0.16 * (lane - lat).abs()
                + 0.28 * (lane - previous).abs();
            if let Some(style) = &self.style {
                if !nearby.is_empty() && (lane - lat) * style.pass_side < 0.0 {
                    cost += 0.55;
                }
            }
            for car in nearby.iter() {
                let target = lane - car.offset;
                let side = lat - car.offset;
                let clearance = target.abs();
                let horizon = clamp(10.0 - 3.0 * corner + (v - car.speed) * 1.35, 7.0, 34.0);
                let overlap = car.gap <= 6;
                if car.gap as f64 > horizon {
                    continue;
                }
                if overlap && side * target < 0.0 {
                    cost += 40.0;
                }
                let weight = if overlap { 8.0 } else { 4.0 };
                cost += (3.25 - clearance).max(0.0)
                    * weight
                    * (1.0 - (car.gap.max(0) as f64) / (horizon + 5.0));
            }
            if cost < best {
                best = cost;
                chosen = lane;
            }
        }
        for car in nearby.iter() {
            if car.gap <= 0 {
                continue;
            }
            let side = (car.offset - lat).abs();
            let blocked = (chosen - car.offset).abs() < 2.45;
            let closing = (v - car.speed).max(0.0);
            if side < 2.24 && (blocked || (car.gap as f64) < 5.0 + closing * 0.39) {
                goal = goal.min((car.speed + (car.gap as f64 - 6.0) * 0.9).max(3.0));
            }
        }
        self.line = Some(chosen);
        (chosen, goal)
    }

    // On a straight a driver can lift before contact. A late drop, an active
    // boost or a sharp bend can still catch them under power or turning.
    pub fn coast_on_oil(&self, frame: &[f32; 36], slicks: &[[f32; 3]]) -> bool {
        if frame[10] < 10.0 || self.reverse_left > 0 || self.plan.bend[self.n].abs() > 0.4 {
            return false;
        }
        if [17, 23, 29, 35].iter().any(|&i| frame[i] == 4.0) {
            return true;
        }
        let reach = 3.0 + frame[10] as f64 * (0.1 + self.level as f64 * 0.07);
        let vx = frame[7] as f64;
        let vz = frame[9] as f64;
        let speed = vx.hypot(vz);
        if speed == 0.0 {
            return false;
        }
        for slick in slicks {
            let radius = slick[2] as f64;
            if radius == 0.0 || radius.is_nan() {
                continue;
            }
            let dx = slick[0] as f64 - frame[0] as f64;
            let dz = slick[1] as f64 - frame[2] as f64;
            let ahead = (dx * vx + dz * vz) / speed;
            if ahead < 0.0 || ahead > reach {
                continue;
            }
            if (dx * vz - dz * vx).abs() < (radius + 0.8) * speed {
                return true;
            }
        }
        false
    }

    // Only spend a charge if the planned line has room to accelerate and
    // still brake before the next bend. Throw oil into a pursuer's path.
    // Returns [oil, nitro] requests without calling into the simulation.
    pub fn use_powers<'a>(
        &self,
        frame: &[f32; 36],
        traffic: impl IntoIterator<Item = &'a (usize, [f32; 36])>,
        tick: u32,
        delay: u32,
    ) -> [bool; 2] {
        if self.route.is_empty()
            || tick < delay
            || frame[10] < 13.0
            || self.reverse_left > 0
            || self.pressure.hold != 0
            || self.pressure.cool != 0
        {
            return [false, false];
        }
        if [17, 23, 29, 35].iter().any(|&i| frame[i] >= 3.0) {
            return [false, false];
        }
        let (fx, fz) = forward(frame);
        let mut clear = true;
        let mut chased = false;
        for &(_, ref other) in traffic {
            let dx = other[0] as f64 - frame[0] as f64;
            let dz = other[2] as f64 - frame[2] as f64;
            let gap = dx * fx + dz * fz;
            let side = (dx * fz - dz * fx).abs();
            if gap > -4.0 && gap < 25.0 && side < 3.5 {
                clear = false;
            }
            if gap < -5.0
                && gap > -(11.0 + 3.0 * self.level as f64)
                && side < 2.35
                && other[7] as f64 * fx + other[9] as f64 * fz > 10.0
            {
                chased = true;
            }
        }
        let bend = &self.plan.bend;
        let fast = &self.plan.fast;
        let n = self.n;
        let back = wrap_index(n, -10, bend.len());
        // Commit to the line through a tight turn. Spend oil on the approach
        // or exit, when the projected path of the following car is reliable.
        let want_oil = chased
            && bend[n].abs() < 0.4
            && bend[back].abs() < 0.45
            && bend[wrap_index(n, 10, bend.len())].abs() < 0.45;
        let want_nitro = clear
            && bend[n].abs() < 0.24
            && fast[n] >= 39.0
            && fast[wrap_index(n, 27, fast.len())] >= 35.0
            && lateral(&self.route, n, frame[0] as f64, frame[2] as f64).abs() < 5.6;
        [want_oil, want_nitro]
    }

    /// A borrowed grid or a filtered iterator over one shared snapshot.
    /// Exclude this pilot's own slot. Both decisions read the same order.
    pub fn controls<'a>(
        &mut self,
        frame: &[f32; 36],
        traffic: impl IntoIterator<Item = &'a (usize, [f32; 36])> + Clone,
        boosting: bool,
    ) -> [f32; 4] {
        let x = frame[0] as f64;
        let z = frame[2] as f64;
        let v = frame[10] as f64;
        let len = self.route.len();

        let span = if self.seeded { 12 } else { len };
        let (n, dist) = nearest(&self.route, x, z, self.n, span);

        self.n = n;
        self.seeded = true;

        let my_lat = lateral(&self.route, n, x, z);
        let (fx, fz) = forward(frame);

        if self.reverse_left > 0 {
            self.reverse_left -= 1;
            let back_err = if my_lat > 0.4 {
                1.0
            } else if my_lat < -0.4 {
                -1.0
            } else if self.index == 2 {
                -1.0
            } else {
                1.0
            };
            if self.reverse_left == 0 {
                self.stuck = 0;
            }
            return [back_err, -0.55, 0.0, 0.0];
        }

        if v.abs() < 0.7 {
            self.stuck += 1;
        } else {
            self.stuck = 0;
        }
        if self.stuck > 84 {
            self.reverse_left = 48;
            self.stuck = 0;
            self.line = None;
            return [if my_lat >= 0.0 { 1.0 } else { -1.0 }, -0.55, 0.0, 0.0];
        }

        let skill = self.skill;
        let aim = (n + (skill.ahead + v.max(0.0) * skill.preview).round() as usize) % len;
        let bend = &self.plan.bend;
        let curve = bend[aim];
        // At expert pace begin unwinding the steering before the transition
        // between successive bends, keeping the apex close to the inside.
        let expert = self.level == 3;
        let direction = if expert {
            0.4 * curve + 0.6 * bend[(aim + 8) % len]
        } else {
            curve
        };
        let st = self.style.as_ref();
        let style_offset = self
            .offsets
            .as_ref()
            .and_then(|o| o.get(aim).copied())
            .unwrap_or(0.0);
        let bias = (self.lane + style_offset)
            * (1.0 - 0.76 * curve.abs())
            * if expert { 0.5 } else { 1.0 };
        let apex_scale = st.map_or(1.0, |s| s.apex_scale);
        let entry_scale = st.map_or(1.0, |s| s.entry_scale);
        let look_offset = st.map_or(0isize, |s| s.look_offset.round() as isize);
        let attack_wait = st.map_or(0, |s| s.attack_wait);
        let apex_lane = clamp(
            bias + skill.apex * apex_scale * direction
                - skill.entry * entry_scale * bend[(aim + if expert { 21 } else { 17 }) % len],
            -4.4,
            4.4,
        );
        let ideal = match &self.plan.path {
            Some(path) => {
                let weight = st.map_or(0.42, |s| s.path_weight);
                apex_lane * (1.0 - weight) + path[aim] * weight
            }
            None => apex_lane,
        };
        let sample = wrap_index(n, skill.look as isize + look_offset, len);
        let normal = self.plan.speed[sample] * self.pace;
        // Keep the braking envelope and traffic checks even under boost.
        let target = if boosting {
            normal.max(self.plan.fast[sample])
        } else {
            normal
        };
        let (mut offset, mut goal) = self.traffic(frame, traffic.clone(), n, my_lat, ideal, target);
        if let Some(attack) = self.pressure.choose(
            &self.route,
            skill.width,
            attack_wait,
            frame,
            traffic,
            n,
            my_lat,
            v,
            curve,
        ) {
            self.line = Some(attack.lane);
            offset = attack.lane;
            goal = (target + 0.7).min(attack.goal);
        }
        if dist > 6.8 {
            offset = 0.0;
            goal = goal.min(if dist > 9.0 { 11.0 } else { 19.0 });
        }
        let aim_n = if dist > 8.5 { (n + 7) % len } else { aim };
        let p = pt(&self.route, aim_n);
        let (tx, tz) = tangent(&self.route, aim_n);
        let dx = p[0] - tz * offset - x;
        let dz = p[1] + tx * offset - z;
        let err = (fx * dz - fz * dx).atan2(fx * dx + fz * dz);
        if err.abs() > 1.1 {
            goal = goal.min(8.0);
        }
        // Pure pursuit, limited by the same steering radius as the player's light car.
        let steer = clamp(
            clamp(err, -1.57, 1.57).sin()
                * (2.8_f64).max((1.38 * v + 5.0) / (3.0_f64).max(dx.hypot(dz))),
            -1.0,
            1.0,
        );
        [
            steer as f32,
            clamp((goal - v) * 1.7 + 0.08, 0.0, 1.0) as f32,
            clamp((v - goal - 0.22) * 0.84, 0.0, 1.0) as f32,
            0.0,
        ]
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{FRAC_1_SQRT_2, PI};

    use super::*;
    use crate::drivers::{Policy, Style};

    fn make_route() -> Vec<[f64; 2]> {
        let mut pts = Vec::new();
        for x in -24..=220 {
            pts.push([x as f64, 0.0]);
        }
        for i in 1..=40 {
            let a = -PI / 2.0 + (i as f64 / 40.0) * PI;
            pts.push([220.0 + a.cos() * 28.0, -28.0 + a.sin() * 28.0]);
        }
        for x in (-20..=219).rev() {
            pts.push([x as f64, -56.0]);
        }
        for i in 1..=36 {
            let a = PI / 2.0 + (i as f64 / 36.0) * PI;
            pts.push([-20.0 + a.cos() * 28.0, -28.0 + a.sin() * 28.0]);
        }
        pts
    }

    fn heading_plus_x_frame(x: f32, z: f32, v: f32) -> [f32; 36] {
        let mut f = [0.0; 36];
        f[0] = x;
        f[2] = z;
        f[3] = 0.0;
        f[4] = -FRAC_1_SQRT_2 as f32;
        f[5] = 0.0;
        f[6] = FRAC_1_SQRT_2 as f32;
        f[7] = v;
        f[10] = v;
        f
    }

    #[test]
    fn nearest_preserves_wrapped_order_and_exact_distance() {
        let route = [[0., 0.], [1., 1.], [2., 0.], [1., -1.], [0., 0.]];
        let len = route.len();
        for hint in 0..len {
            for span in 0..=len {
                for (x, z) in [
                    (1., 0.),
                    (0., 0.),
                    (1.0000000000000002, 0.),
                    (1e10, 1e10),
                    (-4., 8.),
                ] {
                    let mut expected = (hint, 1e9);
                    let (start, count) = if span >= len {
                        (0, len)
                    } else {
                        (hint + len - span, span * 2 + 1)
                    };
                    for i in start..start + count {
                        let [px, pz]: [f64; 2] = route[i % len];
                        let d = (px - x).hypot(pz - z);
                        if d < expected.1 {
                            expected = (i % len, d);
                        }
                    }
                    assert_eq!(nearest(&route, x, z, hint, span), expected);
                }
            }
        }
    }

    #[test]
    fn shared_traffic_matches_per_driver_list() {
        let route = make_route();
        let mut pilot = Pilot::new(&route, 2, 3, None);
        let mut reference = pilot.clone();
        let pack = [
            (0, heading_plus_x_frame(45., 1., 13.)),
            (1, heading_plus_x_frame(40., 0., 16.)),
            (2, heading_plus_x_frame(33., 0., 18.)),
        ];
        let others = [pack[0], pack[2]];
        let frame = &pack[1].1;
        for tick in 0..120 {
            let shared = pack.iter().filter(|(id, _)| *id != 1);
            assert_eq!(
                pilot.use_powers(frame, shared.clone(), tick, 6),
                reference.use_powers(frame, &others, tick, 6)
            );
            assert_eq!(
                pilot.controls(frame, shared, tick < 10),
                reference.controls(frame, &others, tick < 10)
            );
        }
    }

    fn setup(level: usize, z: f32, v: f32) -> (Pilot, [f32; 36], usize, f64, f64, f64) {
        let route = make_route();
        let pilot = Pilot::new(&route, 2, level, None);
        let frame = heading_plus_x_frame(40.0, z, v);
        let (n, _) = nearest(
            &pilot.route,
            frame[0] as f64,
            frame[2] as f64,
            0,
            route.len(),
        );
        let my_lat = lateral(&pilot.route, n, frame[0] as f64, frame[2] as f64);
        let curve = pilot.plan.bend[n];
        (pilot, frame, n, my_lat, v as f64, curve)
    }

    fn sample_style(attack_wait: i32, pass_side: f64) -> Style {
        Style {
            policy: Policy::Balanced,
            secondary: Policy::Defend,
            pace_index: 2,
            lane: 0.4,
            path_weight: 0.35,
            apex_scale: 1.0,
            entry_scale: 1.0,
            look_offset: 0.0,
            pass_side,
            attack_wait,
            blend: 0.2,
        }
    }

    #[test]
    fn controls_shape_ranges_handbrake_locked_deterministic() {
        let route = make_route();
        let mut a = Pilot::new(&route, 1, 1, None);
        let mut b = Pilot::new(&route, 1, 1, None);
        let frame = heading_plus_x_frame(-12.0, 0.0, 16.0);
        let c1 = a.controls(&frame, &[], false);
        let c2 = b.controls(&frame, &[], false);
        assert_eq!(c1, c2);
        assert!(c1[0] >= -1.0 && c1[0] <= 1.0);
        assert!(c1[1] == -0.55 || (c1[1] >= 0.0 && c1[1] <= 1.0));
        assert!(c1[2] >= 0.0 && c1[2] <= 1.0);
        assert_eq!(c1[3], 0.0);
    }

    #[test]
    fn three_pilots_vary_lane_aim_on_same_center_pose() {
        let route = make_route();
        let frame = heading_plus_x_frame(10.0, 0.0, 12.0);
        let steers: Vec<f32> = (0..3)
            .map(|i| Pilot::new(&route, i, 1, None).controls(&frame, &[], false)[0])
            .collect();
        assert!(steers[0] < -0.5);
        assert!(steers[1] > 0.5);
        assert!(steers[2].abs() < 1e-6);
    }

    #[test]
    fn stuck_recovery_reverses_without_leaving_control_contract() {
        let route = make_route();
        let mut pilot = Pilot::new(&route, 0, 1, None);
        let frame = heading_plus_x_frame(-12.0, -3.55, 0.0);
        let mut last = [0.0; 4];
        for _ in 0..90 {
            last = pilot.controls(&frame, &[], false);
        }
        assert_eq!(last[1], -0.55);
        assert_eq!(last[2], 0.0);
        assert_eq!(last[3], 0.0);
        assert_eq!(last[0].abs(), 1.0);
    }

    #[test]
    fn car_ahead_on_same_line_slows_or_changes_line() {
        let route = make_route();
        let mut pilot = Pilot::new(&route, 2, 1, None);
        let self_frame = heading_plus_x_frame(20.0, 0.0, 20.0);
        let other = heading_plus_x_frame(32.0, 0.0, 12.0);
        let open = Pilot::new(&route, 2, 1, None).controls(&self_frame, &[], false);
        let blocked = pilot.controls(&self_frame, &[(1, other)], false);
        let changed = blocked[0] != open[0] || blocked[1] < open[1] || blocked[2] > open[2];
        assert!(changed);
        assert_eq!(blocked[3], 0.0);
    }

    #[test]
    fn stays_on_gas_with_room_to_pass_but_brakes_for_sudden_obstacle() {
        let route = make_route();
        let self_frame = heading_plus_x_frame(25.0, 0.0, 28.0);
        let drive = |others: &[(usize, [f32; 36])]| {
            Pilot::new(&route, 2, 1, None).controls(&self_frame, others, false)
        };
        let [straight, gas, _, _] = drive(&[]);
        assert_eq!(gas, 1.0);
        let [steer, passing, brake, _] = drive(&[(1, heading_plus_x_frame(45.0, 0.0, 14.0))]);
        assert!(steer.abs() > straight.abs() + 0.15);
        assert_eq!(passing, 1.0);
        assert_eq!(brake, 0.0);
        let [_, lift, stop, _] = drive(&[(1, heading_plus_x_frame(31.0, 0.0, 8.0))]);
        assert_eq!(lift, 0.0);
        assert!(stop > 0.8);
    }

    #[test]
    fn blocked_left_lane_sends_overtake_to_the_right() {
        let route = make_route();
        let [steer, _, _, _] = Pilot::new(&route, 2, 1, None).controls(
            &heading_plus_x_frame(50.0, 0.0, 24.0),
            &[
                (1, heading_plus_x_frame(66.0, 0.0, 12.0)),
                (2, heading_plus_x_frame(51.0, -3.2, 24.0)),
            ],
            false,
        );
        assert!(steer > 0.15);
    }

    #[test]
    fn tight_12m_radius_demands_braking_at_straight_line_speed() {
        let route: Vec<[f64; 2]> = (0..76)
            .map(|i| {
                let a = (i as f64 * PI * 2.0) / 76.0;
                [12.0 * a.sin(), -12.0 * a.cos()]
            })
            .collect();
        let [_, gas, brake, _] = Pilot::new(&route, 2, 1, None).controls(
            &heading_plus_x_frame(0.0, -12.0, 28.0),
            &[],
            false,
        );
        assert_eq!(gas, 0.0);
        assert!(brake > 0.8);
    }

    #[test]
    fn difficulty_changes_apex_speed_and_braking_on_same_road() {
        let route: Vec<[f64; 2]> = (0..125)
            .map(|i| {
                let a = (i as f64 * PI * 2.0) / 125.0;
                [20.0 * a.sin(), -20.0 * a.cos()]
            })
            .collect();
        let plans: Vec<Plan> = (0..4)
            .map(|level| Pilot::new(&route, 0, level, None).plan)
            .collect();
        for i in 1..4 {
            assert!(plans[i].speed[0] > plans[i - 1].speed[0]);
        }
        assert_eq!(Pilot::new(&route, 1, 3, None).plan.speed, plans[3].speed);
    }

    #[test]
    fn identical_route_content_shares_cached_plan_across_racers() {
        let route_a = make_route();
        let route_b = make_route();
        assert_ne!(route_a.as_ptr(), route_b.as_ptr());
        let first = Pilot::new(&route_a, 0, 2, None);
        let second = Pilot::new(&route_b, 4, 2, None);
        assert_eq!(first.plan, second.plan);
        assert!(first.plan.path.is_some());
        assert!(first.plan.speed.iter().all(|v| *v == f32_store(*v)));
        assert!(first.plan.bend.iter().all(|v| *v == f32_store(*v)));
        let other_level = Pilot::new(&route_a, 1, 1, None);
        assert_ne!(first.plan.speed, other_level.plan.speed);
        assert!(other_level.plan.path.is_none());
        let mut shifted = route_a.clone();
        shifted[0][0] += 0.25;
        let different = Pilot::new(&shifted, 0, 2, None);
        assert_ne!(first.plan.speed, different.plan.speed);
    }

    #[test]
    fn plan_cache_stays_bounded_and_recomputes_identical_plans() {
        let base = make_route();
        let original = Pilot::new(&base, 0, 3, None).plan;
        for i in 0..(PLAN_CACHE_CAP + 6) {
            let mut route = base.clone();
            route[3][1] = i as f64 * 0.01;
            let _ = Pilot::new(&route, 0, 0, None);
        }
        let again = Pilot::new(&base, 2, 3, None).plan;
        assert_eq!(again, original);
        let cache = plan_cache().lock().unwrap_or_else(|e| e.into_inner());
        assert!(cache.slots.len() <= PLAN_CACHE_CAP);
        assert_eq!(cache.slots.len(), cache.order.len());
    }

    #[test]
    fn skill_yaw_and_style_lane_affect_plan_and_controls() {
        assert_eq!(SKILLS[0].yaw, 1.1);
        assert_eq!(SKILLS[3].yaw, 1.51);
        let route = make_route();
        let frame = heading_plus_x_frame(10.0, 0.0, 12.0);
        let plain = Pilot::new(&route, 2, 2, None).controls(&frame, &[], false);
        let styled =
            Pilot::new(&route, 2, 2, Some(sample_style(-12, 1.0))).controls(&frame, &[], false);
        assert_ne!(plain[0], styled[0]);
        let circle: Vec<[f64; 2]> = (0..125)
            .map(|i| {
                let a = (i as f64 * PI * 2.0) / 125.0;
                [20.0 * a.sin(), -20.0 * a.cos()]
            })
            .collect();
        let novice = Pilot::new(&circle, 0, 0, None);
        let expert = Pilot::new(&circle, 0, 3, None);
        assert!(expert.plan.speed[0] > novice.plan.speed[0]);
        assert!(novice.plan.speed[0] < SKILLS[0].max);
    }

    #[test]
    fn coast_on_oil_lifts_on_straight_and_skips_slow_or_reverse() {
        let route = make_route();
        let mut pilot = Pilot::new(&route, 2, 2, None);
        let frame = heading_plus_x_frame(40.0, 0.0, 20.0);
        pilot.controls(&frame, &[], false);
        let slick = [[46.0, 0.0, 2.15]];
        assert!(pilot.coast_on_oil(&frame, &slick));
        let mut slow = frame;
        slow[10] = 8.0;
        assert!(!pilot.coast_on_oil(&slow, &slick));
        let mut wet = frame;
        wet[17] = 4.0;
        assert!(pilot.coast_on_oil(&wet, &[]));
        let mut reverse = Pilot::new(&route, 2, 2, None);
        reverse.reverse_left = 4;
        reverse.n = pilot.n;
        assert!(!reverse.coast_on_oil(&frame, &slick));
    }

    #[test]
    fn use_powers_waits_for_delay_and_samples_wrapped_bends() {
        let route = make_route();
        let mut pilot = Pilot::new(&route, 2, 3, None);
        let frame = heading_plus_x_frame(40.0, 0.0, 22.0);
        pilot.controls(&frame, &[], false);
        assert_eq!(pilot.use_powers(&frame, &[], 10, 40), [false, false]);
        let chased = heading_plus_x_frame(30.0, 0.0, 18.0);
        let [oil, nitro] = pilot.use_powers(&frame, &[(1, chased)], 80, 40);
        let n = pilot.n;
        let back = wrap_index(n, -10, pilot.plan.bend.len());
        let ahead = wrap_index(n, 10, pilot.plan.bend.len());
        let expect_oil = pilot.plan.bend[n].abs() < 0.4
            && pilot.plan.bend[back].abs() < 0.45
            && pilot.plan.bend[ahead].abs() < 0.45;
        assert_eq!(oil, expect_oil);
        let clear_ahead = pilot.plan.bend[n].abs() < 0.24
            && pilot.plan.fast[n] >= 39.0
            && pilot.plan.fast[wrap_index(n, 27, pilot.plan.fast.len())] >= 35.0
            && lateral(&pilot.route, n, frame[0] as f64, frame[2] as f64).abs() < 5.6;
        assert_eq!(nitro, clear_ahead);
        let blocked = heading_plus_x_frame(52.0, 0.0, 18.0);
        let [_, nitro_blocked] = pilot.use_powers(&frame, &[(1, blocked)], 80, 40);
        assert!(!nitro_blocked);
        pilot.pressure.cool = -3;
        assert_eq!(
            pilot.use_powers(&frame, &[(1, chased)], 80, 40),
            [false, false]
        );
    }

    #[test]
    fn novice_and_club_never_override_traffic() {
        let rival = (1, heading_plus_x_frame(44.0, 1.8, 14.0));
        for level in [0, 1] {
            let (pilot, frame, n, my_lat, v, curve) = setup(level, 0.0, 24.0);
            let mut pressure = Pressure::new(2, level);
            assert!(pressure
                .choose(
                    &pilot.route,
                    pilot.skill.width,
                    0,
                    &frame,
                    &[rival],
                    n,
                    my_lat,
                    v,
                    curve,
                )
                .is_none());
        }
    }

    #[test]
    fn pro_and_expert_nudge_slower_rear_quarter_rival_on_straight() {
        let rival = (1, heading_plus_x_frame(44.0, 1.8, 14.0));
        for level in [2, 3] {
            let (pilot, frame, n, my_lat, v, curve) = setup(level, 0.0, 24.0);
            let mut pressure = Pressure::new(2, level);
            let hit = pressure
                .choose(
                    &pilot.route,
                    pilot.skill.width,
                    0,
                    &frame,
                    &[rival],
                    n,
                    my_lat,
                    v,
                    curve,
                )
                .expect("expected attack");
            assert!(hit.lane > 0.4);
            assert!(hit.lane.abs() < pilot.skill.width);
            assert!(hit.goal > 14.0);
        }
    }

    #[test]
    fn expert_is_more_aggressive_than_pro_on_same_pose() {
        let rival = (1, heading_plus_x_frame(44.0, 1.8, 14.0));
        let (pro, pro_frame, pro_n, pro_lat, pro_v, pro_curve) = setup(2, 0.0, 24.0);
        let (exp, exp_frame, exp_n, exp_lat, exp_v, exp_curve) = setup(3, 0.0, 24.0);
        let a = Pressure::new(2, 2)
            .choose(
                &pro.route,
                pro.skill.width,
                0,
                &pro_frame,
                &[rival],
                pro_n,
                pro_lat,
                pro_v,
                pro_curve,
            )
            .expect("pro attack");
        let b = Pressure::new(2, 3)
            .choose(
                &exp.route,
                exp.skill.width,
                0,
                &exp_frame,
                &[rival],
                exp_n,
                exp_lat,
                exp_v,
                exp_curve,
            )
            .expect("expert attack");
        assert!(b.goal > a.goal);
        assert!((b.lane - 1.8).abs() < (a.lane - 1.8).abs() + 1e-6);
    }

    #[test]
    fn backs_out_on_tight_bends_and_near_walls() {
        let rival = (1, heading_plus_x_frame(44.0, 1.8, 14.0));
        let (pilot, frame, n, my_lat, v, _) = setup(3, 0.0, 24.0);
        assert!(Pressure::new(2, 3)
            .choose(
                &pilot.route,
                pilot.skill.width,
                0,
                &frame,
                &[rival],
                n,
                my_lat,
                v,
                0.7,
            )
            .is_none());
        let (wall, wall_frame, wall_n, wall_lat, wall_v, _) = setup(3, 4.7, 24.0);
        assert!(Pressure::new(2, 3)
            .choose(
                &wall.route,
                wall.skill.width,
                0,
                &wall_frame,
                &[rival],
                wall_n,
                wall_lat,
                wall_v,
                0.0,
            )
            .is_none());
    }

    #[test]
    fn ignores_oncoming_traffic_and_keeps_lane_on_road() {
        let (pilot, frame, n, my_lat, v, _) = setup(3, 0.0, 24.0);
        let mut oncoming = heading_plus_x_frame(44.0, 1.6, 14.0);
        oncoming[7] = -14.0;
        assert!(Pressure::new(1, 3)
            .choose(
                &pilot.route,
                pilot.skill.width,
                0,
                &frame,
                &[(1, oncoming)],
                n,
                my_lat,
                v,
                0.0,
            )
            .is_none());
        let far = heading_plus_x_frame(44.0, 4.9, 12.0);
        if let Some(hit) = Pressure::new(1, 3).choose(
            &pilot.route,
            pilot.skill.width,
            0,
            &frame,
            &[(2, far)],
            n,
            my_lat,
            v,
            0.0,
        ) {
            assert!(hit.lane.abs() <= pilot.skill.width - 0.4);
        }
    }

    #[test]
    fn limits_prolonged_contact_then_cools_down_at_60hz() {
        let rival = (1, heading_plus_x_frame(44.0, 1.8, 14.0));
        let (pilot, frame, n, my_lat, v, _) = setup(3, 0.0, 24.0);
        let mut p = Pressure::new(2, 3);
        let mut last = p.choose(
            &pilot.route,
            pilot.skill.width,
            0,
            &frame,
            &[rival],
            n,
            my_lat,
            v,
            0.0,
        );
        assert!(last.is_some());
        for _ in 0..40 {
            last = p.choose(
                &pilot.route,
                pilot.skill.width,
                0,
                &frame,
                &[rival],
                n,
                my_lat,
                v,
                0.0,
            );
        }
        assert!(last.is_none());
        assert!(p.cool > 0);
        assert!(p
            .choose(
                &pilot.route,
                pilot.skill.width,
                0,
                &frame,
                &[rival],
                n,
                my_lat,
                v,
                0.0,
            )
            .is_none());
    }

    #[test]
    fn signed_attack_wait_sets_cooldown_and_negative_cool_blocks_retry() {
        let rival = (1, heading_plus_x_frame(44.0, 1.8, 14.0));
        let (pilot, frame, n, my_lat, v, _) = setup(3, 0.0, 24.0);
        let mut shortened = Pressure::new(2, 3);
        assert!(shortened
            .choose(
                &pilot.route,
                pilot.skill.width,
                -12,
                &frame,
                &[rival],
                n,
                my_lat,
                v,
                0.0,
            )
            .is_some());
        assert!(shortened
            .choose(
                &pilot.route,
                pilot.skill.width,
                -12,
                &frame,
                &[rival],
                n,
                my_lat,
                v,
                0.7,
            )
            .is_none());
        assert_eq!(shortened.cool, 28);

        let mut negative = Pressure::new(2, 3);
        assert!(negative
            .choose(
                &pilot.route,
                pilot.skill.width,
                0,
                &frame,
                &[rival],
                n,
                my_lat,
                v,
                0.0,
            )
            .is_some());
        assert!(negative
            .choose(
                &pilot.route,
                pilot.skill.width,
                -50,
                &frame,
                &[rival],
                n,
                my_lat,
                v,
                0.7,
            )
            .is_none());
        assert_eq!(negative.cool, -10);
        assert!(negative
            .choose(
                &pilot.route,
                pilot.skill.width,
                -50,
                &frame,
                &[rival],
                n,
                my_lat,
                v,
                0.0,
            )
            .is_none());
        assert_eq!(negative.cool, -10);
    }

    #[test]
    fn cloned_pilot_continues_independently() {
        let route = make_route();
        let mut live = Pilot::new(&route, 2, 3, Some(sample_style(-12, 1.0)));
        let frame = heading_plus_x_frame(40.0, 0.4, 18.0);
        live.seed(&frame);
        let traffic = [(1, heading_plus_x_frame(48.0, 1.6, 14.0))];
        for _ in 0..8 {
            live.controls(&frame, &traffic, false);
        }
        assert!(live.seeded);
        assert!(live.line.is_some());

        let n = live.n;
        let line = live.line;
        let stuck = live.stuck;
        let hold = live.pressure.hold;
        let mut fork = live.clone();
        let mut twin = live.clone();
        assert_eq!(fork.n, n);
        assert_eq!(fork.line, line);
        assert_eq!(fork.pressure.hold, hold);
        assert_eq!(fork.route, live.route);

        let live_next = live.controls(&frame, &traffic, false);
        let twin_next = twin.controls(&frame, &traffic, false);
        assert_eq!(live_next, twin_next);
        assert_eq!(live.n, twin.n);
        assert_eq!(live.line, twin.line);
        assert_eq!(live.pressure.hold, twin.pressure.hold);
        assert_eq!(fork.n, n);
        assert_eq!(fork.line, line);
        assert_eq!(fork.stuck, stuck);

        let parked = heading_plus_x_frame(frame[0], frame[2], 0.0);
        let mut fork_last = [0.0; 4];
        for _ in 0..90 {
            fork_last = fork.controls(&parked, &[], false);
        }
        assert_eq!(fork_last[1], -0.55);
        assert!(fork.reverse_left > 0);
        assert_eq!(live.reverse_left, 0);
        assert_eq!(live.stuck, 0);
        assert_ne!(fork.reverse_left, live.reverse_left);
    }
}

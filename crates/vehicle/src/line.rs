//! Closed-lap speed plan and racing-line solver.
//!
//! Lateral offsets stay within 4.35 m of the
//! centreline. Local curvature uses three neighbouring samples, so each
//! linear solve is pentadiagonal with two extra rows for the start/finish
//! seam.

const LIMIT: f64 = 4.35;

/// Driver limits used by the speed planner and racing-line solver.
///
/// `yaw` is the yaw-rate scale from the JS skill table. The speed cap is
/// `min(sqrt(lateral * r), yaw * r + 4)` before clamping to `[min, max]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Skill {
    pub max: f64,
    pub lateral: f64,
    pub brake: f64,
    pub min: f64,
    pub yaw: f64,
}

/// Full racing-line solve: signed offsets plus the speed plan on that line.
#[derive(Clone, Debug, PartialEq)]
pub struct RacingLine {
    pub offsets: Vec<f64>,
    pub speed: Vec<f64>,
    pub curvature: Vec<f64>,
}

#[derive(Clone, Debug)]
struct Factor {
    inv_d: Vec<f64>,
    l1: Vec<f64>,
    l2: Vec<f64>,
    z0: Vec<f64>,
    z1: Vec<f64>,
    u00: f64,
    u0a: f64,
    u0b: f64,
    u10: f64,
    u11: f64,
    u1b: f64,
    inv00: f64,
    inv01: f64,
    inv11: f64,
}

impl Factor {
    fn new(m: usize) -> Self {
        Self {
            inv_d: vec![0.0; m],
            l1: vec![0.0; m],
            l2: vec![0.0; m],
            z0: vec![0.0; m],
            z1: vec![0.0; m],
            u00: 0.0,
            u0a: 0.0,
            u0b: 0.0,
            u10: 0.0,
            u11: 0.0,
            u1b: 0.0,
            inv00: 0.0,
            inv01: 0.0,
            inv11: 0.0,
        }
    }
}

fn clamp(x: f64, a: f64, b: f64) -> f64 {
    if x < a {
        a
    } else if x > b {
        b
    } else {
        x
    }
}

fn wrap(i: isize, n: usize) -> usize {
    let n = n as isize;
    (((i % n) + n) % n) as usize
}

fn solve_band(l1: &[f64], l2: &[f64], inv_d: &[f64], x: &mut [f64], m: usize) {
    for i in 0..m {
        let mut v = x[i];
        if i >= 1 {
            v -= l1[i - 1] * x[i - 1];
        }
        if i >= 2 {
            v -= l2[i - 2] * x[i - 2];
        }
        x[i] = v;
    }
    for i in 0..m {
        x[i] *= inv_d[i];
    }
    for i in (0..m).rev() {
        let mut v = x[i];
        if i + 1 < m {
            v -= l1[i] * x[i + 1];
        }
        if i + 2 < m {
            v -= l2[i] * x[i + 2];
        }
        x[i] = v;
    }
}

fn factor_cyclic(d0: &[f64], d1: &[f64], d2: &[f64], n: usize, f: &mut Factor) {
    let m = n - 2;
    for i in 0..m {
        let mut d = d0[i];
        if i >= 1 {
            let a = f.l1[i - 1];
            d -= (a * a) / f.inv_d[i - 1];
        }
        if i >= 2 {
            let b = f.l2[i - 2];
            d -= (b * b) / f.inv_d[i - 2];
        }
        if d < 1e-12 {
            d = 1e-12;
        }
        let id = 1.0 / d;
        f.inv_d[i] = id;
        if i + 1 < m {
            let mut v = d1[i];
            if i >= 1 {
                v -= (f.l2[i - 1] * f.l1[i - 1]) / f.inv_d[i - 1];
            }
            f.l1[i] = v * id;
        }
        if i + 2 < m {
            f.l2[i] = d2[i] * id;
        }
    }
    let u00 = d2[n - 2];
    let u0a = d2[n - 4];
    let u0b = d1[n - 3];
    let u10 = d1[n - 1];
    let u11 = d2[n - 1];
    let u1b = d2[n - 3];
    f.z0.fill(0.0);
    f.z1.fill(0.0);
    f.z0[0] = u00;
    f.z0[m - 2] = u0a;
    f.z0[m - 1] = u0b;
    f.z1[0] = u10;
    f.z1[1] = u11;
    f.z1[m - 1] = u1b;
    solve_band(&f.l1, &f.l2, &f.inv_d, &mut f.z0, m);
    solve_band(&f.l1, &f.l2, &f.inv_d, &mut f.z1, m);
    let s00 = d0[m] - (u00 * f.z0[0] + u0a * f.z0[m - 2] + u0b * f.z0[m - 1]);
    let s01 = d1[m] - (u00 * f.z1[0] + u0a * f.z1[m - 2] + u0b * f.z1[m - 1]);
    let s11 = d0[m + 1] - (u10 * f.z1[0] + u11 * f.z1[1] + u1b * f.z1[m - 1]);
    let det = (s00 * s11 - s01 * s01).max(1e-18);
    f.u00 = u00;
    f.u0a = u0a;
    f.u0b = u0b;
    f.u10 = u10;
    f.u11 = u11;
    f.u1b = u1b;
    f.inv00 = s11 / det;
    f.inv01 = -s01 / det;
    f.inv11 = s00 / det;
}

fn solve_cyclic(f: &Factor, b: &[f64], out: &mut [f64], n: usize) {
    let m = n - 2;
    for i in 0..m {
        out[i] = b[i];
    }
    solve_band(&f.l1, &f.l2, &f.inv_d, out, m);
    let r0 = b[m] - (f.u00 * out[0] + f.u0a * out[m - 2] + f.u0b * out[m - 1]);
    let r1 = b[m + 1] - (f.u10 * out[0] + f.u11 * out[1] + f.u1b * out[m - 1]);
    let xm = f.inv00 * r0 + f.inv01 * r1;
    let xm1 = f.inv01 * r0 + f.inv11 * r1;
    out[m] = xm;
    out[m + 1] = xm1;
    for i in 0..m {
        out[i] -= f.z0[i] * xm + f.z1[i] * xm1;
    }
}

fn predict_speed_arrays(
    px: &[f64],
    pz: &[f64],
    skill: Skill,
    v: &mut [f64],
    k_wide: &mut [f64],
    ds: &mut [f64],
) {
    let n = px.len();
    if n == 0 {
        return;
    }
    let sample = 10.min(1.max(n / 6));
    for i in 0..n {
        let im = wrap(i as isize - sample as isize, n);
        let ip = wrap(i as isize + sample as isize, n);
        let x = px[i];
        let z = pz[i];
        let a = x - px[im];
        let b = pz[i] - pz[im];
        let c = px[ip] - x;
        let d = pz[ip] - z;
        let k =
            (2.0 * (a * d - b * c)) / (a.hypot(b) * c.hypot(d) * (a + c).hypot(b + d)).max(0.01);
        let r = 1.0 / k.abs().max(0.001);
        k_wide[i] = k;
        v[i] = clamp(
            (skill.lateral * r).sqrt().min(skill.yaw * r + 4.0),
            skill.min,
            skill.max,
        );
        let nx = (i + 1) % n;
        ds[i] = (px[nx] - x).hypot(pz[nx] - z);
    }
    for j in (0..2 * n).rev() {
        let i = j % n;
        let nx = (i + 1) % n;
        let lim = (v[nx] * v[nx] + 2.0 * skill.brake * ds[i]).sqrt();
        if lim < v[i] {
            v[i] = lim;
        }
    }
}

fn evaluate_obj(
    cx: &[f64],
    cz: &[f64],
    nx: &[f64],
    nz: &[f64],
    h: &[f64],
    k0: &[f64],
    s: &[f64],
    w_k: &[f64],
    w_p: &[f64],
    w_t: f64,
    w_r: f64,
    px: &mut [f64],
    pz: &mut [f64],
) -> f64 {
    let n = cx.len();
    for i in 0..n {
        px[i] = cx[i] + s[i] * nx[i];
        pz[i] = cz[i] + s[i] * nz[i];
    }
    let mut cost = 0.0;
    for i in 0..n {
        let im = wrap(i as isize - 1, n);
        let ip = (i + 1) % n;
        let ax = px[i] - px[im];
        let az = pz[i] - pz[im];
        let bx = px[ip] - px[i];
        let bz = pz[ip] - pz[i];
        let cxv = ax + bx;
        let czv = az + bz;
        let la = ax.hypot(az).max(1e-3);
        let lb = bx.hypot(bz).max(1e-3);
        let lc = cxv.hypot(czv).max(1e-3);
        let k = (2.0 * (ax * bz - az * bx)) / (la * lb * lc);
        cost += 0.5 * w_k[i] * 0.5 * (la + lb) * k * k;
        let diff = s[ip] - s[i];
        cost += 0.5 * (w_t / h[i]) * diff * diff + 0.5 * w_r * s[i] * s[i]
            - w_p[i] * k0[i] * h[i] * s[i];
    }
    cost
}

fn split_route(route: &[[f64; 2]]) -> (Vec<f64>, Vec<f64>) {
    let mut px = Vec::with_capacity(route.len());
    let mut pz = Vec::with_capacity(route.len());
    for p in route {
        px.push(p[0]);
        pz.push(p[1]);
    }
    (px, pz)
}

/// Speed and signed curvature around a closed route.
pub fn predict_speed(route: &[[f64; 2]], skill: Skill) -> (Vec<f64>, Vec<f64>) {
    let n = route.len();
    let (px, pz) = split_route(route);
    let mut v = vec![0.0; n];
    let mut k_wide = vec![0.0; n];
    let mut ds = vec![0.0; n];
    predict_speed_arrays(&px, &pz, skill, &mut v, &mut k_wide, &mut ds);
    (v, k_wide)
}

fn centre_normals(cx: &[f64], cz: &[f64]) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let n = cx.len();
    let mut nx = vec![0.0; n];
    let mut nz = vec![0.0; n];
    let mut h = vec![0.0; n];
    for i in 0..n {
        let im = wrap(i as isize - 1, n);
        let ip = (i + 1) % n;
        h[i] = (cx[ip] - cx[i]).hypot(cz[ip] - cz[i]).max(1e-4);
        let tx = cx[ip] - cx[im];
        let tz = cz[ip] - cz[im];
        let mut len = tx.hypot(tz);
        if len == 0.0 {
            len = 1.0;
        }
        nx[i] = -tz / len;
        nz[i] = tx / len;
    }
    (nx, nz, h)
}

fn apply_offsets(route: &[[f64; 2]], offsets: &[f64]) -> Vec<[f64; 2]> {
    let n = route.len();
    if n == 0 {
        return Vec::new();
    }
    let (cx, cz) = split_route(route);
    let (nx, nz, _) = centre_normals(&cx, &cz);
    (0..n)
        .map(|i| [cx[i] + offsets[i] * nx[i], cz[i] + offsets[i] * nz[i]])
        .collect()
}

fn solve_offsets(route: &[[f64; 2]], skill: Skill) -> Vec<f64> {
    let n = route.len();
    if n < 6 {
        return vec![0.0; n];
    }
    let mut cx = vec![0.0; n];
    let mut cz = vec![0.0; n];
    for i in 0..n {
        cx[i] = route[i][0];
        cz[i] = route[i][1];
    }
    let (nx, nz, h) = centre_normals(&cx, &cz);
    let mut k0 = vec![0.0; n];
    let mut lo = vec![0.0; n];
    let mut hi = vec![0.0; n];

    let span = 3.min(1.max(n / 12));
    for i in 0..n {
        let im = wrap(i as isize - span as isize, n);
        let ip = wrap(i as isize + span as isize, n);
        let ax = cx[i] - cx[im];
        let az = cz[i] - cz[im];
        let bx = cx[ip] - cx[i];
        let bz = cz[ip] - cz[i];
        let denom = (ax.hypot(az) * bx.hypot(bz) * (ax + bx).hypot(az + bz)).max(1e-6);
        let k = (2.0 * (ax * bz - az * bx)) / denom;
        k0[i] = k;
        lo[i] = -LIMIT;
        hi[i] = LIMIT;
        if k > 0.0 {
            hi[i] = LIMIT.min(0.8 / k);
        } else if k < 0.0 {
            lo[i] = (-LIMIT).max(0.8 / k);
        }
    }

    let mut s = vec![0.0; n];
    let mut s_try = vec![0.0; n];
    let mut px = vec![0.0; n];
    let mut pz = vec![0.0; n];
    let mut v = vec![0.0; n];
    let mut k_wide = vec![0.0; n];
    let mut ds = vec![0.0; n];
    let mut w_raw = vec![0.0; n];
    let mut w_k = vec![0.0; n];
    let mut w_p = vec![0.0; n];
    let mut d0 = vec![0.0; n];
    let mut d1 = vec![0.0; n];
    let mut d2 = vec![0.0; n];
    let mut g = vec![0.0; n];
    let mut rhs = vec![0.0; n];
    let mut step = vec![0.0; n];
    let mut z = vec![0.0; n];
    let mut y = vec![0.0; n];
    let mut l_bound = vec![0.0; n];
    let mut u_bound = vec![0.0; n];
    let m = n - 2;
    let mut f = Factor::new(m);

    let w_t = 2e-4;
    let w_r = 2e-6;
    let damp = 1e-4;
    let outer_iters = 5;
    let admm_iters = 28;
    let alpha = 1.6;
    let smooth_r = 6.min(1.max(n / 20));

    // Reweight bends where the car must slow down. The objective penalises
    // curvature, abrupt lane changes and excess distance on faster sections.
    for _ in 0..outer_iters {
        for i in 0..n {
            px[i] = cx[i] + s[i] * nx[i];
            pz[i] = cz[i] + s[i] * nz[i];
        }

        predict_speed_arrays(&px, &pz, skill, &mut v, &mut k_wide, &mut ds);
        let v_span = (skill.max - skill.min).max(1.0);
        for i in 0..n {
            let slow = (skill.max - v[i]) / v_span;
            let turn = clamp(k_wide[i].abs() * 22.0, 0.0, 1.0);
            w_raw[i] = 0.75 + 2.25 * slow.max(turn);
            let flat = clamp((v[i] - (skill.max - 2.5)) / 2.5, 0.0, 1.0);
            w_p[i] = 0.008 * flat;
        }
        let mut w_sum = 0.0;
        for i in 0..n {
            let mut acc = 0.0;
            for j in -(smooth_r as isize)..=(smooth_r as isize) {
                acc += w_raw[wrap(i as isize + j, n)];
            }
            w_k[i] = acc / (2 * smooth_r + 1) as f64;
            w_sum += w_k[i];
        }
        let rho = 5e-4 * (w_sum / n as f64);

        d0.fill(0.0);
        d1.fill(0.0);
        d2.fill(0.0);
        g.fill(0.0);

        for i in 0..n {
            let im = wrap(i as isize - 1, n);
            let ip = (i + 1) % n;
            let ax = px[i] - px[im];
            let az = pz[i] - pz[im];
            let bx = px[ip] - px[i];
            let bz = pz[ip] - pz[i];
            let cxv = ax + bx;
            let czv = az + bz;
            let a2 = (ax * ax + az * az).max(1e-6);
            let b2 = (bx * bx + bz * bz).max(1e-6);
            let c2 = (cxv * cxv + czv * czv).max(1e-6);
            let la = a2.sqrt();
            let lb = b2.sqrt();
            let lc = c2.sqrt();
            let inv_d = 2.0 / (la * lb * lc);
            let k = (ax * bz - az * bx) * inv_d;
            let ia2 = 1.0 / a2;
            let ib2 = 1.0 / b2;
            let ic2 = 1.0 / c2;
            let j_l = (-bz * inv_d + k * (ax * ia2 + cxv * ic2)) * nx[im]
                + (bx * inv_d + k * (az * ia2 + czv * ic2)) * nz[im];
            let j_c = (czv * inv_d - k * (ax * ia2 - bx * ib2)) * nx[i]
                + (-cxv * inv_d - k * (az * ia2 - bz * ib2)) * nz[i];
            let j_r = (-az * inv_d - k * (bx * ib2 + cxv * ic2)) * nx[ip]
                + (ax * inv_d - k * (bz * ib2 + czv * ic2)) * nz[ip];

            let w = w_k[i] * 0.5 * (la + lb);
            d0[im] += w * j_l * j_l;
            d0[i] += w * j_c * j_c;
            d0[ip] += w * j_r * j_r;
            d1[im] += w * j_l * j_c;
            d1[i] += w * j_c * j_r;
            d2[im] += w * j_l * j_r;
            g[im] += w * k * j_l;
            g[i] += w * k * j_c;
            g[ip] += w * k * j_r;

            let wt = w_t / h[i];
            let diff = s[ip] - s[i];
            d0[i] += wt;
            d0[ip] += wt;
            d1[i] -= wt;
            g[i] -= wt * diff;
            g[ip] += wt * diff;

            d0[i] += w_r + damp + rho;
            g[i] += w_r * s[i] - w_p[i] * k0[i] * h[i];

            l_bound[i] = lo[i] - s[i];
            u_bound[i] = hi[i] - s[i];
        }

        factor_cyclic(&d0, &d1, &d2, n, &mut f);
        z.fill(0.0);
        y.fill(0.0);
        for _ in 0..admm_iters {
            for i in 0..n {
                rhs[i] = rho * (z[i] - y[i]) - g[i];
            }
            solve_cyclic(&f, &rhs, &mut step, n);
            for i in 0..n {
                let x_hat = alpha * step[i] + (1.0 - alpha) * z[i];
                let zi = clamp(x_hat + y[i], l_bound[i], u_bound[i]);
                y[i] += x_hat - zi;
                z[i] = zi;
            }
        }

        // Accept a step only if it improves the nonlinear objective too.
        let base_cost = evaluate_obj(
            &cx, &cz, &nx, &nz, &h, &k0, &s, &w_k, &w_p, w_t, w_r, &mut px, &mut pz,
        );
        let mut accepted = false;
        let mut max_move = 0.0;
        for frac in [1.0, 0.5, 0.25] {
            max_move = 0.0;
            for i in 0..n {
                let next = clamp(s[i] + frac * z[i], lo[i], hi[i]);
                let mv = (next - s[i]).abs();
                if mv > max_move {
                    max_move = mv;
                }
                s_try[i] = next;
            }
            if evaluate_obj(
                &cx, &cz, &nx, &nz, &h, &k0, &s_try, &w_k, &w_p, w_t, w_r, &mut px, &mut pz,
            ) <= base_cost + 1e-12
            {
                s.copy_from_slice(&s_try);
                accepted = true;
                break;
            }
        }
        if !accepted || max_move < 1e-3 {
            break;
        }
    }

    let mut out = vec![0.0; n];
    for i in 0..n {
        let si = if s[i].is_finite() { s[i] } else { 0.0 };
        out[i] = clamp(si, -LIMIT, LIMIT);
    }
    out
}

/// Signed lateral offsets around a closed route, in metres.
pub fn racing_line(route: &[[f64; 2]], skill: Skill) -> Vec<f64> {
    solve_offsets(route, skill)
}

/// Offsets together with the speed plan on the optimised line.
pub fn racing_line_full(route: &[[f64; 2]], skill: Skill) -> RacingLine {
    let offsets = solve_offsets(route, skill);
    let shifted = apply_offsets(route, &offsets);
    let (speed, curvature) = predict_speed(&shifted, skill);
    RacingLine {
        offsets,
        speed,
        curvature,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill() -> Skill {
        Skill {
            max: 33.25,
            lateral: 35.0,
            brake: 12.1,
            min: 13.5,
            yaw: 1.42,
        }
    }

    fn circle(n: usize, radius: f64) -> Vec<[f64; 2]> {
        (0..n)
            .map(|i| {
                let t = i as f64 / n as f64 * std::f64::consts::TAU;
                [radius * t.cos(), radius * t.sin()]
            })
            .collect()
    }

    fn oval(n: usize) -> Vec<[f64; 2]> {
        (0..n)
            .map(|i| {
                let t = i as f64 / n as f64 * std::f64::consts::TAU;
                [48.0 * t.cos(), 22.0 * t.sin()]
            })
            .collect()
    }

    #[test]
    fn predict_speed_matches_route_length() {
        let route = circle(48, 40.0);
        let (speed, curvature) = predict_speed(&route, skill());
        assert_eq!(speed.len(), route.len());
        assert_eq!(curvature.len(), route.len());
        assert!(speed.iter().all(|v| v.is_finite()));
        assert!(curvature.iter().all(|k| k.is_finite()));
    }

    #[test]
    fn tighter_circle_is_slower_and_more_curved() {
        let wide = circle(72, 80.0);
        let tight = circle(72, 18.0);
        let (v_wide, k_wide) = predict_speed(&wide, skill());
        let (v_tight, k_tight) = predict_speed(&tight, skill());
        let mean = |xs: &[f64]| xs.iter().sum::<f64>() / xs.len() as f64;
        assert!(mean(&v_tight) < mean(&v_wide));
        let mean_abs = |xs: &[f64]| xs.iter().map(|k| k.abs()).sum::<f64>() / xs.len() as f64;
        assert!(mean_abs(&k_tight) > mean_abs(&k_wide));
        for v in v_tight.iter().chain(v_wide.iter()) {
            assert!(*v >= skill().min - 1e-9 && *v <= skill().max + 1e-9);
        }
    }

    #[test]
    fn higher_lateral_grip_raises_corner_speed() {
        let route = circle(60, 22.0);
        let slow = Skill {
            lateral: 25.0,
            yaw: 1.1,
            ..skill()
        };
        let fast = Skill {
            lateral: 41.0,
            yaw: 1.51,
            ..skill()
        };
        let (v_slow, _) = predict_speed(&route, slow);
        let (v_fast, _) = predict_speed(&route, fast);
        let mean = |xs: &[f64]| xs.iter().sum::<f64>() / xs.len() as f64;
        assert!(mean(&v_fast) > mean(&v_slow));
    }

    #[test]
    fn short_route_keeps_zero_offsets() {
        let route = circle(5, 20.0);
        let offsets = racing_line(&route, skill());
        assert_eq!(offsets, vec![0.0; 5]);
        let full = racing_line_full(&route, skill());
        assert_eq!(full.offsets, offsets);
        assert_eq!(full.speed.len(), 5);
        assert_eq!(full.curvature.len(), 5);
    }

    #[test]
    fn racing_line_stays_inside_the_road_limit() {
        let route = oval(96);
        let offsets = racing_line(&route, skill());
        assert_eq!(offsets.len(), route.len());
        assert!(offsets
            .iter()
            .all(|s| s.is_finite() && s.abs() <= LIMIT + 1e-12));
        assert!(offsets.iter().any(|s| s.abs() > 0.05));
    }

    #[test]
    fn full_result_reuses_the_same_offsets() {
        let route = oval(80);
        let offsets = racing_line(&route, skill());
        let full = racing_line_full(&route, skill());
        assert_eq!(full.offsets, offsets);
        assert_eq!(full.speed.len(), route.len());
        assert_eq!(full.curvature.len(), route.len());
        assert!(full.speed.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn empty_route_returns_empty_plans() {
        let route: [[f64; 2]; 0] = [];
        let (speed, curvature) = predict_speed(&route, skill());
        assert!(speed.is_empty() && curvature.is_empty());
        assert!(racing_line(&route, skill()).is_empty());
        let full = racing_line_full(&route, skill());
        assert!(full.offsets.is_empty());
    }
}

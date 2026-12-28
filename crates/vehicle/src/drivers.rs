//! Seeded rival launches and racing styles.
//! Durations are 60 Hz physics ticks. Separate streams keep each grid slot repeatable.

const LANE_SPAN: f64 = 1.6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Launch {
    pub delay: u32,
    pub ramp: u32,
    pub lane: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    LateApex,
    EarlyTurn,
    Defend,
    OutInOut,
    Balanced,
}

impl Policy {
    fn apex_scale(self) -> f64 {
        match self {
            Self::LateApex => 0.78,
            Self::EarlyTurn => 0.95,
            Self::Defend => 1.05,
            Self::OutInOut => 1.18,
            Self::Balanced => 1.0,
        }
    }

    fn entry_scale(self) -> f64 {
        match self {
            Self::LateApex => 0.72,
            Self::EarlyTurn => 1.28,
            Self::Defend => 0.88,
            Self::OutInOut => 1.12,
            Self::Balanced => 1.0,
        }
    }

    fn look_offset(self) -> f64 {
        match self {
            Self::LateApex => 2.0,
            Self::EarlyTurn => -1.0,
            Self::Defend => 1.0,
            Self::OutInOut => 2.0,
            Self::Balanced => 0.0,
        }
    }

    fn pass_side(self) -> f64 {
        match self {
            Self::LateApex | Self::Defend | Self::Balanced => 1.0,
            Self::EarlyTurn | Self::OutInOut => -1.0,
        }
    }
}

const ANCHORS: [Policy; 5] = [
    Policy::LateApex,
    Policy::EarlyTurn,
    Policy::Defend,
    Policy::OutInOut,
    Policy::Balanced,
];

#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub policy: Policy,
    pub secondary: Policy,
    pub pace_index: usize,
    pub lane: f64,
    pub path_weight: f64,
    pub apex_scale: f64,
    pub entry_scale: f64,
    pub look_offset: f64,
    pub pass_side: f64,
    pub attack_wait: i32,
    pub blend: f64,
}

fn mix(seed: u32, driver: usize, salt: usize) -> u32 {
    let driver = driver as u32;
    let salt = salt as u32;
    let mut x = seed
        .wrapping_add(driver.wrapping_add(1).wrapping_mul(0x9e37_79b9))
        .wrapping_add(salt.wrapping_add(1).wrapping_mul(0x85eb_ca6b));
    x = (x ^ (x >> 16)).wrapping_mul(0x7feb_352d);
    x = (x ^ (x >> 15)).wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

pub fn unit(seed: u32, driver: usize, salt: usize) -> f64 {
    mix(seed, driver, salt) as f64 / 4_294_967_296.0
}

fn launch_slot(
    seed: u32,
    driver: usize,
    delay_lo: u32,
    delay_hi: u32,
    ramp_lo: u32,
    ramp_hi: u32,
) -> Launch {
    let d_span = delay_hi - delay_lo + 1;
    let r_span = ramp_hi - ramp_lo + 1;
    let delay = delay_lo + (unit(seed, driver, 0) * f64::from(d_span)).floor() as u32;
    let ramp = ramp_lo + (unit(seed, driver, 1) * f64::from(r_span)).floor() as u32;
    let lane = (unit(seed, driver, 2) * 2.0 - 1.0) * LANE_SPAN;
    Launch { delay, ramp, lane }
}

pub fn launches(count: usize, level: usize, seed: u32) -> Vec<Launch> {
    let n = count.clamp(1, 7);
    let lv = level.min(3);
    let delay_lo = [4u32, 2, 1, 0][lv];
    let delay_hi = [21u32, 17, 13, 10][lv];
    let ramp_lo = [16u32, 12, 9, 6][lv];
    let ramp_hi = [30u32, 26, 22, 17][lv];
    let mut out: Vec<Launch> = Vec::with_capacity(n);
    for i in 0..n {
        let mut launch = launch_slot(seed, i, delay_lo, delay_hi, ramp_lo, ramp_hi);
        if i >= 5 {
            // The narrowest window has 11 slots for at most 7 launches.
            for _ in 0..i {
                if !out.iter().any(|prior| prior.delay == launch.delay) {
                    break;
                }
                launch.delay = if launch.delay == delay_hi {
                    delay_lo
                } else {
                    launch.delay + 1
                };
            }
        }
        out.push(launch);
    }
    out
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn shuffle<T: Copy>(items: &[T], seed: u32, salt: usize) -> Vec<T> {
    let mut a = items.to_vec();
    let mut i = a.len();
    while i > 1 {
        i -= 1;
        let j = (unit(seed, i, salt) * (i + 1) as f64).floor() as usize;
        a.swap(i, j);
    }
    a
}

fn js_index(k: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let l = len as i128;
    let mut i = ((k % len) as i128 + delta as i128) % l;
    if i < 0 {
        i += l;
    }
    i as usize
}

fn at(bend: &[f64], k: usize, delta: isize) -> f64 {
    bend.get(js_index(k, delta, bend.len()))
        .copied()
        .unwrap_or(0.0)
}

// Sample curvature before or beyond the nominal turn-in. A late apex
// driver stays outside until the exit opens. A defensive driver protects
// the inside while an out-in-out driver uses the full approach.
fn line(policy: Policy, bend: &[f64], k: usize) -> f64 {
    if bend.is_empty() {
        return 0.0;
    }
    let len = bend.len() as isize;
    let here = bend.get(k).copied().unwrap_or(0.0);
    let entry = at(bend, k, 16);
    let exit = at(bend, k, 6);
    match policy {
        Policy::LateApex => at(bend, k, len - 5) - exit,
        Policy::EarlyTurn => exit - here,
        Policy::Defend => 0.9 * entry,
        Policy::OutInOut => 0.6 * (here - entry),
        Policy::Balanced => 0.0,
    }
}

// JS Math.round: nearest integer, ties toward +infinity.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

impl Style {
    // Compute a continuous closed line once. No per-frame random steering.
    // JS stores the result in a Float32Array.
    pub fn line_offsets(&self, bend: &[f64]) -> Vec<f64> {
        if bend.is_empty() {
            return Vec::new();
        }
        bend.iter()
            .enumerate()
            .map(|(k, _)| {
                let mixed = lerp(
                    line(self.policy, bend, k),
                    line(self.secondary, bend, k),
                    self.blend,
                );
                f64::from(mixed as f32)
            })
            .collect()
    }
}

pub fn styles(count: usize, level: usize, seed: u32) -> Vec<Style> {
    let policies = shuffle(&ANCHORS, seed, 11);
    let paces = shuffle(&[0usize, 1, 2, 3, 4], seed, 12);
    let lanes = shuffle(&[-2.45, 2.45, 0.0, -1.35, 1.35], seed, 13);
    let n = count.min(7);
    let lv = level.min(3);
    let slots = policies.len();
    (0..n)
        .map(|i| {
            let slot = i % slots;
            let main = policies[slot];
            let other = policies
                .get((i + 1 + (unit(seed, i, 20) * 4.0).floor() as usize) % slots)
                .copied()
                .unwrap_or(Policy::Balanced);
            let blend = 0.14 + unit(seed, i, 21) * 0.28;
            let mix_key = |main_v: f64, other_v: f64| lerp(main_v, other_v, blend);
            Style {
                policy: main,
                secondary: other,
                pace_index: paces[slot],
                lane: lanes[slot] + unit(seed, i, 24) * 0.5 - 0.25,
                path_weight: if lv >= 2 {
                    0.28 + unit(seed, i, 25) * 0.3
                } else {
                    0.0
                },
                apex_scale: mix_key(main.apex_scale(), other.apex_scale()),
                entry_scale: mix_key(main.entry_scale(), other.entry_scale()),
                look_offset: js_round(mix_key(main.look_offset(), other.look_offset())),
                pass_side: main.pass_side(),
                attack_wait: js_round(30.0 * unit(seed, i, 26)) as i32 - 12,
                blend,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn js_imul(a: u32, b: u32) -> u32 {
        a.wrapping_mul(b)
    }

    fn js_mix(seed: u32, driver: u32, salt: u32) -> u32 {
        let mut x = seed
            .wrapping_add(js_imul(driver.wrapping_add(1), 0x9e37_79b9))
            .wrapping_add(js_imul(salt.wrapping_add(1), 0x85eb_ca6b));
        x = js_imul(x ^ (x >> 16), 0x7feb_352d);
        x = js_imul(x ^ (x >> 15), 0x846c_a68b);
        x ^ (x >> 16)
    }

    fn js_unit(seed: u32, driver: usize, salt: usize) -> f64 {
        js_mix(seed, driver as u32, salt as u32) as f64 / 4_294_967_296.0
    }

    #[test]
    fn unit_matches_js_hash_and_stays_in_half_open_unit_interval() {
        for seed in [0, 1, 41, 0xffff_ffff, 0x9e37_79b9] {
            for driver in 0..8 {
                for salt in [0, 1, 2, 11, 20, 26, 30, 48] {
                    let got = unit(seed, driver, salt);
                    assert_eq!(got, js_unit(seed, driver, salt));
                    assert!((0.0..1.0).contains(&got));
                }
            }
        }
        assert_ne!(unit(0, 0, 0), unit(0, 0, 1));
        assert_ne!(unit(0, 0, 0), unit(1, 0, 0));
        assert_eq!(unit(7, 3, 2), unit(7, 3, 2));
    }

    #[test]
    fn launches_clamp_like_js_and_stay_inside_level_windows() {
        assert_eq!(launches(0, 1, 9).len(), 1);
        assert_eq!(launches(9, 1, 9).len(), 7);
        let windows = [
            (4u32, 21u32, 16u32, 30u32),
            (2, 17, 12, 26),
            (1, 13, 9, 22),
            (0, 10, 6, 17),
        ];
        for (level, &(dlo, dhi, rlo, rhi)) in windows.iter().enumerate() {
            for seed in [0u32, 1, 41, 99] {
                let rows = launches(5, level, seed);
                assert_eq!(rows, launches(5, level, seed));
                for (i, row) in rows.iter().enumerate() {
                    assert!((dlo..=dhi).contains(&row.delay));
                    assert!((rlo..=rhi).contains(&row.ramp));
                    assert!(row.lane >= -LANE_SPAN && row.lane < LANE_SPAN);
                    let delay =
                        dlo + (js_unit(seed, i, 0) * f64::from(dhi - dlo + 1)).floor() as u32;
                    let ramp =
                        rlo + (js_unit(seed, i, 1) * f64::from(rhi - rlo + 1)).floor() as u32;
                    let lane = (js_unit(seed, i, 2) * 2.0 - 1.0) * LANE_SPAN;
                    assert_eq!(row.delay, delay);
                    assert_eq!(row.ramp, ramp);
                    assert_eq!(row.lane, lane);
                }
            }
        }
        assert_eq!(launches(3, 99, 4), launches(3, 3, 4));
        assert_ne!(launches(5, 2, 0), launches(5, 2, 1));
    }

    fn js_shuffle<T: Copy>(items: &[T], seed: u32, salt: usize) -> Vec<T> {
        let mut a = items.to_vec();
        let mut i = a.len();
        while i > 1 {
            i -= 1;
            let j = (js_unit(seed, i, salt) * (i + 1) as f64).floor() as usize;
            a.swap(i, j);
        }
        a
    }

    fn js_line(policy: Policy, bend: &[f64], k: usize) -> f64 {
        let l = bend.len();
        let here = bend[k];
        let entry = bend[(k + 16) % l];
        let exit = bend[(k + 6) % l];
        match policy {
            Policy::LateApex => bend[(k + l - 5) % l] - exit,
            Policy::EarlyTurn => exit - here,
            Policy::Defend => 0.9 * entry,
            Policy::OutInOut => 0.6 * (here - entry),
            Policy::Balanced => 0.0,
        }
    }

    #[test]
    fn styles_match_js_shuffle_mix_and_keep_five_distinct_policies() {
        let anchors = ANCHORS;
        for seed in [1u32, 2, 3, 4, 5, 41] {
            let policies = js_shuffle(&anchors, seed, 11);
            let paces = js_shuffle(&[0usize, 1, 2, 3, 4], seed, 12);
            let lanes = js_shuffle(&[-2.45, 2.45, 0.0, -1.35, 1.35], seed, 13);
            for level in 0..=3 {
                let got = styles(5, level, seed);
                assert_eq!(got.len(), 5);
                let mut seen = [false; 5];
                for (i, style) in got.iter().enumerate() {
                    let main = policies[i];
                    let other =
                        policies[(i + 1 + (js_unit(seed, i, 20) * 4.0).floor() as usize) % 5];
                    let blend = 0.14 + js_unit(seed, i, 21) * 0.28;
                    assert_eq!(style.policy, main);
                    assert_eq!(style.secondary, other);
                    assert_ne!(style.policy, style.secondary);
                    assert_eq!(style.pace_index, paces[i]);
                    assert_eq!(style.lane, lanes[i] + js_unit(seed, i, 24) * 0.5 - 0.25);
                    let path = if level >= 2 {
                        0.28 + js_unit(seed, i, 25) * 0.3
                    } else {
                        0.0
                    };
                    assert_eq!(style.path_weight, path);
                    assert_eq!(
                        style.apex_scale,
                        lerp(main.apex_scale(), other.apex_scale(), blend)
                    );
                    assert_eq!(
                        style.entry_scale,
                        lerp(main.entry_scale(), other.entry_scale(), blend)
                    );
                    assert_eq!(
                        style.look_offset,
                        js_round(lerp(main.look_offset(), other.look_offset(), blend))
                    );
                    assert_eq!(style.pass_side, main.pass_side());
                    assert_eq!(
                        style.attack_wait,
                        js_round(30.0 * js_unit(seed, i, 26)) as i32 - 12
                    );
                    assert!((-12..=18).contains(&style.attack_wait));
                    assert!((0.14..0.42).contains(&style.blend));
                    assert_eq!(style.blend, blend);
                    seen[style.policy as usize] = true;
                    let clone = style.clone();
                    assert_eq!(clone, *style);
                }
                assert!(seen.iter().all(|&v| v));
            }
        }
        assert!(styles(0, 1, 1).is_empty());
        assert_eq!(styles(9, 1, 1).len(), 7);
        assert_eq!(styles(3, 1, 7).len(), 3);
        assert_eq!(styles(5, 1, 3)[0].path_weight, 0.0);
        assert!(styles(5, 2, 3)[0].path_weight >= 0.28);
    }

    #[test]
    fn line_offsets_follow_closed_bend_policies_and_float32_store() {
        let bend: Vec<f64> = (0..24).map(|k| (k as f64 * 0.17).sin()).collect();
        for seed in [0u32, 8, 41] {
            for style in styles(5, 3, seed) {
                let got = style.line_offsets(&bend);
                assert_eq!(got.len(), bend.len());
                for (k, value) in got.iter().enumerate() {
                    let mixed = lerp(
                        js_line(style.policy, &bend, k),
                        js_line(style.secondary, &bend, k),
                        style.blend,
                    );
                    assert_eq!(*value, f64::from(mixed as f32));
                }
            }
        }
        let balanced = Style {
            policy: Policy::Balanced,
            secondary: Policy::Balanced,
            pace_index: 0,
            lane: 0.0,
            path_weight: 0.0,
            apex_scale: 1.0,
            entry_scale: 1.0,
            look_offset: 0.0,
            pass_side: 1.0,
            attack_wait: 0,
            blend: 0.2,
        };
        assert!(balanced.line_offsets(&bend).iter().all(|v| *v == 0.0));
        assert!(balanced.line_offsets(&[]).is_empty());

        let late = Style {
            policy: Policy::LateApex,
            secondary: Policy::LateApex,
            blend: 0.3,
            ..balanced.clone()
        };
        let sample = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0, 1.1, 1.2];
        let offsets = late.line_offsets(&sample);
        // k=0, L=12: bend[(0+12-5)%12] - bend[(0+6)%12] = 0.8 - 0.7
        assert_eq!(offsets[0], f64::from((sample[7] - sample[6]) as f32));
    }

    fn launch_from_hash(seed: u32, driver: usize, level: usize) -> Launch {
        let lv = level.min(3);
        let delay_lo = [4u32, 2, 1, 0][lv];
        let delay_hi = [21u32, 17, 13, 10][lv];
        let ramp_lo = [16u32, 12, 9, 6][lv];
        let ramp_hi = [30u32, 26, 22, 17][lv];
        let delay = delay_lo
            + (js_unit(seed, driver, 0) * f64::from(delay_hi - delay_lo + 1)).floor() as u32;
        let ramp =
            ramp_lo + (js_unit(seed, driver, 1) * f64::from(ramp_hi - ramp_lo + 1)).floor() as u32;
        let lane = (js_unit(seed, driver, 2) * 2.0 - 1.0) * LANE_SPAN;
        Launch { delay, ramp, lane }
    }

    #[test]
    fn launches_and_styles_keep_identical_seeded_prefix_through_five() {
        for seed in [0u32, 1, 41, 99, 0xffff_ffff] {
            for level in 0..=5 {
                let launches5 = launches(5, level, seed);
                let styles5 = styles(5, level, seed);
                assert_eq!(launches(0, level, seed), launches(1, level, seed));
                assert!(styles(0, level, seed).is_empty());
                for count in 1..=5 {
                    assert_eq!(launches(count, level, seed), launches5[..count]);
                    assert_eq!(styles(count, level, seed), styles5[..count]);
                }
                assert_eq!(&launches(6, level, seed)[..5], launches5.as_slice());
                assert_eq!(&launches(7, level, seed)[..5], launches5.as_slice());
                assert_eq!(&styles(6, level, seed)[..5], styles5.as_slice());
                assert_eq!(&styles(7, level, seed)[..5], styles5.as_slice());
            }
        }
    }

    #[test]
    fn six_and_seven_opponents_reuse_profiles_and_stay_bounded() {
        let windows = [
            (4u32, 21u32, 16u32, 30u32),
            (2, 17, 12, 26),
            (1, 13, 9, 22),
            (0, 10, 6, 17),
        ];
        for seed in [0u32, 1, 2, 3, 4, 5, 41, 99] {
            let policies = js_shuffle(&ANCHORS, seed, 11);
            let paces = js_shuffle(&[0usize, 1, 2, 3, 4], seed, 12);
            let lanes = js_shuffle(&[-2.45, 2.45, 0.0, -1.35, 1.35], seed, 13);
            for level in 0..=3 {
                let (dlo, dhi, rlo, rhi) = windows[level];
                for count in [6usize, 7, 8, 9, usize::MAX] {
                    let rows = launches(count, level, seed);
                    let capped = count.min(7).max(1);
                    assert_eq!(rows.len(), capped);
                    assert_eq!(rows, launches(count, level, seed));
                    for (i, row) in rows.iter().enumerate() {
                        assert!((dlo..=dhi).contains(&row.delay));
                        assert!((rlo..=rhi).contains(&row.ramp));
                        assert!(row.lane >= -LANE_SPAN && row.lane < LANE_SPAN);
                        if i < 5 {
                            assert_eq!(*row, launch_from_hash(seed, i, level));
                        } else {
                            let hashed = launch_from_hash(seed, i, level);
                            assert_eq!(row.ramp, hashed.ramp);
                            assert_eq!(row.lane, hashed.lane);
                            if rows[..i].iter().all(|prev| prev.delay != hashed.delay) {
                                assert_eq!(*row, hashed);
                            } else {
                                assert_ne!(row.delay, hashed.delay);
                            }
                            assert!(rows[..i].iter().all(|prev| prev != row));
                            assert!(rows[..i].iter().all(|prev| prev.delay != row.delay));
                        }
                    }
                }
                for count in [6usize, 7, 8, 9, usize::MAX] {
                    let got = styles(count, level, seed);
                    assert_eq!(got.len(), count.min(7));
                    assert_eq!(got, styles(count, level, seed));
                    for (i, style) in got.iter().enumerate() {
                        let slot = i % 5;
                        let main = policies[slot];
                        let other =
                            policies[(i + 1 + (js_unit(seed, i, 20) * 4.0).floor() as usize) % 5];
                        let blend = 0.14 + js_unit(seed, i, 21) * 0.28;
                        assert_eq!(style.policy, main);
                        assert_eq!(style.secondary, other);
                        assert_ne!(style.policy, style.secondary);
                        assert_eq!(style.pace_index, paces[slot]);
                        assert!(style.pace_index < 5);
                        assert_eq!(style.lane, lanes[slot] + js_unit(seed, i, 24) * 0.5 - 0.25);
                        let path = if level >= 2 {
                            0.28 + js_unit(seed, i, 25) * 0.3
                        } else {
                            0.0
                        };
                        assert_eq!(style.path_weight, path);
                        assert_eq!(
                            style.apex_scale,
                            lerp(main.apex_scale(), other.apex_scale(), blend)
                        );
                        assert_eq!(
                            style.entry_scale,
                            lerp(main.entry_scale(), other.entry_scale(), blend)
                        );
                        assert_eq!(
                            style.look_offset,
                            js_round(lerp(main.look_offset(), other.look_offset(), blend))
                        );
                        assert_eq!(style.pass_side, main.pass_side());
                        assert_eq!(
                            style.attack_wait,
                            js_round(30.0 * js_unit(seed, i, 26)) as i32 - 12
                        );
                        assert!((-12..=18).contains(&style.attack_wait));
                        assert!((0.14..0.42).contains(&style.blend));
                    }
                }
            }
            assert_eq!(launches(7, 99, seed), launches(7, 3, seed));
            assert_eq!(launches(7, usize::MAX, seed), launches(7, 3, seed));
            assert_eq!(
                styles(7, 99, seed)[0].path_weight,
                styles(7, 3, seed)[0].path_weight
            );
            assert_eq!(styles(7, 99, seed), styles(7, 3, seed));
            assert_eq!(styles(7, usize::MAX, seed), styles(7, 3, seed));
        }
        let bend: Vec<f64> = (0..24).map(|k| (k as f64 * 0.17).sin()).collect();
        for style in styles(7, 3, 41) {
            assert_eq!(style.line_offsets(&bend).len(), bend.len());
        }
    }

    #[test]
    fn bounded_generation_avoids_panics_and_exact_launch_repeats() {
        for seed in [0u32, 1, 41, u32::MAX] {
            for level in [0usize, 3, 4, 99, usize::MAX] {
                let rows = launches(usize::MAX, level, seed);
                let grid = styles(usize::MAX, level, seed);
                assert_eq!(rows.len(), 7);
                assert_eq!(grid.len(), 7);
                assert_eq!(rows, launches(7, level.min(3), seed));
                assert_eq!(grid, styles(7, level.min(3), seed));
                for (i, row) in rows.iter().enumerate().skip(5) {
                    assert!(rows[..i].iter().all(|prev| prev != row));
                    assert!(rows[..i].iter().all(|prev| prev.delay != row.delay));
                }
            }
            let _ = launches(0, usize::MAX, seed);
            assert!(styles(0, usize::MAX, seed).is_empty());
        }
        for style in styles(7, usize::MAX, 7) {
            for bend in [
                &[][..],
                &[0.0][..],
                &[0.2, -0.4][..],
                &[0.1, 0.2, 0.3, 0.4][..],
            ] {
                let offsets = style.line_offsets(bend);
                assert_eq!(offsets.len(), bend.len());
                assert!(offsets.iter().all(|v| v.is_finite()));
            }
        }
    }
}

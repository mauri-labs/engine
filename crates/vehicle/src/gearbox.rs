use engine_time::DT;

const RATIOS: [f32; 6] = [3.33, 2.05, 1.48, 1.14, 0.93, 0.78];
const REVERSE_RATIO: f32 = 1.45;
const IDLE_RPM: f32 = 1050.0;
const REDLINE_RPM: f32 = 7000.0;
const UPSHIFT_RPM: f32 = 6400.0;
const DOWNSHIFT_RPM: f32 = 3650.0;
const SHIFT_TIME: f32 = 0.083;
const RPM_SLEW: f32 = 16600.0;
const TOP_GEAR_SCALE: f32 = 0.95;
#[cfg(test)]
const UPSHIFT_FRAC: f32 = UPSHIFT_RPM / REDLINE_RPM;
const DOWNSHIFT_FRAC: f32 = DOWNSHIFT_RPM / REDLINE_RPM;
const TIMING_RPM: f32 = 75.0;
const HYSTERESIS_RPM: f32 = 400.0;
const SLIP_SPAN: f32 = 1750.0;
const LAUNCH_SPEED: f32 = 3.2;
const TAU: f32 = std::f32::consts::TAU;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    pub ratios: &'static [f32],
    pub final_drive: f32,
    pub radius: f32,
    pub idle: f32,
    pub redline: f32,
    pub upshift: f32,
    pub shift_time: f32,
}

#[derive(Debug, Clone)]
pub struct Gearbox {
    pub manual: bool,
    pub timing: i32,
    pub gear: i32,
    pub rpm: f32,
    shift_timer: f32,
    spec: Option<Spec>,
}

impl Default for Gearbox {
    fn default() -> Self {
        Self {
            manual: false,
            timing: 0,
            gear: 1,
            rpm: IDLE_RPM,
            shift_timer: 0.0,
            spec: None,
        }
    }
}

impl Gearbox {
    pub fn configure(&mut self, spec: Option<Spec>) {
        if self.spec == spec {
            return;
        }
        self.spec = spec;
        self.shift_timer = 0.0;
        self.gear = 1;
        self.rpm = spec.map(|s| s.idle.max(1.0)).unwrap_or(IDLE_RPM);
    }

    pub fn upshift(&self) -> f32 {
        let (base, scale) = self
            .spec
            .map_or((UPSHIFT_RPM, 1.), |s| (s.upshift, s.redline / REDLINE_RPM));
        base + TIMING_RPM * scale * self.timing.clamp(-1, 1) as f32
    }

    fn top(&self) -> i32 {
        self.spec.map_or(RATIOS.len(), |s| s.ratios.len()) as i32
    }

    fn ratio(&self, gear: i32) -> f32 {
        let ratios = self.spec.map_or(RATIOS.as_slice(), |s| s.ratios);
        if gear < 1 {
            return self.spec.map_or(REVERSE_RATIO, |_| ratios[0]);
        }
        ratios[gear as usize - 1]
    }

    fn locked_rpm(&self, gear: i32, speed: f32, limit: f32) -> f32 {
        let ratio = self.ratio(gear);
        match self.spec {
            Some(s) => speed / (s.radius * TAU) * ratio * s.final_drive * 60.,
            None => wheel_rpm(ratio, speed, limit.max(1.)),
        }
    }

    fn select(&mut self, gear: i32) {
        self.gear = gear;
        self.shift_timer = self.spec.map_or(SHIFT_TIME, |s| s.shift_time);
    }

    pub fn shift(&mut self, direction: i32, speed: f32, limit: f32) {
        if !self.manual || self.gear < 1 || direction == 0 {
            return;
        }
        let next = self.gear + direction.signum();
        let redline = self.spec.map_or(REDLINE_RPM, |s| s.redline);
        if (1..=self.top()).contains(&next)
            && (direction > 0 || self.locked_rpm(next, speed.abs(), limit) <= redline)
        {
            self.select(next);
        }
    }

    pub fn drive(&mut self, speed: f32, limit: f32, gas: f32, gears: [f32; 6]) -> f32 {
        let speed = speed.abs();
        let idle = self.spec.map_or(IDLE_RPM, |s| s.idle);
        let redline = self.spec.map_or(REDLINE_RPM, |s| s.redline);
        self.shift_timer = (self.shift_timer - DT).max(0.);
        if gas < 0. {
            self.shift_timer = 0.;
            self.gear = -1;
        } else if self.gear < 1 && (gas > 0. || speed < 0.2) {
            self.gear = 1;
        }
        let locked = self.locked_rpm(self.gear, speed, limit);
        let throttle = gas.abs().clamp(0., 1.);
        // Blend out clutch slip during launch. Once engaged the shaft speed
        // must follow the wheels even if the driver keeps the pedal down.
        let slip = if self.spec.is_some() {
            (1. - speed / 8.).clamp(0., 1.)
        } else {
            1.
        };
        let target = locked.max(idle + throttle * SLIP_SPAN * slip).min(redline);
        self.rpm += (target - self.rpm).clamp(-RPM_SLEW * DT, RPM_SLEW * DT);

        let down = redline * DOWNSHIFT_FRAC;
        if !self.manual && self.gear >= 1 && self.shift_timer <= 0. {
            let scale = redline / REDLINE_RPM;
            let up = self.upshift();
            if self.gear < self.top() && locked >= up {
                self.select(self.gear + 1);
            } else if self.gear > 1
                && locked <= down
                && self.locked_rpm(self.gear - 1, speed, limit) < up - HYSTERESIS_RPM * scale
            {
                self.select(self.gear - 1);
            }
        }

        if self.shift_timer > 0. || locked >= redline || throttle <= 0. {
            return 0.;
        }

        // The same circuit force envelope applies to manual and automatic.
        // Below the torque band, a tall gear sacrifices tractive effort.
        let gear_force = if self.gear < 0 {
            1.
        } else if self.spec.is_some() {
            // Match the 46 km/h one-second launch of the six-speed cars.
            0.956 * speed_gear_force(speed, limit, gears)
        } else {
            gears[self.gear as usize - 1] / gears[0].abs().max(1e-3)
        };
        let launch = if self.gear > 1 && locked < down {
            let coupled = (locked / down).clamp(0., 1.);
            let pull = 0.12 + 0.18 * self.ratio(self.gear) / self.ratio(2);
            pull + (1. - pull) * coupled * coupled
        } else if speed < LAUNCH_SPEED {
            0.65 + 0.35 * ((self.rpm - idle) / 1650.).clamp(0., 1.)
        } else {
            1.
        };
        (gear_force * launch).clamp(0., 1.)
    }
}

fn wheel_rpm(ratio: f32, speed: f32, limit: f32) -> f32 {
    let limit = limit.max(1.0);
    // Effective final drive is scaled to each preset's maximum road speed.
    (speed / limit) * REDLINE_RPM * TOP_GEAR_SCALE * (ratio / RATIOS[5])
}

fn interpolate_gears(t: f32, gears: [f32; 6]) -> f32 {
    let x = t.clamp(0.0, 1.0) * 5.0;
    let i = x.floor() as usize;
    let f = x - i as f32;
    let a = gears[i.min(5)];
    let b = gears[(i + 1).min(5)];
    a + (b - a) * f
}

fn speed_gear_force(speed: f32, limit: f32, gears: [f32; 6]) -> f32 {
    let first = gears[0].abs().max(1e-3);
    let sample = interpolate_gears((speed / limit.max(1.0)).clamp(0.0, 1.0), gears);
    (sample / first).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIGHT: [f32; 6] = [2.8, 2.3, 1.9, 1.5, 1.25, 1.0];
    const LIMIT: f32 = 25.0;
    const CAP: f32 = 35.0;

    const RATIOS_4: [f32; 4] = [3.25, 2.10, 1.48, 1.10];
    const RATIOS_5: [f32; 5] = [3.45, 2.40, 1.78, 1.36, 1.06];
    const RATIOS_7: [f32; 7] = [4.40, 3.35, 2.65, 2.15, 1.78, 1.48, 1.18];
    const LONG_FIRST: [f32; 5] = [2.05, 1.48, 1.16, 0.95, 0.80];

    const SPEC_4: Spec = Spec {
        ratios: &RATIOS_4,
        final_drive: 4.20,
        radius: 0.318,
        idle: 850.0,
        redline: 6200.0,
        upshift: 6200.0 * UPSHIFT_FRAC,
        shift_time: 0.11,
    };
    const SPEC_5: Spec = Spec {
        ratios: &RATIOS_5,
        final_drive: 4.50,
        radius: 0.322,
        idle: 900.0,
        redline: 6500.0,
        upshift: 6500.0 * UPSHIFT_FRAC,
        shift_time: 0.095,
    };
    const SPEC_7: Spec = Spec {
        ratios: &RATIOS_7,
        final_drive: 4.70,
        radius: 0.330,
        idle: 1100.0,
        redline: 7100.0,
        upshift: 7100.0 * UPSHIFT_FRAC,
        shift_time: 0.07,
    };
    const SPEC_LONG: Spec = Spec {
        ratios: &LONG_FIRST,
        final_drive: 3.20,
        radius: 0.33,
        idle: 780.0,
        redline: 5800.0,
        upshift: 5800.0 * UPSHIFT_FRAC,
        shift_time: 0.12,
    };

    fn expected_rpm(spec: Spec, gear: i32, speed: f32) -> f32 {
        let ratio = spec.ratios[(gear - 1) as usize];
        speed.abs() / (spec.radius * TAU) * ratio * spec.final_drive * 60.0
    }

    fn configured(spec: Spec, manual: bool, timing: i32) -> Gearbox {
        let mut g = Gearbox {
            manual,
            timing,
            ..Gearbox::default()
        };
        g.configure(Some(spec));
        g
    }

    fn settle(box_: &mut Gearbox, speed: f32, gas: f32, seconds: f32) -> f32 {
        let steps = (seconds / DT).ceil() as i32;
        let mut last = 0.0;
        for _ in 0..steps.max(1) {
            last = box_.drive(speed, LIMIT, gas, LIGHT);
        }
        last
    }

    fn settle_cap(box_: &mut Gearbox, speed: f32, gas: f32, seconds: f32) -> f32 {
        let steps = (seconds / DT).ceil() as i32;
        let mut last = 0.0;
        for _ in 0..steps.max(1) {
            last = box_.drive(speed, CAP, gas, LIGHT);
        }
        last
    }

    #[test]
    fn timing_only_moves_automatic_shift_point() {
        for (timing, expected) in [(-1, [2, 2]), (0, [1, 2]), (1, [1, 1])] {
            for (rpm, gear) in [6350., 6450.].into_iter().zip(expected) {
                let speed = LIMIT * rpm / wheel_rpm(RATIOS[0], LIMIT, LIMIT);
                for manual in [false, true] {
                    let mut gearbox = Gearbox {
                        timing,
                        manual,
                        ..Gearbox::default()
                    };
                    gearbox.drive(speed, LIMIT, 1., LIGHT);
                    assert_eq!(gearbox.gear, if manual { 1 } else { gear });
                }
            }
        }
    }

    #[test]
    fn default_is_automatic_first_gear_at_idle() {
        let g = Gearbox::default();
        assert!(!g.manual);
        assert_eq!(g.gear, 1);
        assert!((g.rpm - IDLE_RPM).abs() < 1e-3);
    }

    #[test]
    fn launch_rpm_rises_smoothly_and_multiplier_stays_unit_interval() {
        let mut g = Gearbox::default();
        let before = g.rpm;
        let m = g.drive(0.0, LIMIT, 1.0, LIGHT);
        assert!((g.rpm - before).abs() <= RPM_SLEW * DT + 1e-3);
        assert!((0.0..=1.0).contains(&m));
        settle(&mut g, 0.0, 1.0, 0.45);
        assert!(g.rpm > IDLE_RPM + 800.0);
        assert!(g.rpm < REDLINE_RPM);
        assert_eq!(g.gear, 1);
    }

    #[test]
    fn first_gear_matches_profile_force_and_taller_gears_reduce_it() {
        let mut g = Gearbox {
            manual: true,
            ..Gearbox::default()
        };
        settle(&mut g, 6.0, 1.0, 0.4);
        let first = g.drive(6.0, LIMIT, 1.0, LIGHT);
        assert!((first - 1.0).abs() < 0.05);
        g.shift(1, 6.0, LIMIT);
        settle(&mut g, 6.0, 1.0, SHIFT_TIME + 0.2);
        let second = g.drive(6.0, LIMIT, 1.0, LIGHT);
        assert!(second < first);
        assert!((second - LIGHT[1] / LIGHT[0]).abs() < 0.08);
    }

    #[test]
    fn automatic_upshift_uses_hysteresis() {
        let mut g = Gearbox::default();
        let mut speed: f32 = 0.0;
        for _ in 0..((8.0 / DT) as i32) {
            speed = (speed + 4.5 * DT).min(LIMIT);
            g.drive(speed, LIMIT, 1.0, LIGHT);
            if g.gear >= 2 && g.shift_timer <= 0.0 {
                break;
            }
        }
        assert!(g.gear >= 2);
        let held = g.gear;
        let drop = (speed * 0.92).max(0.0);
        settle(&mut g, drop, 1.0, 0.25);
        assert_eq!(g.gear, held);
    }

    #[test]
    fn automatic_reaches_top_gear_before_class_limit_with_drive_left() {
        let mut g = Gearbox::default();
        let mut speed: f32 = 0.0;
        for _ in 0..((14.0 / DT) as i32) {
            speed = (speed + 3.2 * DT).min(LIMIT);
            g.drive(speed, LIMIT, 1.0, LIGHT);
        }
        assert_eq!(g.gear, 6);
        let m = g.drive(LIMIT, LIMIT, 1.0, LIGHT);
        assert!(m > 0.2);
        assert!(g.rpm < REDLINE_RPM);
    }

    #[test]
    fn limiter_cuts_drive_when_held_in_a_short_gear() {
        let mut g = Gearbox {
            manual: true,
            ..Gearbox::default()
        };
        settle(&mut g, LIMIT * 0.55, 1.0, 0.8);
        assert!(g.rpm >= REDLINE_RPM - 1.0);
        assert_eq!(g.drive(LIMIT * 0.55, LIMIT, 1.0, LIGHT), 0.0);
    }

    #[test]
    fn shifts_interrupt_torque_briefly() {
        let mut g = Gearbox {
            manual: true,
            ..Gearbox::default()
        };
        settle(&mut g, 8.0, 1.0, 0.35);
        g.shift(1, 8.0, LIMIT);
        assert_eq!(g.gear, 2);
        assert_eq!(g.drive(8.0, LIMIT, 1.0, LIGHT), 0.0);
        settle(&mut g, 8.0, 1.0, SHIFT_TIME + DT);
        assert!(g.drive(8.0, LIMIT, 1.0, LIGHT) > 0.0);
    }

    #[test]
    fn manual_sequential_shifts_stay_in_range_and_block_overrev_downshifts() {
        let mut g = Gearbox {
            manual: true,
            ..Gearbox::default()
        };
        g.shift(-1, 4.0, LIMIT);
        assert_eq!(g.gear, 1);
        for _ in 0..8 {
            g.shift(1, 4.0, LIMIT);
        }
        assert_eq!(g.gear, 6);
        g.gear = 2;
        g.shift(-1, LIMIT * 0.7, LIMIT);
        assert_eq!(g.gear, 2);
        g.shift(-1, 3.0, LIMIT);
        assert_eq!(g.gear, 1);
    }

    #[test]
    fn negative_throttle_selects_reverse_and_forward_returns_to_first() {
        let mut g = Gearbox::default();
        for _ in 0..4 {
            g.drive(0., LIMIT, -1., LIGHT);
            assert_eq!(g.gear, -1);
        }
        let m = settle(&mut g, 2.0, -1.0, 0.3);
        assert_eq!(g.gear, -1);
        assert!((0.0..=1.0).contains(&m));
        settle(&mut g, 1.0, 1.0, 0.3);
        assert_eq!(g.gear, 1);
    }

    #[test]
    fn automatic_downshifts_when_speed_and_rpm_fall() {
        let mut g = Gearbox {
            gear: 4,
            rpm: 3600.0,
            ..Gearbox::default()
        };
        settle(&mut g, 2.0, 0.2, 1.2);
        assert!(g.gear < 4);
        assert!(g.gear >= 1);
    }

    #[test]
    fn configure_none_matches_unconfigured_legacy_path() {
        let mut plain = Gearbox {
            manual: true,
            timing: -1,
            ..Gearbox::default()
        };
        let mut none = Gearbox {
            manual: true,
            timing: -1,
            ..Gearbox::default()
        };
        none.configure(None);
        let mut speed = 0.0;
        for i in 0..180 {
            speed = (speed + 2.4 * DT).min(LIMIT);
            if i == 20 {
                plain.shift(1, speed, LIMIT);
                none.shift(1, speed, LIMIT);
            }
            if i == 70 {
                plain.shift(1, speed, LIMIT);
                none.shift(1, speed, LIMIT);
            }
            if i == 110 {
                plain.shift(-1, speed, LIMIT);
                none.shift(-1, speed, LIMIT);
            }
            let gas = if i > 150 { -0.6 } else { 1.0 };
            let a = plain.drive(speed, LIMIT, gas, LIGHT);
            let b = none.drive(speed, LIMIT, gas, LIGHT);
            assert_eq!(a, b);
            assert_eq!(plain.gear, none.gear);
            assert_eq!(plain.rpm, none.rpm);
            assert_eq!(plain.shift_timer, none.shift_timer);
        }
    }

    #[test]
    fn configured_idle_and_redline_replace_legacy_values() {
        for spec in [SPEC_4, SPEC_5, SPEC_7] {
            let g = configured(spec, false, 0);
            assert_eq!(g.gear, 1);
            assert!((g.rpm - spec.idle).abs() < 1e-3);
            assert!((g.rpm - IDLE_RPM).abs() > 1.0 || (spec.idle - IDLE_RPM).abs() < 1e-3);
            let mut manual = configured(spec, true, 0);
            let hold = spec.redline * spec.radius * TAU
                / (spec.ratios[0] * spec.final_drive * 60.0)
                * 1.08;
            settle_cap(&mut manual, hold, 1.0, 0.8);
            assert!(manual.rpm <= spec.redline + 1e-3);
            assert!(manual.rpm >= spec.redline - 2.0);
            assert_eq!(manual.drive(hold, CAP, 1.0, LIGHT), 0.0);
        }
    }

    #[test]
    fn configured_rpm_follows_road_speed_ratios_final_drive_and_radius() {
        let spec = SPEC_5;
        let mut g = configured(spec, true, 0);
        let redline_speed =
            spec.redline * spec.radius * TAU / (spec.ratios[0] * spec.final_drive * 60.0);
        let speed = redline_speed * 0.55;
        settle_cap(&mut g, speed, 1.0, 0.55);
        let expect = expected_rpm(spec, 1, speed);
        assert!(expect < spec.redline);
        assert!((g.rpm - expect).abs() < 8.0, "rpm {} vs {}", g.rpm, expect);
        g.shift(1, speed, CAP);
        settle_cap(&mut g, speed, 1.0, spec.shift_time + 0.45);
        let expect2 = expected_rpm(spec, 2, speed);
        assert_eq!(g.gear, 2);
        assert!(
            (g.rpm - expect2).abs() < 8.0,
            "rpm {} vs {}",
            g.rpm,
            expect2
        );
        assert!(g.rpm < expect);
    }

    #[test]
    fn configured_manual_covers_four_five_and_seven_gears() {
        for spec in [SPEC_4, SPEC_5, SPEC_7] {
            let top = spec.ratios.len() as i32;
            let mut g = configured(spec, true, 0);
            g.shift(-1, 4.0, CAP);
            assert_eq!(g.gear, 1);
            for _ in 0..12 {
                g.shift(1, 4.0, CAP);
            }
            assert_eq!(g.gear, top);
            g.shift(1, 4.0, CAP);
            assert_eq!(g.gear, top);
        }
    }

    #[test]
    fn configured_shift_time_and_throttle_are_individual() {
        let spec = SPEC_4;
        let mut g = configured(spec, true, 0);
        settle_cap(&mut g, 0.0, 0.0, 0.2);
        assert!((g.rpm - spec.idle).abs() < 2.0);
        settle_cap(&mut g, 0.0, 1.0, 0.4);
        assert!(g.rpm > spec.idle + 400.0);
        assert!(g.rpm < spec.redline);
        settle_cap(&mut g, 8.0, 1.0, 0.4);
        g.shift(1, 8.0, CAP);
        assert_eq!(g.gear, 2);
        assert_eq!(g.drive(8.0, CAP, 1.0, LIGHT), 0.0);
        settle_cap(&mut g, 8.0, 1.0, spec.shift_time * 0.45);
        assert_eq!(g.drive(8.0, CAP, 1.0, LIGHT), 0.0);
        settle_cap(&mut g, 8.0, 1.0, spec.shift_time + DT);
        assert!(g.drive(8.0, CAP, 1.0, LIGHT) > 0.0);
    }

    #[test]
    fn configured_manual_blocks_overrev_downshifts() {
        let spec = SPEC_5;
        let mut g = configured(spec, true, 0);
        g.gear = 2;
        let over =
            spec.redline * spec.radius * TAU / (spec.ratios[0] * spec.final_drive * 60.0) * 1.05;
        g.shift(-1, over, CAP);
        assert_eq!(g.gear, 2);
        g.shift(-1, 4.0, CAP);
        assert_eq!(g.gear, 1);
    }

    #[test]
    fn configured_timing_moves_automatic_upshift_point() {
        let spec = SPEC_7;
        let up = spec.redline * UPSHIFT_FRAC;
        let scale = spec.redline / REDLINE_RPM;
        let speed_for =
            |rpm: f32| rpm * spec.radius * TAU / (spec.ratios[0] * spec.final_drive * 60.0);
        for (timing, rpm, expect_shift) in [
            (-1, up - TIMING_RPM * scale - 30.0, false),
            (-1, up - TIMING_RPM * scale + 40.0, true),
            (0, up - 20.0, false),
            (0, up + 40.0, true),
            (1, up + TIMING_RPM * scale - 30.0, false),
            (1, up + TIMING_RPM * scale + 40.0, true),
        ] {
            let mut g = configured(spec, false, timing);
            let speed = speed_for(rpm);
            settle_cap(&mut g, speed, 1.0, 0.5);
            if expect_shift {
                assert!(g.gear >= 2, "timing {timing} rpm {rpm} gear {}", g.gear);
            } else {
                assert_eq!(g.gear, 1, "timing {timing} rpm {rpm}");
            }
        }
    }

    #[test]
    fn configured_automatic_uses_hysteresis_and_reaches_top() {
        for spec in [SPEC_4, SPEC_5, SPEC_7] {
            let top = spec.ratios.len() as i32;
            let mut g = configured(spec, false, 0);
            let mut speed: f32 = 0.0;
            for _ in 0..((12.0 / DT) as i32) {
                speed = (speed + 4.2 * DT).min(CAP);
                g.drive(speed, CAP, 1.0, LIGHT);
                if g.gear >= 2 && g.shift_timer <= 0.0 {
                    break;
                }
            }
            assert!(g.gear >= 2);
            let held = g.gear;
            settle_cap(&mut g, (speed * 0.97).max(0.0), 1.0, 0.25);
            assert_eq!(g.gear, held);

            let mut climb = configured(spec, false, 0);
            let mut v: f32 = 0.0;
            for _ in 0..((16.0 / DT) as i32) {
                v = (v + 3.6 * DT).min(CAP);
                climb.drive(v, CAP, 1.0, LIGHT);
            }
            assert_eq!(climb.gear, top);
            let m = climb.drive(CAP, CAP, 1.0, LIGHT);
            assert!(m > 0.15);
            assert!(climb.rpm < spec.redline);
            assert!(climb.rpm > spec.idle);
        }
    }

    #[test]
    fn configured_rpm_is_stable_at_35ms_cap() {
        for spec in [SPEC_4, SPEC_5, SPEC_7] {
            let mut g = configured(spec, false, 0);
            settle_cap(&mut g, CAP, 1.0, 2.4);
            let rpm = g.rpm;
            let gear = g.gear;
            for _ in 0..30 {
                g.drive(CAP, CAP, 1.0, LIGHT);
                assert_eq!(g.gear, gear);
                assert!((g.rpm - rpm).abs() < 1.5);
            }
            let ratio = spec.ratios[(gear - 1) as usize];
            let expect = CAP / (spec.radius * TAU) * ratio * spec.final_drive * 60.0;
            assert!((rpm - expect.min(spec.redline)).abs() < 12.0);
            assert!(rpm <= spec.redline + 1e-3);
        }
    }

    #[test]
    fn configured_reverse_and_return_to_first() {
        let spec = SPEC_5;
        let mut g = configured(spec, false, 0);
        for _ in 0..4 {
            g.drive(0., CAP, -1., LIGHT);
            assert_eq!(g.gear, -1);
        }
        settle_cap(&mut g, 2.0, -1.0, 0.35);
        assert_eq!(g.gear, -1);
        assert!(g.rpm >= spec.idle - 1.0);
        assert!(g.rpm < spec.redline);
        let m = g.drive(2.0, CAP, -1.0, LIGHT);
        assert!((0.0..=1.0).contains(&m));
        settle_cap(&mut g, 1.0, 1.0, 0.35);
        assert_eq!(g.gear, 1);
    }

    #[test]
    fn configured_high_gear_launch_is_progressively_weaker() {
        let spec = SPEC_7;
        let mut first = configured(spec, true, 0);
        settle_cap(&mut first, 1.4, 1.0, 0.45);
        let a = first.drive(1.4, CAP, 1.0, LIGHT);
        let mut high = configured(spec, true, 0);
        high.gear = 5;
        settle_cap(&mut high, 1.4, 1.0, 0.45);
        let b = high.drive(1.4, CAP, 1.0, LIGHT);
        assert!(a > 0.4);
        assert!(b < a);
        assert!(b < 0.55);
    }

    #[test]
    fn configured_automatic_force_follows_speed_not_a_long_first() {
        let mut short = configured(SPEC_5, false, 0);
        let mut long = configured(SPEC_LONG, false, 0);
        settle_cap(&mut short, 6.0, 1.0, 0.5);
        settle_cap(&mut long, 6.0, 1.0, 0.5);
        assert_eq!(short.gear, 1);
        assert_eq!(long.gear, 1);
        let a = short.drive(6.0, CAP, 1.0, LIGHT);
        let b = long.drive(6.0, CAP, 1.0, LIGHT);
        assert!((a - b).abs() < 0.02);
        let mut slow_box = configured(SPEC_5, false, 0);
        settle_cap(&mut slow_box, 1.0, 1.0, 0.35);
        let slow = slow_box.drive(1.0, CAP, 1.0, LIGHT);
        let mut fast_box = configured(SPEC_5, false, 0);
        settle_cap(&mut fast_box, 22.0, 1.0, 0.8);
        let fast = fast_box.drive(22.0, CAP, 1.0, LIGHT);
        assert!(slow > fast);
    }

    #[test]
    fn configured_manual_lugging_is_penalized() {
        let spec = SPEC_5;
        let mut matched = configured(spec, true, 0);
        settle_cap(&mut matched, 5.0, 1.0, 0.5);
        let good = matched.drive(5.0, CAP, 1.0, LIGHT);
        let mut lugged = configured(spec, true, 0);
        lugged.gear = 5;
        settle_cap(&mut lugged, 5.0, 1.0, 0.5);
        let bad = lugged.drive(5.0, CAP, 1.0, LIGHT);
        let mut auto = configured(spec, false, 0);
        auto.gear = 5;
        settle_cap(&mut auto, 5.0, 1.0, 0.5);
        let arcade = auto.drive(5.0, CAP, 1.0, LIGHT);
        assert!(good > 0.5);
        assert!(bad < good * 0.55);
        assert!(arcade > bad);
    }

    #[test]
    fn configured_zero_throttle_and_limiter_cut_drive() {
        let spec = SPEC_4;
        let mut g = configured(spec, true, 0);
        settle_cap(&mut g, 10.0, 1.0, 0.4);
        assert_eq!(g.drive(10.0, CAP, 0.0, LIGHT), 0.0);
        let hold =
            spec.redline * spec.radius * TAU / (spec.ratios[0] * spec.final_drive * 60.0) * 1.1;
        settle_cap(&mut g, hold, 1.0, 0.8);
        assert_eq!(g.gear, 1);
        assert_eq!(g.drive(hold, CAP, 1.0, LIGHT), 0.0);
    }

    #[test]
    fn reconfigure_none_restores_legacy_idle_and_six_gears() {
        let mut g = configured(SPEC_7, true, 0);
        for _ in 0..8 {
            g.shift(1, 5.0, CAP);
        }
        assert_eq!(g.gear, 7);
        g.configure(None);
        assert_eq!(g.gear, 1);
        assert!((g.rpm - IDLE_RPM).abs() < 1e-3);
        for _ in 0..8 {
            g.shift(1, 4.0, LIMIT);
        }
        assert_eq!(g.gear, 6);
    }

    #[test]
    fn cloned_gearbox_continues_independently() {
        let mut live = Gearbox {
            manual: true,
            timing: 1,
            ..Gearbox::default()
        };
        settle(&mut live, 8.0, 1.0, 0.4);
        live.shift(1, 8.0, LIMIT);
        live.drive(8.0, LIMIT, 1.0, LIGHT);
        assert_eq!(live.gear, 2);
        assert!(live.shift_timer > 0.0);

        let timer_at_fork = live.shift_timer;
        let rpm_at_fork = live.rpm;
        let mut fork = live.clone();
        let mut twin = live.clone();
        assert_eq!(fork.gear, 2);
        assert_eq!(fork.shift_timer, timer_at_fork);
        assert_eq!(fork.rpm, rpm_at_fork);

        settle(&mut live, 10.0, 1.0, SHIFT_TIME + 0.3);
        settle(&mut twin, 10.0, 1.0, SHIFT_TIME + 0.3);
        assert_eq!(live.gear, twin.gear);
        assert_eq!(live.rpm, twin.rpm);
        assert_eq!(live.shift_timer, twin.shift_timer);
        assert_eq!(fork.gear, 2);
        assert_eq!(fork.shift_timer, timer_at_fork);
        assert_eq!(fork.rpm, rpm_at_fork);

        settle(&mut fork, 3.0, -1.0, 0.4);
        assert_eq!(fork.gear, -1);
        assert_eq!(live.gear, 2);
        assert_ne!(fork.rpm, live.rpm);
    }
}

//! Rollover rescue. Chassis contact stays off until the protected interval ends
//! and a gap opens. Road, tyres and barriers stay live the whole time.
//! The host applies [`RecoveryAction`] to the vehicle; this module never
//! touches the simulation.

use std::sync::Arc;

const PROTECTION_TICKS: u32 = 108;
const UPRIGHT: f32 = 0.35;
const HOLD_TICKS: u32 = 60;
const BACK_MIN: u32 = 6;
const BACK_MAX: u32 = 40;
const GAP: f32 = 25.;
const BLINK_PERIOD: u32 = 24;
const BLINK_ON: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RecoveryAction {
    Return([f32; 3]),
    RestoreContacts,
}

#[derive(Debug, Clone)]
pub struct Recovery {
    route: Arc<[[f64; 2]]>,
    start: [f32; 3],
    ticks: u32,
    pub remaining: u32,
    pub protection_ticks: u32,
    pub upright: f32,
    pub hold_ticks: u32,
    pub back_min: u32,
    pub back_max: u32,
    pub gap: f32,
    pub blink_period: u32,
    pub blink_on: u32,
}

impl Recovery {
    pub fn new(route: &[[f64; 2]], start: [f32; 3]) -> Self {
        Self {
            route: Arc::from(route),
            start,
            ticks: 0,
            remaining: 0,
            protection_ticks: PROTECTION_TICKS,
            upright: UPRIGHT,
            hold_ticks: HOLD_TICKS,
            back_min: BACK_MIN,
            back_max: BACK_MAX,
            gap: GAP,
            blink_period: BLINK_PERIOD,
            blink_on: BLINK_ON,
        }
    }

    fn is_upright(&self, car: &[f32; 36]) -> bool {
        1. - 2. * (car[3] * car[3] + car[5] * car[5]) > self.upright
    }

    /// True when the next update can consult other vehicles. If false, pass
    /// an empty slice to update with this same car, still advancing the timer.
    pub fn needs_traffic(&self, car: &[f32; 36]) -> bool {
        self.remaining == 1
            || (self.remaining == 0
                && self.ticks.saturating_add(1) >= self.hold_ticks
                && !self.route.is_empty()
                && self.back_min < self.back_max
                && !self.is_upright(car))
    }

    // Wait for a gap before re-enabling chassis contact.
    pub fn update(&mut self, car: &[f32; 36], others: &[[f32; 36]]) -> Option<RecoveryAction> {
        if self.remaining != 0 {
            if self.remaining > 1 {
                self.remaining -= 1;
            } else if self.clear(car[0], car[2], others) {
                self.remaining = 0;
                return Some(RecoveryAction::RestoreContacts);
            }
            return None;
        }
        let target = self.place(car, others)?;
        self.remaining = self.protection_ticks;
        Some(RecoveryAction::Return(target))
    }

    pub fn just_returned(&self) -> bool {
        self.protection_ticks != 0 && self.remaining == self.protection_ticks
    }

    pub fn blink(&self) -> bool {
        self.remaining > 1
            && self.blink_period != 0
            && self.remaining % self.blink_period < self.blink_on
    }

    fn place(&mut self, car: &[f32; 36], others: &[[f32; 36]]) -> Option<[f32; 3]> {
        if self.is_upright(car) {
            self.ticks = 0;
            return None;
        }
        self.ticks += 1;
        if self.ticks < self.hold_ticks {
            return None;
        }
        self.ticks = 0;
        if self.route.is_empty() {
            return Some(self.start);
        }
        let n = self.route.len();
        let mut i = 0usize;
        let mut best = f64::INFINITY;
        for (k, point) in self.route.iter().enumerate() {
            let dx = car[0] as f64 - point[0];
            let dz = car[2] as f64 - point[1];
            let d = dx * dx + dz * dz;
            if d < best {
                best = d;
                i = k;
            }
        }
        // Start a few metres behind the accident, facing the next bend.
        let mut k = 0usize;
        for back in self.back_min..self.back_max {
            k = (i + n - (back as usize % n)) % n;
            let [x, z] = self.route[k];
            if self.clear(x as f32, z as f32, others) {
                break;
            }
        }
        let [x, z] = self.route[k];
        let [nx, nz] = self.route[(k + 1) % n];
        let yaw = libm::atan2f(-((nx - x) as f32), -((nz - z) as f32));
        Some([x as f32, z as f32, yaw])
    }

    fn clear(&self, x: f32, z: f32, others: &[[f32; 36]]) -> bool {
        others.iter().all(|o| {
            let dx = x - o[0];
            let dz = z - o[2];
            dx * dx + dz * dz > self.gap
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route() -> Vec<[f64; 2]> {
        (0..80).map(|x| [x as f64, 0.]).collect()
    }

    fn pose(x: f32, z: f32, qx: f32, qw: f32) -> [f32; 36] {
        let mut car = [0.; 36];
        car[0] = x;
        car[2] = z;
        car[3] = qx;
        car[6] = qw;
        car
    }

    fn roof() -> [f32; 36] {
        pose(40., 0., 1., 0.)
    }

    fn upright(x: f32) -> [f32; 36] {
        pose(x, 0., 0., 1.)
    }

    #[test]
    fn lazy_traffic_matches_full_updates_and_shares_only_the_route() {
        let mut full = Recovery::new(&route(), [0.; 3]);
        let mut lazy = full.clone();
        assert!(Arc::ptr_eq(&full.route, &lazy.route));
        let mut reads = 0;
        for tick in 0..170 {
            let car = if tick < 60 { roof() } else { upright(28.) };
            let others = [if tick < 169 {
                upright(34.)
            } else {
                upright(80.)
            }];
            let traffic = if lazy.needs_traffic(&car) {
                reads += 1;
                &others[..]
            } else {
                &[]
            };
            assert_eq!(lazy.update(&car, traffic), full.update(&car, &others));
            assert_eq!((lazy.remaining, lazy.ticks), (full.remaining, full.ticks));
        }
        assert_eq!(reads, 2);
        assert_eq!(lazy.remaining, 0);
    }

    #[test]
    fn a_temporary_tilt_is_ignored_and_a_sustained_rollover_returns_behind_the_incident() {
        let mut r = Recovery::new(&route(), [-12., 0., -std::f32::consts::FRAC_PI_2]);
        for _ in 0..59 {
            assert_eq!(r.update(&roof(), &[]), None);
        }
        assert_eq!(r.update(&upright(40.), &[]), None);
        for _ in 0..59 {
            assert_eq!(r.update(&roof(), &[]), None);
        }
        assert_eq!(
            r.update(&roof(), &[pose(34., 0., 0., 1.)]),
            Some(RecoveryAction::Return([
                28.,
                0.,
                -std::f32::consts::FRAC_PI_2
            ]))
        );
        assert!(r.just_returned());
        assert_eq!(r.remaining, 108);
    }

    #[test]
    fn placement_skips_occupied_route_points() {
        let mut r = Recovery::new(&route(), [0., 0., 0.]);
        r.hold_ticks = 1;
        let others = [pose(34., 0., 0., 1.), pose(28., 0., 0., 1.)];
        assert_eq!(
            r.update(&roof(), &others),
            Some(RecoveryAction::Return([
                22.,
                0.,
                -std::f32::consts::FRAC_PI_2
            ]))
        );
    }

    #[test]
    fn rescue_holds_protection_then_waits_for_clearance_before_contact() {
        let mut r = Recovery::new(&route(), [0., 0., 0.]);
        for _ in 0..59 {
            assert_eq!(r.update(&roof(), &[]), None);
            assert_eq!(r.remaining, 0);
        }
        assert!(matches!(
            r.update(&roof(), &[]),
            Some(RecoveryAction::Return(_))
        ));
        assert_eq!(r.remaining, 108);
        assert!(r.just_returned());
        let car = upright(4.);
        let mut blink = [false; 2];
        for _ in 0..119 {
            assert_eq!(r.update(&car, &[car]), None);
            blink[r.blink() as usize] = true;
            assert_ne!(r.remaining, 0);
        }
        assert_eq!(blink, [true, true]);
        assert_eq!(r.remaining, 1);
        assert!(!r.blink());
        assert!(!r.just_returned());
        assert_eq!(r.update(&car, &[car]), None);
        assert_eq!(r.remaining, 1);
        assert_eq!(r.update(&car, &[]), Some(RecoveryAction::RestoreContacts));
        assert_eq!(r.remaining, 0);
        assert!(!r.just_returned());
        assert!(!r.blink());
    }

    #[test]
    fn protected_time_counts_down_before_the_gap_check() {
        let mut r = Recovery::new(&route(), [0., 0., 0.]);
        r.hold_ticks = 1;
        r.protection_ticks = 5;
        assert!(matches!(
            r.update(&roof(), &[]),
            Some(RecoveryAction::Return(_))
        ));
        assert_eq!(r.remaining, 5);
        let car = upright(4.);
        for expected in [4, 3, 2, 1] {
            assert_eq!(r.update(&car, &[]), None);
            assert_eq!(r.remaining, expected);
        }
        assert_eq!(r.update(&car, &[]), Some(RecoveryAction::RestoreContacts));
        assert_eq!(r.remaining, 0);
    }

    #[test]
    fn a_five_metre_gap_is_still_occupied() {
        let mut r = Recovery::new(&route(), [0., 0., 0.]);
        r.hold_ticks = 1;
        r.protection_ticks = 1;
        assert!(matches!(
            r.update(&roof(), &[]),
            Some(RecoveryAction::Return(_))
        ));
        let car = upright(10.);
        assert_eq!(r.update(&car, &[upright(15.)]), None);
        assert_eq!(r.remaining, 1);
        assert_eq!(
            r.update(&car, &[upright(15.01)]),
            Some(RecoveryAction::RestoreContacts)
        );
        assert_eq!(r.remaining, 0);
    }

    #[test]
    fn empty_route_returns_the_start_pose() {
        let start = [-12., 4., -std::f32::consts::FRAC_PI_2];
        let mut r = Recovery::new(&[], start);
        r.hold_ticks = 1;
        assert_eq!(r.update(&roof(), &[]), Some(RecoveryAction::Return(start)));
    }

    #[test]
    fn configurable_hold_and_blink_keep_the_same_defaults() {
        let r = Recovery::new(&route(), [0., 0., 0.]);
        assert_eq!(r.protection_ticks, 108);
        assert_eq!(r.upright, 0.35);
        assert_eq!(r.hold_ticks, 60);
        assert_eq!(r.back_min, 6);
        assert_eq!(r.back_max, 40);
        assert_eq!(r.gap, 25.);
        assert_eq!(r.blink_period, 24);
        assert_eq!(r.blink_on, 8);

        let mut r = Recovery::new(&route(), [0., 0., 0.]);
        r.hold_ticks = 3;
        r.blink_period = 4;
        r.blink_on = 2;
        for _ in 0..2 {
            assert_eq!(r.update(&roof(), &[]), None);
        }
        assert!(matches!(
            r.update(&roof(), &[]),
            Some(RecoveryAction::Return(_))
        ));
        r.remaining = 5;
        assert!(r.blink());
        r.remaining = 4;
        assert!(r.blink());
        r.remaining = 3;
        assert!(!r.blink());
        r.remaining = 2;
        assert!(!r.blink());
        r.remaining = 1;
        assert!(!r.blink());
    }
}

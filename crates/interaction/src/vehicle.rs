//! Ground-plane vehicle movement. Hosts supply fixed ticks, clearances and
//! authority. Local +Z is forward and positive yaw turns toward +X.
pub use crate::crew::Crew;
pub mod boarding;
pub mod clearance;
pub mod landing;
pub mod transfer;
pub mod oar;
pub mod effort;
pub mod sculling;
pub mod rowing;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub x: f32,
    pub z: f32,
    pub yaw: f32,
}
#[derive(Clone, Copy, Debug)]
pub struct Drive {
    pub forward: f32,
    pub reverse: f32,
    pub acceleration: f32,
    pub braking: f32,
    pub resistance: f32,
    pub turn_rate: f32,
    pub angular_acceleration: f32,
}
#[derive(Clone, Copy, Debug)]
pub struct Motor {
    pub pose: Pose,
    pub speed: f32,
    pub angular: f32,
}
pub fn difference(to: f32, from: f32) -> f32 {
    let a = to - from;
    a.sin().atan2(a.cos())
}
impl Pose {
    pub fn local(self, side: f32, forward: f32) -> [f32; 2] {
        let (s, c) = self.yaw.sin_cos();
        [
            self.x + side * c + forward * s,
            self.z - side * s + forward * c,
        ]
    }
    pub fn distance(self, to: [f32; 2]) -> f32 {
        (self.x - to[0]).hypot(self.z - to[1])
    }
    pub fn towards(self, to: [f32; 2]) -> f32 {
        (to[0] - self.x).atan2(to[1] - self.z)
    }
    pub fn mix(self, b: Self, k: f32) -> Self {
        Self {
            x: self.x + (b.x - self.x) * k,
            z: self.z + (b.z - self.z) * k,
            yaw: self.yaw + difference(b.yaw, self.yaw) * k,
        }
    }
    /// Bound travel of the furthest point, including the arc swept by a turn.
    pub fn clear_to(
        self,
        next: Self,
        radius: f32,
        resolution: f32,
        mut fits: impl FnMut(Self) -> bool,
    ) -> bool {
        if !(radius >= 0. && resolution > 0.) {
            return false;
        }
        let travel =
            self.distance([next.x, next.z]) + radius * difference(next.yaw, self.yaw).abs();
        if !travel.is_finite() || travel > resolution * 16384. {
            return false;
        }
        let count = (travel / resolution).ceil().max(1.) as usize;
        (1..=count).all(|i| fits(self.mix(next, i as f32 / count as f32)))
    }
}
fn approach(v: f32, target: f32, max: f32) -> f32 {
    v + (target - v).clamp(-max, max)
}
impl Motor {
    pub fn stopped(pose: Pose) -> Self {
        Self {
            pose,
            speed: 0.,
            angular: 0.,
        }
    }
    pub fn steer_to(&self, yaw: f32) -> f32 {
        (difference(yaw, self.pose.yaw) * 2.2 - self.angular * 0.27).clamp(-1., 1.)
    }
    /// Advance a fixed tick. A blocked turn still allows backing away, and a
    /// blocked translation still allows the vehicle to turn out of trouble.
    pub fn tick(
        &mut self,
        profile: Drive,
        dt: f32,
        thrust: f32,
        steer: f32,
        clear: impl FnMut(Pose, Pose) -> bool,
    ) -> bool {
        if !(0. < dt && dt <= 0.1 && thrust.is_finite() && steer.is_finite()) {
            return false;
        }
        let thrust = thrust.clamp(-1., 1.);
        let target = thrust
            * if thrust < 0. {
                profile.reverse
            } else {
                profile.forward
            };
        let rate = if thrust == 0. {
            profile.resistance
        } else if target * self.speed < 0. || self.speed.abs() > target.abs() {
            profile.braking
        } else {
            profile.acceleration
        };
        self.speed = approach(self.speed, target, dt * rate);
        self.angular = approach(
            self.angular,
            steer.clamp(-1., 1.) * profile.turn_rate,
            profile.angular_acceleration * dt,
        );
        self.advance(dt, clear)
    }
    /// Move with externally integrated velocities, preserving both sweeps.
    pub fn advance(&mut self, dt: f32, mut clear: impl FnMut(Pose, Pose) -> bool) -> bool {
        if !(0. < dt && dt <= 0.1 && self.speed.is_finite() && self.angular.is_finite()) {
            return false;
        }
        let mut ok = true;
        if self.angular != 0. {
            let angle = self.pose.yaw + self.angular * dt;
            let next = Pose {
                yaw: difference(angle, 0.),
                ..self.pose
            };
            if clear(self.pose, next) {
                self.pose = next
            } else {
                self.angular = 0.;
                ok = false
            }
        }
        if self.speed != 0. {
            let [x, z] = self.pose.local(0., self.speed * dt);
            let next = Pose { x, z, ..self.pose };
            if clear(self.pose, next) {
                self.pose = next
            } else {
                self.speed = 0.;
                ok = false
            }
        }
        ok
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const START: Pose = Pose {
        x: 0.,
        z: 0.,
        yaw: 0.,
    };
    #[test]
    fn rotation_checks_full_arc_and_shortest_path() {
        let end = Pose {
            yaw: std::f32::consts::FRAC_PI_2,
            ..START
        };
        assert!(!START.clear_to(end, 2., 0.03, |p| {
            let [x, z] = p.local(0., 2.);
            x < 1. || z < 1.
        }));
        assert!(difference(-3.13, 3.13).abs() < 0.03);
    }
    #[test]
    fn brake_coast_and_block() {
        let d = Drive {
            forward: 3.,
            reverse: 1.,
            acceleration: 3.,
            braking: 4.,
            resistance: 2.,
            turn_rate: 2.,
            angular_acceleration: 5.,
        };
        let mut m = Motor::stopped(START);
        for _ in 0..60 {
            m.tick(d, 1. / 60., 1., 0., |_, b| b.z < 1.);
        }
        assert!(m.pose.z < 1. && m.pose.z > 0.98);
        for _ in 0..20 {
            m.tick(d, 1. / 60., -1., 0., |_, _| true);
        }
        assert!(m.speed < 0.);
        for _ in 0..40 {
            m.tick(d, 1. / 60., 0., 0., |_, _| true);
        }
        assert_eq!(m.speed, 0.);
    }
}

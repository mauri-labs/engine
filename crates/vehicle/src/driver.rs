//! Fixed-step arcade control filtering for the four-wheel solver.
use crate::{gearbox::Gearbox, Config, Controls, WHEEL_COUNT};
use engine_time::DT;

/// Handling parameters sampled for the current speed and vehicle.
#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    pub turning_radius: f32,
    pub steering_rate: f32,
    pub drift_amount: f32,
    pub forward_limit: f32,
    pub reverse_limit: f32,
    pub gears: [f32; 6],
    pub drive_gain: f32,
    pub corner_assist: f32,
    pub brake_base: f32,
    pub brake_boost: f32,
}

/// Steering, transmission and brake state belonging to a single driver.
#[derive(Clone, Default)]
pub struct Driver {
    pub steer: f32,
    pub transmission: Gearbox,
    braking: f32,
}

impl Driver {
    /// Convert a pedal and steering sample to wheel controls for one fixed tick.
    /// Supply speed in metres per second and steering radius in metres.
    pub fn controls(
        &mut self,
        tuning: Tuning,
        cfg: &Config,
        speed: f32,
        mut input: Controls,
    ) -> Controls {
        let target = input.steer.clamp(-1., 1.);
        // A quick opposite tap must reach centre before the key is released.
        let time = if self.steer * target < 0. {
            0.1 - 0.05 * tuning.drift_amount
        } else if target == 0. {
            0.1
        } else if self.steer.abs() < 0.5 {
            0.17
        } else {
            0.28
        };
        let delta = DT * tuning.steering_rate / time;
        self.steer += (target - self.steer).clamp(-delta, delta);
        let angle =
            libm::asinf((cfg.wheelbase / tuning.turning_radius).min(libm::sinf(cfg.max_steer)));
        input.steer = self.steer * angle / cfg.max_steer;
        let cap = if input.throttle < 0. {
            tuning.reverse_limit
        } else {
            tuning.forward_limit
        };
        let max_accel = 2. * cfg.max_drive_force / cfg.mass;
        let drive =
            self.transmission
                .drive(speed, tuning.forward_limit, input.throttle, tuning.gears)
                * tuning.drive_gain;
        let reserve = (speed / 9.).min(1.) * self.steer.abs() * tuning.corner_assist;
        input.throttle *=
            (1. - 0.83 * reserve) * drive.min(((cap - speed) / (DT * max_accel)).max(0.));
        self.braking = if input.brake > 0. {
            (self.braking + DT).min(1.)
        } else {
            0.
        };
        input.brake *= (tuning.brake_base + tuning.brake_boost * self.braking)
            / (tuning.brake_base + tuning.brake_boost);
        input
    }
}

/// Target lift-off deceleration, in metres per second squared, interpolated
/// between two absolute speeds in metres per second.
#[derive(Clone, Copy, Debug)]
pub struct CoastBrake {
    pub low_speed: f32,
    pub low_deceleration: f32,
    pub high_speed: f32,
    pub high_deceleration: f32,
}

impl CoastBrake {
    /// Normalized brake that produces the requested lift-off deceleration.
    /// Use the original pedals, before gearbox shifts or speed limiting.
    pub fn brake(self, speed: f32, cfg: &Config, raw: Controls) -> f32 {
        if raw.throttle.abs() > 1.0e-4 || raw.handbrake > 0. {
            return 0.;
        }
        let speed = speed.abs();
        let deceleration = if speed <= self.low_speed {
            self.low_deceleration
        } else {
            let t = ((speed - self.low_speed) / (self.high_speed - self.low_speed)).clamp(0., 1.);
            let blend = t * t * (3. - 2. * t);
            self.low_deceleration + (self.high_deceleration - self.low_deceleration) * blend
        };
        let denom = (WHEEL_COUNT as f32 * cfg.max_brake_force).max(1e-3);
        (cfg.mass * deceleration / denom).clamp(0., 1.)
    }
}

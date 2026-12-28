//! Arcade handbrake and countersteering. Only the tires apply forces.
use crate::{Config, Controls, Drive};
use engine_physics::DynamicBodyState;
use engine_time::DT;
use glam::{Quat, Vec3};

#[derive(Clone, Default)]
pub struct Drift {
    amount: f32,
}

impl Drift {
    pub fn amount(&self) -> f32 {
        self.amount
    }

    /// Modify the steering and brake commands, returning a rear grip multiplier.
    /// Steering, sideslip and yaw rate are all positive towards the driver's right.
    pub fn apply(
        &mut self,
        cfg: &Config,
        input: &mut Controls,
        steer: f32,
        state: &DynamicBodyState,
        raw: Controls,
    ) -> f32 {
        let hand = input.handbrake.clamp(0., 1.);
        if self.amount == 0. && (hand == 0. || steer == 0.) {
            return 1.;
        }
        let inverse = Quat::from_array(state.rotation).inverse();
        let local = inverse * Vec3::from(state.linear_velocity);
        let forward = -local.z;
        let slip = libm::atan2f(-local.x, forward);
        // Retain assistance while a slide unwinds even if the player centres
        // the steering first. Leave parking, reverse and straight braking alone.
        let moving = ((forward - 2.) / 5.).clamp(0., 1.);
        let intent = (steer.abs() * 3.).max(slip.abs() * 14.).min(1.);
        let pull = hand * moving * intent * (1. - input.brake);
        // Let a powered turn carry a slide out of a tap. Always fade to zero
        // so ordinary steering can never start or latch the assist.
        // Use pedal position before gearing and torque cuts at the speed cap.
        let pedal = raw.throttle.clamp(0., 1.) * (1. - raw.brake.clamp(0., 1.));
        let aligned = (raw.steer * slip / 7_f32.to_radians()).clamp(0., 1.);
        let wide = ((slip.abs() - 22_f32.to_radians()) / 11_f32.to_radians()).clamp(0., 1.);
        let hold = pedal * aligned * (1. - wide);
        // Full release takes 0.29 s normally and up to 0.8 s under power.
        let fall = 3.5 - 2.25 * hold;
        self.amount += (pull - self.amount).clamp(-DT * fall, DT * 8.);
        let mix = self.amount * moving;
        if mix <= 0. {
            return 1.;
        }

        // Aim the front wheels closer to the direction of travel as the tail
        // steps out. Opposite lock changes the target through the normal rack.
        let yaw = -(inverse * Vec3::from(state.angular_velocity)).y;
        let angle = if cfg.drive == Drive::Rear { 0.36 } else { 0.30 };
        let held = hand.max(hold * mix * 0.65);
        let target = steer * angle * held * ((forward - 6.) / 9.).clamp(0.25, 1.);
        let desired_yaw = steer + 5. * (target - slip);
        let correction = -slip + 0.135 * (desired_yaw - yaw);
        // Unwind countersteer more slowly than grip during a powered slide.
        let assist = mix * (1. + (1. - mix) * hold);
        input.steer = (input.steer + assist * correction / cfg.max_steer).clamp(-1., 1.);

        // The initial pull breaks traction. Ease the longitudinal brake
        // under power so a rear-driven car can maintain the slide too.
        let throttle = input.throttle.max(0.);
        input.handbrake *= 1. - mix * (0.72 + throttle * 0.26);
        1. - mix * (0.45 + 0.10 * throttle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sliding_state() -> DynamicBodyState {
        DynamicBodyState {
            position: [0.; 3],
            rotation: Quat::IDENTITY.to_array(),
            linear_velocity: [-4.0, 0.0, -16.0],
            angular_velocity: [0.0, 0.8, 0.0],
        }
    }

    fn hold() -> Controls {
        Controls {
            steer: 0.6,
            throttle: 0.8,
            brake: 0.0,
            handbrake: 1.0,
        }
    }

    fn apply_n(drift: &mut Drift, input: Controls, n: usize) -> (f32, Controls) {
        let cfg = Config::default();
        let state = sliding_state();
        let mut last_grip = 1.0;
        let mut last_input = input;
        for _ in 0..n {
            last_input = input;
            last_grip = drift.apply(&cfg, &mut last_input, 0.6, &state, input);
        }
        (last_grip, last_input)
    }

    #[test]
    fn cloned_drift_continues_independently() {
        let mut live = Drift::default();
        apply_n(&mut live, hold(), 20);
        assert!(live.amount() > 0.2);

        let amount_at_fork = live.amount();
        let mut fork = live.clone();
        let mut twin = live.clone();
        assert_eq!(fork.amount(), amount_at_fork);

        let (live_grip, live_cmd) = apply_n(&mut live, hold(), 12);
        let (twin_grip, twin_cmd) = apply_n(&mut twin, hold(), 12);
        assert_eq!(live.amount(), twin.amount());
        assert_eq!(live_grip, twin_grip);
        assert_eq!(live_cmd, twin_cmd);
        assert_eq!(fork.amount(), amount_at_fork);

        let release = Controls {
            steer: 0.0,
            throttle: 0.0,
            brake: 0.4,
            handbrake: 0.0,
        };
        apply_n(&mut fork, release, 12);
        assert!(fork.amount() < live.amount());
        assert_eq!(live.amount(), twin.amount());
    }
}

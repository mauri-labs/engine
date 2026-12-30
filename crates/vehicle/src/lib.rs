//! Four-wheel raycast car built on local [`suspension::wheel_step`].
//!
//! Local frame: forward `-Z`, up `+Y`, right `+X`. Rays start at the suspension
//! anchors and already include tire radius. No world or physics backend.

#![forbid(unsafe_code)]

#[cfg(feature = "physics")]
mod physics;
#[cfg(feature = "physics")]
pub use physics::GroundReplay;
pub mod suspension;
#[cfg(feature = "physics")]
pub mod drift;
#[cfg(feature = "racing")]
pub mod gearbox;
#[cfg(feature = "racing")]
pub mod driver;
#[cfg(feature = "racing")]
pub mod camera;
#[cfg(feature = "racing")]
pub mod drivers;
#[cfg(feature = "racing")]
pub mod pilot;
#[cfg(feature = "racing")]
pub mod laps;
#[cfg(feature = "racing")]
pub mod line;
#[cfg(feature = "racing")]
pub mod recovery;

use glam::{Quat, Vec3};

use suspension::{wheel_step, SuspensionParams, WheelAxes, WheelContact, WheelControls};

const WHEEL_COUNT: usize = 4;

/// Driven wheels for throttle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Drive {
    /// Throttle on the front pair.
    Front,
    /// Throttle on the rear pair.
    #[default]
    Rear,
    /// Throttle on all four wheels, 50/50 front and rear.
    ///
    /// Each wheel uses half the 2WD per-wheel force ceiling and one quarter of
    /// [`Config::max_drive_power`], so aggregate drive matches Front or Rear.
    All,
}

/// Chassis, suspension and tire limits. Distances are metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    /// Body mass, kilograms.
    pub mass: f32,
    /// Left-to-right wheel spacing.
    pub track: f32,
    /// Front-to-rear axle spacing.
    pub wheelbase: f32,
    /// Tire radius.
    pub radius: f32,
    /// Gravitational acceleration used for static spring rate.
    pub gravity: f32,
    /// Ray length at rest from hub to contact, tire included.
    pub rest_length: f32,
    /// Ray length at static ride height.
    pub static_distance: f32,
    /// Peak steer angle, radians.
    pub max_steer: f32,
    /// Steer approach rate, radians per second.
    pub steer_rate: f32,
    /// Remaining rear grip fraction at full handbrake.
    pub handbrake_grip: f32,
    /// Longitudinal speed below which brakes do not reverse the patch.
    pub brake_rest_speed: f32,
    /// Largest integration step accepted by [`Car::step`].
    pub max_dt: f32,
    /// Suspension damping rate.
    pub damping_rate: f32,
    /// Maximum suspension compression beyond rest.
    pub max_compression: f32,
    /// Lateral tire stiffness.
    pub lateral_stiffness: f32,
    /// Coulomb friction coefficient on dry ground.
    pub friction_coefficient: f32,
    /// Peak drive force per driven wheel on Front or Rear.
    /// [`Drive::All`] applies half of this on each of the four wheels.
    pub max_drive_force: f32,
    /// Total mechanical power at the driven wheels (W), split equally.
    /// Front and Rear give each driven wheel half; [`Drive::All`] gives each
    /// wheel a quarter. None keeps the force limit independent of speed.
    pub max_drive_power: Option<f32>,
    /// Rear tire grip relative to the front pair on the same surface.
    pub rear_grip: f32,
    /// Peak brake force per wheel.
    pub max_brake_force: f32,
    /// Anti-roll stiffness, newtons per metre of left-right compression delta.
    pub anti_roll: f32,
    /// Raise static-ground wheel impulses along the hit normal, metres.
    /// Zero keeps each impulse at the contact. Capped at chassis clearance.
    pub force_height: f32,
    /// Driven wheels.
    pub drive: Drive,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mass: 1100.0,
            track: 1.54,
            wheelbase: 2.36,
            radius: 0.32,
            gravity: 9.81,
            rest_length: 0.64,
            static_distance: 0.56,
            max_steer: 0.52,
            steer_rate: 2.4,
            handbrake_grip: 0.32,
            brake_rest_speed: 1e-6,
            max_dt: 0.05,
            damping_rate: 3_000.0,
            max_compression: 0.22,
            lateral_stiffness: 10_500.0,
            friction_coefficient: 1.15,
            max_drive_force: 3_600.0,
            max_drive_power: None,
            rear_grip: 1.,
            max_brake_force: 7_500.0,
            anti_roll: 9_000.0,
            force_height: 0.0,
            drive: Drive::Rear,
        }
    }
}

impl Config {
    /// Generic front-drive preset with the same chassis numbers as [`Self::default`].
    pub fn front_drive() -> Self {
        Self {
            drive: Drive::Front,
            ..Self::default()
        }
    }

    /// Generic all-wheel-drive preset with the same chassis numbers as [`Self::default`].
    pub fn all_drive() -> Self {
        Self {
            drive: Drive::All,
            ..Self::default()
        }
    }

    /// Hub anchors in the car frame: FL, FR, RL, RR.
    pub fn wheel_anchors(&self) -> [Vec3; WHEEL_COUNT] {
        let hx = self.track * 0.5;
        let hz = self.wheelbase * 0.5;
        [
            Vec3::new(-hx, 0.0, -hz),
            Vec3::new(hx, 0.0, -hz),
            Vec3::new(-hx, 0.0, hz),
            Vec3::new(hx, 0.0, hz),
        ]
    }

    /// Reject non-finite or non-physical tunables.
    pub fn validate(&self) -> Result<(), String> {
        require_positive(self.mass, "mass")?;
        require_positive(self.track, "track")?;
        require_positive(self.wheelbase, "wheelbase")?;
        require_positive(self.radius, "radius")?;
        require_positive(self.gravity, "gravity")?;
        require_positive(self.rest_length, "rest_length")?;
        require_positive(self.static_distance, "static_distance")?;
        if self.static_distance >= self.rest_length {
            return Err("static_distance must be < rest_length".into());
        }
        require_non_negative(self.max_steer, "max_steer")?;
        require_non_negative(self.steer_rate, "steer_rate")?;
        if !self.handbrake_grip.is_finite() || !(0.0..=1.0).contains(&self.handbrake_grip) {
            return Err("handbrake_grip must be finite and in [0, 1]".into());
        }
        require_non_negative(self.brake_rest_speed, "brake_rest_speed")?;
        require_positive(self.max_dt, "max_dt")?;
        require_non_negative(self.damping_rate, "damping_rate")?;
        require_non_negative(self.max_compression, "max_compression")?;
        let sag = self.rest_length - self.static_distance;
        if self.radius > self.static_distance
            || self.max_compression < sag
            || self.max_compression > self.rest_length
            || !(self.mass * self.gravity / sag).is_finite()
        {
            return Err("inconsistent wheel radius, ride height or compression travel".into());
        }
        require_non_negative(self.lateral_stiffness, "lateral_stiffness")?;
        require_non_negative(self.friction_coefficient, "friction_coefficient")?;
        require_non_negative(self.max_drive_force, "max_drive_force")?;
        if let Some(power) = self.max_drive_power {
            require_positive(power, "max_drive_power")?;
        }
        require_non_negative(self.rear_grip, "rear_grip")?;
        require_non_negative(self.max_brake_force, "max_brake_force")?;
        require_non_negative(self.anti_roll, "anti_roll")?;
        require_non_negative(self.force_height, "force_height")?;
        Ok(())
    }

    fn driven(&self, wheel: usize) -> bool {
        match self.drive {
            Drive::Front => wheel < 2,
            Drive::Rear => wheel >= 2,
            Drive::All => true,
        }
    }

    /// Per-wheel share of [`Self::max_drive_force`]. All uses half so four wheels
    /// match the 2WD pair total.
    fn drive_force_scale(&self) -> f32 {
        match self.drive {
            Drive::All => 0.5,
            Drive::Front | Drive::Rear => 1.0,
        }
    }

    /// Per-wheel share of [`Self::max_drive_power`]. All uses a quarter so four
    /// wheels match the 2WD pair total.
    fn drive_power_share(&self) -> f32 {
        match self.drive {
            Drive::All => 0.25,
            Drive::Front | Drive::Rear => 0.5,
        }
    }
}

/// Driver input. Steer and throttle are signed and normalized; brakes are positive.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Controls {
    /// `+1` steers right.
    pub steer: f32,
    /// `+1` drives forward, `-1` reverses.
    pub throttle: f32,
    /// Service brake in `[0, 1]`.
    pub brake: f32,
    /// Rear brake in `[0, 1]`; also cuts rear grip.
    pub handbrake: f32,
}

/// Ground sample for one wheel. `distance` is the anchor ray length, tire included.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    pub normal: Vec3,
    /// Patch velocity in world space (m/s).
    pub velocity: Vec3,
    pub distance: f32,
    /// Friction scale, typically near `1`.
    pub grip: f32,
}

/// Per-wheel result after one [`Car::step`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Wheel {
    /// World-space force on the chassis, newtons.
    pub force: Vec3,
    /// Steer angle, radians, positive to the right.
    pub steer: f32,
    /// Accumulated roll angle, radians.
    pub spin: f32,
    pub compression: f32,
    /// Lateral contact speed, m/s.
    pub slip: f32,
    /// Normal load used for grip, newtons.
    pub load: f32,
}

/// Rigid arcade car. Integrate externally from the returned wheel forces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Car {
    /// Validated chassis and tire tunables.
    config: Config,
    steer_angle: f32,
    spin: [f32; WHEEL_COUNT],
    last: [Wheel; WHEEL_COUNT],
}

impl Default for Car {
    fn default() -> Self {
        Self::new(Config::default()).expect("default vehicle config is valid")
    }
}

impl Car {
    /// Build a car from a validated [`Config`].
    pub fn new(config: Config) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            config,
            steer_angle: 0.0,
            spin: [0.0; WHEEL_COUNT],
            last: [Wheel::default(); WHEEL_COUNT],
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Replace tunables that do not change the chassis or wheel geometry.
    ///
    /// The new [`Config`] is validated first. Live wheel spin is kept and
    /// steering is clamped to the new `max_steer`. `static_distance` may change
    /// to retune spring rate. Changing mass, gravity, track, wheelbase, radius
    /// or `rest_length` requires a new chassis and is rejected without mutation.
    pub fn retune(&mut self, config: Config) -> Result<(), String> {
        config.validate()?;
        let current = self.config;
        if config.mass != current.mass
            || config.gravity != current.gravity
            || config.track != current.track
            || config.wheelbase != current.wheelbase
            || config.radius != current.radius
            || config.rest_length != current.rest_length
        {
            return Err(
                "retune cannot change mass, gravity, track, wheelbase, radius or rest_length"
                    .into(),
            );
        }
        self.config = config;
        self.steer_angle = self.steer_angle.clamp(-config.max_steer, config.max_steer);
        Ok(())
    }

    /// Advance steer, suspension, tires and wheel spin. `hits` order is FL, FR, RL, RR.
    pub fn step(
        &mut self,
        dt: f32,
        rotation: Quat,
        input: Controls,
        hits: [Option<Contact>; WHEEL_COUNT],
    ) -> [Wheel; WHEEL_COUNT] {
        if !dt.is_finite() || dt <= 0.0 || !rotation.is_finite() || rotation.length_squared() < 1e-8
        {
            return self.last;
        }
        let dt = dt.min(self.config.max_dt);
        let input = sanitize_controls(input);
        self.steer_angle = approach(
            self.steer_angle,
            input.steer * self.config.max_steer,
            self.config.steer_rate * dt,
        );

        let rotation = rotation.normalize();
        let mut normals = [Vec3::ZERO; WHEEL_COUNT];
        let mut friction = [0.; WHEEL_COUNT];

        let mut compression = [0.0f32; WHEEL_COUNT];
        let mut grounded = [false; WHEEL_COUNT];
        let mut wheels = [Wheel::default(); WHEEL_COUNT];

        for i in 0..WHEEL_COUNT {
            let steer = if i < 2 { self.steer_angle } else { 0.0 };
            wheels[i].steer = steer;
            wheels[i].spin = self.spin[i];

            let Some(contact) = hits[i] else {
                continue;
            };
            if !contact_ok(contact) {
                continue;
            }

            let rear = i >= 2;
            let grip = contact_grip(self.config, contact.grip, rear, input.handbrake);
            let mut params = suspension_params(self.config, grip);
            let forward = wheel_forward(rotation, steer);
            let axes = WheelAxes {
                suspension_dir: (-contact.normal.normalize()).to_array(),
                forward: forward.to_array(),
            };
            let wheel_contact = WheelContact {
                ground_normal: contact.normal.normalize_or_zero().to_array(),
                ray_distance: contact.distance,
                relative_velocity: contact.velocity.to_array(),
            };
            // Brakes are applied below so a stationary patch cannot chatter.
            let driven = self.config.driven(i);
            if driven {
                params.max_drive_force *= self.config.drive_force_scale();
            }
            if let (true, Some(power)) = (driven, self.config.max_drive_power) {
                // Mechanical power P = F v. At launch the force limit alone applies.
                let (tangent, _) = tangent_basis(contact.normal.normalize(), forward);
                let speed = contact.velocity.dot(tangent).abs();
                if speed > 0. {
                    params.max_drive_force = params
                        .max_drive_force
                        .min(self.config.drive_power_share() * power / speed);
                }
            }
            let controls = WheelControls {
                throttle: if driven {
                    let handbrake_cut = if rear { 1.0 - input.handbrake } else { 1.0 };
                    input.throttle * handbrake_cut * (1.0 - input.brake)
                } else {
                    0.0
                },
                brake: 0.0,
            };

            let Ok(step) = wheel_step(&params, axes, wheel_contact, controls) else {
                continue;
            };

            grounded[i] = step.grounded;
            compression[i] = step.compression;
            wheels[i].compression = step.compression;
            wheels[i].slip = step.lateral_slip;
            wheels[i].load = step.normal_load;
            wheels[i].force = Vec3::from_array(step.force);

            if step.grounded {
                let normal = contact.normal.normalize_or_zero();
                normals[i] = normal;
                friction[i] = params.friction_coefficient;
                let axes = tangent_basis(normal, forward);
                let brake = if rear {
                    input.brake.max(input.handbrake)
                } else {
                    input.brake
                };
                let v_long = contact.velocity.dot(axes.0);
                wheels[i].force = apply_brake(
                    &self.config,
                    &wheels[i],
                    axes,
                    v_long,
                    brake,
                    params.friction_coefficient,
                    dt,
                );
                let rolling = if rear { 1.0 - input.handbrake } else { 1.0 };
                self.spin[i] += rolling * (v_long / self.config.radius) * dt;
            }
            wheels[i].spin = self.spin[i];
        }

        apply_anti_roll(
            self.config,
            &mut wheels,
            &compression,
            &grounded,
            &normals,
            &friction,
        );

        self.last = wheels;
        wheels
    }
}

fn suspension_params(config: Config, grip: f32) -> SuspensionParams {
    let static_compression = config.rest_length - config.static_distance;
    let corner_weight = config.mass * config.gravity / WHEEL_COUNT as f32;
    SuspensionParams {
        spring_rate: corner_weight / static_compression,
        damping_rate: config.damping_rate,
        rest_length: config.rest_length,
        max_compression: config.max_compression,
        lateral_stiffness: config.lateral_stiffness,
        friction_coefficient: config.friction_coefficient * grip,
        max_drive_force: config.max_drive_force,
        max_brake_force: config.max_brake_force,
    }
}

fn wheel_forward(rotation: Quat, steer: f32) -> Vec3 {
    let (sin, cos) = libm::sincosf(steer);
    let local = Vec3::new(sin, 0.0, -cos);
    (rotation * local).normalize_or_zero()
}

fn tangent_basis(normal: Vec3, forward_hint: Vec3) -> (Vec3, Vec3) {
    let mut forward = forward_hint - normal * forward_hint.dot(normal);
    if forward.length_squared() < 1.0e-8 {
        forward = normal.cross(Vec3::X);
        if forward.length_squared() < 1.0e-8 {
            forward = normal.cross(Vec3::Z);
        }
    }
    let forward = forward.normalize_or_zero();
    let right = forward.cross(normal).normalize_or_zero();
    (forward, right)
}

fn apply_brake(
    config: &Config,
    wheel: &Wheel,
    (forward, right): (Vec3, Vec3),
    v_long: f32,
    brake: f32,
    friction: f32,
    dt: f32,
) -> Vec3 {
    let force = wheel.force;
    let load = wheel.load;
    if brake <= 0.0 || load <= 0.0 {
        return force;
    }
    let mut long = force.dot(forward);
    let mut lat = force.dot(right);
    let suspension = force - forward * long - right * lat;

    if v_long.abs() > config.brake_rest_speed {
        let corner_mass = config.mass / WHEEL_COUNT as f32;
        let stop_force = corner_mass * v_long.abs() / dt;
        let mag = (config.max_brake_force * brake)
            .min(stop_force)
            .min(friction * load);
        long -= v_long.signum() * mag;
    }

    let limit = (friction * load).max(0.0);
    let tangent = (long * long + lat * lat).sqrt();
    if tangent > limit && tangent > 1.0e-6 {
        let scale = limit / tangent;
        long *= scale;
        lat *= scale;
    }
    suspension + forward * long + right * lat
}

fn apply_anti_roll(
    config: Config,
    wheels: &mut [Wheel; WHEEL_COUNT],
    compression: &[f32; WHEEL_COUNT],
    grounded: &[bool; WHEEL_COUNT],
    normals: &[Vec3; WHEEL_COUNT],
    friction: &[f32; WHEEL_COUNT],
) {
    for &(left, right) in &[(0usize, 1usize), (2, 3)] {
        if !grounded[left] || !grounded[right] {
            continue;
        }
        let delta = compression[left] - compression[right];
        let transfer = (config.anti_roll * delta).clamp(-wheels[left].load, wheels[right].load);
        // Unloading a tire must reduce its available traction in the same tick.
        for (i, change) in [(left, transfer), (right, -transfer)] {
            let wheel = &mut wheels[i];
            let tangent = wheel.force - normals[i] * wheel.load;
            wheel.load = (wheel.load + change).max(0.0);
            wheel.force =
                normals[i] * wheel.load + tangent.clamp_length_max(wheel.load * friction[i]);
        }
    }
}

fn contact_grip(config: Config, grip: f32, rear: bool, handbrake: f32) -> f32 {
    let grip = if grip.is_finite() {
        grip.clamp(0.0, 2.0)
    } else {
        0.0
    };
    if rear {
        grip * config.rear_grip * (1.0 - (1.0 - config.handbrake_grip) * handbrake)
    } else {
        grip
    }
}

fn contact_ok(contact: Contact) -> bool {
    contact.distance.is_finite()
        && contact.grip.is_finite()
        && contact.normal.is_finite()
        && contact.velocity.is_finite()
        && contact.normal.length_squared() > 1.0e-8
}

fn sanitize_controls(input: Controls) -> Controls {
    Controls {
        steer: finite_clamp(input.steer, -1.0, 1.0),
        throttle: finite_clamp(input.throttle, -1.0, 1.0),
        brake: finite_clamp(input.brake, 0.0, 1.0),
        handbrake: finite_clamp(input.handbrake, 0.0, 1.0),
    }
}

fn finite_clamp(value: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        0.0
    }
}

fn approach(current: f32, target: f32, max_delta: f32) -> f32 {
    current + (target - current).clamp(-max_delta, max_delta)
}

fn require_positive(value: f32, label: &str) -> Result<(), String> {
    if value.is_finite() && value > 0.0 {
        Ok(())
    } else {
        Err(format!("{label} must be finite and > 0"))
    }
}

fn require_non_negative(value: f32, label: &str) -> Result<(), String> {
    if value.is_finite() && value >= 0.0 {
        Ok(())
    } else {
        Err(format!("{label} must be finite and >= 0"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(distance: f32, velocity: Vec3) -> Contact {
        Contact {
            normal: Vec3::Y,
            velocity,
            distance,
            grip: 1.0,
        }
    }

    fn grounded_hits(distance: f32, velocity: Vec3) -> [Option<Contact>; 4] {
        [Some(flat(distance, velocity)); 4]
    }

    fn copy_clone<T: Copy + Clone>(value: T) -> T {
        value
    }

    #[test]
    fn structs_are_copy_or_clone() {
        let controls = copy_clone(Controls::default());
        let config = copy_clone(Config::default());
        let contact = copy_clone(flat(config.static_distance, Vec3::ZERO));
        let wheel = copy_clone(Wheel::default());
        let car = copy_clone(Car::default());
        assert_eq!(controls.steer, 0.0);
        assert_eq!(contact.distance, config.static_distance);
        assert_eq!(wheel.load, 0.0);
        assert_eq!(car.steer_angle, 0.0);
        assert_eq!(car.config.mass, 1100.0);
    }

    #[test]
    fn default_config_matches_rear_drive_tuning() {
        let config = Config::default();
        config.validate().unwrap();
        assert_eq!(config.drive, Drive::Rear);
        assert_eq!(config.mass, 1100.0);
        assert_eq!(config.rest_length, 0.64);
        assert_eq!(config.radius, 0.32);
        assert_eq!(config.static_distance, 0.56);
        assert_eq!(config.force_height, 0.0);
        let anchors = config.wheel_anchors();
        assert_eq!(anchors[0], Vec3::new(-0.77, 0.0, -1.18));
        assert_eq!(anchors[3], Vec3::new(0.77, 0.0, 1.18));
        assert_eq!(Car::default().config, config);
        assert_eq!(Car::new(config).unwrap().config, config);
    }

    #[test]
    fn rejects_invalid_config() {
        let base = Config::default();
        for invalid in [
            Config { mass: 0., ..base },
            Config {
                static_distance: base.rest_length,
                ..base
            },
            Config {
                radius: f32::NAN,
                ..base
            },
            Config {
                force_height: -0.01,
                ..base
            },
            Config {
                force_height: f32::NAN,
                ..base
            },
            Config {
                force_height: f32::INFINITY,
                ..base
            },
        ] {
            assert!(Car::new(invalid).is_err());
        }
        assert!(Config::front_drive().validate().is_ok());
        assert!(Config::all_drive().validate().is_ok());
        assert!(Config {
            max_compression: 0.01,
            ..Config::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn airborne_wheels_make_no_force() {
        let mut car = Car::default();
        let wheels = car.step(1.0 / 60.0, Quat::IDENTITY, Controls::default(), [None; 4]);
        for wheel in wheels {
            assert_eq!(wheel.force, Vec3::ZERO);
            assert_eq!(wheel.load, 0.0);
            assert_eq!(wheel.compression, 0.0);
        }
    }

    #[test]
    fn unloaded_tire_respects_grip_after_anti_roll() {
        let config = Config::default();
        let mut hits = grounded_hits(config.static_distance, Vec3::new(4., 0., -5.));
        hits[0].as_mut().unwrap().distance -= 0.06;
        let wheels = Car::default().step(1. / 60., Quat::IDENTITY, Controls::default(), hits);
        let right = wheels[1];
        assert!(right.load < config.mass * config.gravity / 4. - 500.);
        assert!(right.force.x.abs() <= right.load * config.friction_coefficient + 0.01);
        assert!((right.force.y - right.load).abs() < 0.01);
    }

    #[test]
    fn static_load_supports_the_body() {
        let mut car = Car::default();
        let config = car.config;
        let wheels = car.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            Controls::default(),
            grounded_hits(config.static_distance, Vec3::ZERO),
        );
        let mut lift = 0.0;
        for wheel in wheels {
            assert!(
                (wheel.compression - (config.rest_length - config.static_distance)).abs() < 1.0e-4
            );
            assert!(wheel.force.y > 0.0);
            assert!(wheel.load > 0.0);
            lift += wheel.force.y;
        }
        let weight = config.mass * config.gravity;
        assert!((lift - weight).abs() < weight * 0.08);
    }

    #[test]
    fn rear_drive_pushes_forward() {
        let mut car = Car::default();
        let input = Controls {
            throttle: 1.0,
            ..Controls::default()
        };
        let wheels = car.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            input,
            grounded_hits(car.config.static_distance, Vec3::ZERO),
        );
        assert!(wheels[0].force.z.abs() < 1.0);
        assert!(wheels[1].force.z.abs() < 1.0);
        assert!(wheels[2].force.z < -100.0);
        assert!(wheels[3].force.z < -100.0);
    }

    #[test]
    fn front_drive_pulls_forward() {
        let mut car = Car::new(Config::front_drive()).unwrap();
        let input = Controls {
            throttle: 1.0,
            ..Controls::default()
        };
        let wheels = car.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            input,
            grounded_hits(car.config.static_distance, Vec3::ZERO),
        );
        assert!(wheels[0].force.z < -100.0);
        assert!(wheels[1].force.z < -100.0);
        assert!(wheels[2].force.z.abs() < 1.0);
        assert!(wheels[3].force.z.abs() < 1.0);
    }

    #[test]
    fn all_drive_pushes_all_four_forward() {
        let mut car = Car::new(Config::all_drive()).unwrap();
        let input = Controls {
            throttle: 1.0,
            ..Controls::default()
        };
        let wheels = car.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            input,
            grounded_hits(car.config.static_distance, Vec3::ZERO),
        );
        for wheel in wheels {
            assert!(wheel.force.z < -50.0);
        }
        let front = wheels[0].force.z + wheels[1].force.z;
        let rear = wheels[2].force.z + wheels[3].force.z;
        assert!((front - rear).abs() < 1.0);
    }

    #[test]
    fn stationary_patch_makes_no_planar_force() {
        let mut car = Car::default();
        let wheels = car.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            Controls::default(),
            grounded_hits(car.config.static_distance, Vec3::ZERO),
        );
        for wheel in wheels {
            let planar = Vec3::new(wheel.force.x, 0.0, wheel.force.z).length();
            assert!(planar < 1.0);
            assert_eq!(wheel.spin, 0.0);
        }
    }

    #[test]
    fn steer_smooths_toward_the_right() {
        let mut car = Car::default();
        let max_steer = car.config.max_steer;
        let input = Controls {
            steer: 1.0,
            ..Controls::default()
        };
        let first = car.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            input,
            grounded_hits(car.config.static_distance, Vec3::ZERO),
        );
        assert!(first[0].steer > 0.0);
        assert!(first[0].steer < max_steer);
        assert_eq!(first[2].steer, 0.0);
        let mut last = first[0].steer;
        for _ in 0..30 {
            let wheels = car.step(
                1.0 / 60.0,
                Quat::IDENTITY,
                input,
                grounded_hits(car.config.static_distance, Vec3::ZERO),
            );
            assert!(wheels[0].steer >= last);
            last = wheels[0].steer;
        }
        assert!((last - max_steer).abs() < 1.0e-3);
        assert!(wheel_forward(Quat::IDENTITY, last).x > 0.0);
    }

    #[test]
    fn brake_at_rest_stays_quiet() {
        let mut car = Car::default();
        let input = Controls {
            brake: 1.0,
            handbrake: 1.0,
            ..Controls::default()
        };
        let wheels = car.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            input,
            grounded_hits(car.config.static_distance, Vec3::ZERO),
        );
        for wheel in wheels {
            let planar = Vec3::new(wheel.force.x, 0.0, wheel.force.z).length();
            assert!(planar < 1.0);
        }
    }

    #[test]
    fn brake_impulse_does_not_reverse_slow_creep() {
        let mut car = Car::default();
        let config = car.config;
        let dt = 1.0 / 60.0;
        let speed = 0.2;
        let input = Controls {
            brake: 1.0,
            ..Controls::default()
        };
        let wheels = car.step(
            dt,
            Quat::IDENTITY,
            input,
            grounded_hits(config.static_distance, Vec3::new(0.0, 0.0, -speed)),
        );
        let corner_mass = config.mass / 4.0;
        for wheel in wheels {
            // Forward motion is -Z, so a stopping force is +Z and stays within the impulse cap.
            assert!(wheel.force.z > 0.0);
            assert!(wheel.force.z <= corner_mass * speed / dt + 1.0);
        }
    }

    #[test]
    fn handbrake_cuts_rear_lateral_grip() {
        let velocity = Vec3::new(4.0, 0.0, -6.0);
        let mut free = Car::default();
        let mut locked = Car::default();
        let open = free.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            Controls::default(),
            grounded_hits(free.config.static_distance, velocity),
        );
        let held = locked.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            Controls {
                handbrake: 1.0,
                ..Controls::default()
            },
            grounded_hits(locked.config.static_distance, velocity),
        );
        let rear_open = open[2].force.x.abs() + open[3].force.x.abs();
        let rear_held = held[2].force.x.abs() + held[3].force.x.abs();
        let front_open = open[0].force.x.abs() + open[1].force.x.abs();
        let front_held = held[0].force.x.abs() + held[1].force.x.abs();
        assert!(rear_held < rear_open * 0.75);
        assert!((front_held - front_open).abs() < front_open * 0.2 + 1.0);
        assert!(open[2].slip.abs() > 1.0);
    }

    #[test]
    fn spin_accumulates_when_rolling() {
        let mut car = Car::default();
        let radius = car.config.radius;
        let wheels = car.step(
            0.05,
            Quat::IDENTITY,
            Controls::default(),
            grounded_hits(car.config.static_distance, Vec3::new(0.0, 0.0, -radius)),
        );
        for wheel in wheels {
            assert!((wheel.spin - 0.05).abs() < 1.0e-4);
        }
    }

    #[test]
    fn longer_ray_than_rest_unloads_the_wheel() {
        let mut car = Car::default();
        let wheels = car.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            Controls::default(),
            grounded_hits(car.config.rest_length + 0.05, Vec3::ZERO),
        );
        for wheel in wheels {
            assert_eq!(wheel.force, Vec3::ZERO);
            assert_eq!(wheel.load, 0.0);
        }
    }

    fn drive_and_steer_until_live(car: &mut Car) {
        let config = car.config;
        let input = Controls {
            steer: 1.0,
            ..Controls::default()
        };
        for _ in 0..40 {
            car.step(
                1.0 / 60.0,
                Quat::IDENTITY,
                input,
                grounded_hits(config.static_distance, Vec3::new(0.0, 0.0, -config.radius)),
            );
        }
    }

    #[test]
    fn driven_axle_respects_force_at_launch_and_power_at_speed() {
        for preset in [Config::default(), Config::front_drive()] {
            let mut car = Car::new(Config {
                max_drive_power: Some(60_000.),
                max_drive_force: 2000.,
                ..preset
            })
            .unwrap();
            for (speed, expected) in [(0., 4000.), (30., 2000.), (-30., 2000.)] {
                let wheels = car.step(
                    1. / 60.,
                    Quat::IDENTITY,
                    Controls {
                        throttle: 1.,
                        ..Default::default()
                    },
                    grounded_hits(preset.static_distance, Vec3::NEG_Z * speed),
                );
                let total: f32 = wheels.iter().map(|w| -w.force.z).sum();
                assert!((total - expected).abs() < 0.1);
            }
        }
    }

    #[test]
    fn all_drive_matches_two_wheel_torque_and_power() {
        let two_wheel = Config {
            max_drive_power: None,
            max_drive_force: 2000.,
            ..Config::default()
        };
        let all = Config {
            drive: Drive::All,
            ..two_wheel
        };
        let hits = grounded_hits(two_wheel.static_distance, Vec3::ZERO);
        let input = Controls {
            throttle: 1.,
            ..Default::default()
        };
        let rear = Car::new(two_wheel)
            .unwrap()
            .step(1. / 60., Quat::IDENTITY, input, hits);
        let awd = Car::new(all)
            .unwrap()
            .step(1. / 60., Quat::IDENTITY, input, hits);
        let rear_total: f32 = rear.iter().map(|w| -w.force.z).sum();
        let awd_total: f32 = awd.iter().map(|w| -w.force.z).sum();
        assert!((rear_total - 4000.).abs() < 0.1);
        assert!((awd_total - rear_total).abs() < 0.1);
        for wheel in awd {
            assert!((-wheel.force.z - 1000.).abs() < 0.1);
        }
        for i in 2..4 {
            assert!((-awd[i].force.z - 0.5 * -rear[i].force.z).abs() < 0.1);
        }

        let two_wheel = Config {
            max_drive_power: Some(60_000.),
            ..two_wheel
        };
        let all = Config {
            max_drive_power: Some(60_000.),
            ..all
        };
        for speed in [30., -30.] {
            let hits = grounded_hits(two_wheel.static_distance, Vec3::NEG_Z * speed);
            let rear = Car::new(two_wheel)
                .unwrap()
                .step(1. / 60., Quat::IDENTITY, input, hits);
            let awd = Car::new(all)
                .unwrap()
                .step(1. / 60., Quat::IDENTITY, input, hits);
            let rear_total: f32 = rear.iter().map(|w| -w.force.z).sum();
            let awd_total: f32 = awd.iter().map(|w| -w.force.z).sum();
            assert!((rear_total - 2000.).abs() < 0.1);
            assert!((awd_total - rear_total).abs() < 0.1);
            for wheel in awd {
                assert!((-wheel.force.z - 500.).abs() < 0.1);
            }
            for i in 2..4 {
                assert!((-awd[i].force.z - 0.5 * -rear[i].force.z).abs() < 0.1);
            }
        }
    }

    #[test]
    fn all_drive_handbrake_cuts_rear_throttle_and_grip() {
        let velocity = Vec3::new(4.0, 0.0, -6.0);
        let mut free = Car::new(Config::all_drive()).unwrap();
        let mut locked = Car::new(Config::all_drive()).unwrap();
        let open = free.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            Controls::default(),
            grounded_hits(free.config.static_distance, velocity),
        );
        let held = locked.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            Controls {
                handbrake: 1.0,
                ..Controls::default()
            },
            grounded_hits(locked.config.static_distance, velocity),
        );
        let rear_open = open[2].force.x.abs() + open[3].force.x.abs();
        let rear_held = held[2].force.x.abs() + held[3].force.x.abs();
        let front_open = open[0].force.x.abs() + open[1].force.x.abs();
        let front_held = held[0].force.x.abs() + held[1].force.x.abs();
        assert!(rear_held < rear_open * 0.75);
        assert!((front_held - front_open).abs() < front_open * 0.2 + 1.0);

        let mut car = Car::new(Config {
            max_drive_force: 2000.,
            ..Config::all_drive()
        })
        .unwrap();
        let wheels = car.step(
            1.0 / 60.0,
            Quat::IDENTITY,
            Controls {
                throttle: 1.0,
                handbrake: 1.0,
                ..Controls::default()
            },
            grounded_hits(car.config.static_distance, Vec3::ZERO),
        );
        assert!(wheels[0].force.z < -50.0);
        assert!(wheels[1].force.z < -50.0);
        assert!(wheels[2].force.z.abs() < 1.0);
        assert!(wheels[3].force.z.abs() < 1.0);
    }

    #[test]
    fn rear_grip_adjustment_only_changes_the_rear_axle() {
        let mut car = Car::default();
        let config = *car.config();
        let hits = grounded_hits(config.static_distance, Vec3::X * 6.);
        let before = car.step(1. / 60., Quat::IDENTITY, Controls::default(), hits);
        car.retune(Config {
            rear_grip: 0.75,
            ..config
        })
        .unwrap();
        let after = car.step(1. / 60., Quat::IDENTITY, Controls::default(), hits);
        assert_eq!(before[0].force, after[0].force);
        assert!((after[2].force.x - before[2].force.x * 0.75).abs() < 0.01);
    }

    #[test]
    fn retune_preserves_spin_and_clamps_steer() {
        let mut car = Car::default();
        drive_and_steer_until_live(&mut car);
        let spin = car.spin;
        let steer = car.steer_angle;
        assert!(spin.iter().all(|&value| value > 0.0));
        assert!(steer > 0.1);

        let tighter = Config {
            max_steer: steer * 0.5,
            max_drive_force: car.config.max_drive_force * 0.5,
            ..car.config
        };
        car.retune(tighter).unwrap();
        assert_eq!(car.spin, spin);
        assert!((car.steer_angle - tighter.max_steer).abs() < 1.0e-6);
        assert_eq!(car.config, tighter);
    }

    #[test]
    fn retune_changes_next_step_force() {
        let mut car = Car::default();
        let config = car.config;
        let hits = grounded_hits(config.static_distance, Vec3::ZERO);
        let before = car.step(1.0 / 60.0, Quat::IDENTITY, Controls::default(), hits);
        let lift_before: f32 = before.iter().map(|wheel| wheel.force.y).sum();

        car.retune(Config {
            static_distance: config.static_distance - 0.02,
            ..config
        })
        .unwrap();

        let after = car.step(1.0 / 60.0, Quat::IDENTITY, Controls::default(), hits);
        let lift_after: f32 = after.iter().map(|wheel| wheel.force.y).sum();
        assert!(lift_after < lift_before * 0.9);
        assert!((lift_after - lift_before).abs() > 100.0);
    }

    #[test]
    fn retune_invalid_rolls_back() {
        let mut car = Car::default();
        drive_and_steer_until_live(&mut car);
        let snapshot = car;

        for invalid in [
            Config {
                max_drive_power: Some(f32::NAN),
                ..snapshot.config
            },
            Config {
                rear_grip: -0.1,
                ..snapshot.config
            },
            Config {
                mass: snapshot.config.mass + 50.0,
                ..snapshot.config
            },
            Config {
                gravity: snapshot.config.gravity + 0.1,
                ..snapshot.config
            },
            Config {
                track: snapshot.config.track + 0.05,
                ..snapshot.config
            },
            Config {
                wheelbase: snapshot.config.wheelbase + 0.05,
                ..snapshot.config
            },
            Config {
                radius: snapshot.config.radius + 0.01,
                ..snapshot.config
            },
            Config {
                rest_length: snapshot.config.rest_length + 0.02,
                static_distance: snapshot.config.static_distance,
                ..snapshot.config
            },
            Config {
                mass: 0.0,
                ..snapshot.config
            },
        ] {
            assert!(car.retune(invalid).is_err());
            assert_eq!(car, snapshot);
        }
    }
}

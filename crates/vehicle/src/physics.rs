use super::{Car, Contact, Controls, Wheel, WHEEL_COUNT};
use engine_physics::{FixedScene, Physics, RayFilter, DT};
use glam::{Quat, Vec3};

/// One bounded replay record. Use one per retained vehicle/tick. The grip
/// callback still runs in wheel order on hits (e.g. oil or material effects).
#[derive(Debug, Clone, Default)]
pub struct GroundReplay {
    entry: Option<GroundEntry>,
    /// Reused four-ray batches.
    pub ray_hits: u64,
    /// Reused wheel solves.
    pub force_hits: u64,
}

impl GroundReplay {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Clone)]
struct GroundEntry {
    scene: FixedScene,
    rays: [u32; 11],
    hits: [Option<(f32, [f32; 3])>; WHEEL_COUNT],
    forces: ForceKey,
    wheels: [Wheel; WHEEL_COUNT],
}

#[derive(Debug, Clone, PartialEq)]
struct ForceKey {
    drive: super::Drive,
    power: Option<u32>,
    tuning: [u32; 18],
    motion: [u32; 6],
    controls: [u32; 4],
    steering: u32,
    spin: [u32; WHEEL_COUNT],
    grip: [u32; WHEEL_COUNT],
}

impl Car {
    /// Exact replay for immutable ground. For moving layers or ambiguous
    /// intersections, use the normal solver. Pose, geometry and mask identify
    /// rays. Forces additionally require identical motion, controls, tire
    /// state, tuning and freshly sampled grip. All floats compare by bits.
    pub fn apply_on_static_ground_cached(
        &mut self,
        world: &mut Physics,
        chassis: &str,
        mask: u32,
        controls: Controls,
        mut grip: impl FnMut(usize, Vec3) -> f32,
        cache: &mut GroundReplay,
    ) -> Result<[Wheel; WHEEL_COUNT], String> {
        let Some(scene) = world.fixed_scene(mask) else {
            cache.entry = None;
            return self.apply_on_static_ground(world, chassis, mask, controls, grip);
        };
        let c = self.config;
        if c.max_dt < DT {
            return Err("vehicle max_dt is smaller than the physics step".into());
        }
        let state = world.dynamic_body_state(chassis)?;
        let rotation = Quat::from_array(state.rotation);
        if !rotation.is_finite() || rotation.length_squared() < 1e-8 {
            return self.apply_on_static_ground(world, chassis, mask, controls, grip);
        }
        let pos = Vec3::from(state.position);
        let velocity = Vec3::from(state.linear_velocity);
        let omega = Vec3::from(state.angular_velocity);
        let down = rotation * Vec3::NEG_Y;
        let anchors = c.wheel_anchors().map(|anchor| rotation * anchor);
        let [x, y, z] = state.position.map(f32::to_bits);
        let [i, j, k, w] = state.rotation.map(f32::to_bits);
        let rays = [
            x,
            y,
            z,
            i,
            j,
            k,
            w,
            mask,
            c.track.to_bits(),
            c.wheelbase.to_bits(),
            c.rest_length.to_bits(),
        ];
        let matched = cache
            .entry
            .as_ref()
            .is_some_and(|old| old.scene == *scene && old.rays == rays);
        let hits = if matched {
            cache.ray_hits += 1;
            cache.entry.as_ref().unwrap().hits
        } else {
            let mut hits = [None; WHEEL_COUNT];
            for i in 0..WHEEL_COUNT {
                let Some(hit) = world.unique_fixed_ray(
                    (pos + anchors[i]).into(),
                    down.into(),
                    c.rest_length,
                    mask,
                ) else {
                    cache.entry = None;
                    return self.apply_on_static_ground(world, chassis, mask, controls, grip);
                };
                hits[i] = hit;
            }
            hits
        };
        let mut points = [Vec3::ZERO; WHEEL_COUNT];
        let contacts = std::array::from_fn(|i| {
            let (distance, normal) = hits[i]?;
            let offset = anchors[i] + down * distance;
            points[i] = pos + offset;
            Some(Contact {
                normal: normal.into(),
                velocity: velocity + omega.cross(offset),
                distance,
                grip: grip(i, points[i]),
            })
        });
        let key = ForceKey {
            drive: c.drive,
            power: c.max_drive_power.map(f32::to_bits),
            tuning: [
                c.mass,
                c.radius,
                c.gravity,
                c.static_distance,
                c.max_steer,
                c.steer_rate,
                c.handbrake_grip,
                c.brake_rest_speed,
                c.max_dt,
                c.damping_rate,
                c.max_compression,
                c.lateral_stiffness,
                c.friction_coefficient,
                c.max_drive_force,
                c.rear_grip,
                c.max_brake_force,
                c.anti_roll,
                c.force_height,
            ]
            .map(f32::to_bits),
            motion: [
                velocity.x, velocity.y, velocity.z, omega.x, omega.y, omega.z,
            ]
            .map(f32::to_bits),
            controls: [
                controls.steer,
                controls.throttle,
                controls.brake,
                controls.handbrake,
            ]
            .map(f32::to_bits),
            steering: self.steer_angle.to_bits(),
            spin: self.spin.map(f32::to_bits),
            grip: contacts.map(|hit| hit.map_or(0, |h| h.grip.to_bits())),
        };
        let wheels = if let Some(entry) = cache
            .entry
            .as_ref()
            .filter(|entry| matched && entry.forces == key)
        {
            cache.force_hits += 1;
            self.steer_angle = entry.wheels[0].steer;
            self.spin = entry.wheels.map(|wheel| wheel.spin);
            self.last = entry.wheels;
            self.last
        } else {
            let wheels = self.step(DT, rotation, controls, contacts);
            cache.entry = Some(GroundEntry {
                scene: world.fixed_scene(mask).unwrap().clone(),
                rays,
                hits,
                forces: key,
                wheels,
            });
            wheels
        };
        self.apply_wheels(world, chassis, pos, contacts, points, wheels)
    }

    /// Sample fixed surfaces and apply wheel impulses to a centred dynamic chassis.
    ///
    /// The caller supplies a layer mask for stationary ground and a tire grip
    /// multiplier at each hit (wheel index, world point). Set body mass to
    /// config.mass. Call once per vehicle, then step the world exactly once.
    /// `force_height` raises each impulse along the unit hit normal from the
    /// actual contact, capped at the positive normal distance to the chassis
    /// centre. Queried points, velocities and wheel forces stay at the hit.
    pub fn apply_on_static_ground(
        &mut self,
        world: &mut Physics,
        chassis: &str,
        mask: u32,
        controls: Controls,
        mut grip: impl FnMut(usize, Vec3) -> f32,
    ) -> Result<[Wheel; WHEEL_COUNT], String> {
        if self.config.max_dt < DT {
            return Err("vehicle max_dt is smaller than the physics step".into());
        }
        let state = world.dynamic_body_state(chassis)?;
        let rotation = Quat::from_array(state.rotation);
        let pos = Vec3::from(state.position);
        let velocity = Vec3::from(state.linear_velocity);
        let omega = Vec3::from(state.angular_velocity);
        let down = rotation * Vec3::NEG_Y;
        let anchors = self.config.wheel_anchors().map(|anchor| rotation * anchor);
        let hits = world.parallel_rays(
            anchors.map(|anchor| (pos + anchor).into()),
            down.into(),
            self.config.rest_length,
            RayFilter {
                mask,
                exclude: Some(chassis),
                ..Default::default()
            },
        );
        let mut points = [Vec3::ZERO; WHEEL_COUNT];
        let contacts = std::array::from_fn(|i| {
            let anchor = anchors[i];
            let (distance, normal) = hits[i]?;
            let offset = anchor + down * distance;
            points[i] = pos + offset;
            Some(Contact {
                normal: normal.into(),
                velocity: velocity + omega.cross(offset),
                distance,
                grip: grip(i, points[i]),
            })
        });
        let wheels = self.step(DT, rotation, controls, contacts);
        self.apply_wheels(world, chassis, pos, contacts, points, wheels)
    }

    fn apply_wheels(
        &self,
        world: &mut Physics,
        chassis: &str,
        pos: Vec3,
        contacts: [Option<Contact>; WHEEL_COUNT],
        points: [Vec3; WHEEL_COUNT],
        wheels: [Wheel; WHEEL_COUNT],
    ) -> Result<[Wheel; WHEEL_COUNT], String> {
        let impulses = (0..WHEEL_COUNT).filter_map(|i| {
            let wheel = wheels[i];
            if wheel.load > 0. {
                let hit = points[i];
                let mut point = hit;
                if let Some(contact) = contacts[i] {
                    let normal = contact.normal.normalize_or_zero();
                    if normal.length_squared() > 0. {
                        let clearance = (pos - hit).dot(normal).max(0.);
                        point += normal * self.config.force_height.min(clearance);
                    }
                }
                return Some(((wheel.force * DT).into(), point.into()));
            }
            None
        });
        world.impulses_at_points(chassis, impulses)?;
        Ok(wheels)
    }
}

use super::{Car, Contact, Controls, Wheel, WHEEL_COUNT};
use engine_physics::{Physics, RayFilter, DT};
use glam::{Quat, Vec3};

impl Car {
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
        let anchors = self.config.wheel_anchors();
        let mut points = [Vec3::ZERO; WHEEL_COUNT];
        let contacts = std::array::from_fn(|i| {
            let anchor = rotation * anchors[i];
            let (_, distance, normal) = world.raycast_with_normal(
                (pos + anchor).into(),
                down.into(),
                self.config.rest_length,
                RayFilter {
                    mask,
                    exclude: Some(chassis),
                    ..Default::default()
                },
            )?;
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
        for i in 0..WHEEL_COUNT {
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
                world.impulse_at_point(chassis, (wheel.force * DT).into(), point.into())?;
            }
        }
        Ok(wheels)
    }
}

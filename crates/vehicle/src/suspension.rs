//! Deterministic 3D raycast wheel suspension and tire forces (std-only).
//!
//! One integration step from a supplied ground hit (normal, ray distance, contact
//! relative velocity), suspension spring-damper, drive and brake along wheel
//! forward, lateral slip stiffness, and a Coulomb friction circle limit.

/// Tunable spring, damper, travel, tire and actuator limits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SuspensionParams {
    /// Force per unit compression (metres).
    pub spring_rate: f32,
    /// Damping force per unit compression rate (m/s).
    pub damping_rate: f32,
    /// Ray length at rest from hub to contact.
    pub rest_length: f32,
    /// Maximum allowed compression beyond rest.
    pub max_compression: f32,
    /// Lateral force per unit sideways slip speed at the contact.
    pub lateral_stiffness: f32,
    /// Coulomb friction coefficient against normal load.
    pub friction_coefficient: f32,
    /// Peak drive force along grounded forward.
    pub max_drive_force: f32,
    /// Peak braking force opposing longitudinal slip.
    pub max_brake_force: f32,
}

impl Default for SuspensionParams {
    fn default() -> Self {
        Self {
            spring_rate: 50_000.0,
            damping_rate: 4_500.0,
            rest_length: 0.35,
            max_compression: 0.2,
            lateral_stiffness: 12_000.0,
            friction_coefficient: 1.2,
            max_drive_force: 4_000.0,
            max_brake_force: 8_000.0,
        }
    }
}

/// Wheel ray orientation: suspension ray from hub toward ground and roll axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelAxes {
    /// Unit direction from suspension anchor toward the ground along the ray.
    pub suspension_dir: [f32; 3],
    /// Wheel forward (roll direction); projected onto the ground tangent plane.
    pub forward: [f32; 3],
}

/// Ground hit data from a downward (or suspension-aligned) raycast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelContact {
    /// Outward unit normal from the driven surface.
    pub ground_normal: [f32; 3],
    /// Hit distance along `WheelAxes::suspension_dir` from the anchor.
    pub ray_distance: f32,
    /// Linear velocity of the wheel contact point in world space (m/s).
    pub relative_velocity: [f32; 3],
}

/// Normalized throttle and brake input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelControls {
    /// Drive demand in `[-1, 1]` (negative reverses).
    pub throttle: f32,
    /// Brake demand in `[0, 1]`.
    pub brake: f32,
}

/// Forces and slip state for one wheel after [`wheel_step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelStepResult {
    /// Total force applied to the wheel body at the contact (world space).
    pub force: [f32; 3],
    /// Whether the ray hit is within rest length (wheel carries load).
    pub grounded: bool,
    /// Clamped compression `rest_length - ray_distance`.
    pub compression: f32,
    /// Normal load magnitude used for the friction limit (N).
    pub normal_load: f32,
    /// Longitudinal force along grounded forward after friction limiting.
    pub longitudinal_force: f32,
    /// Lateral force along grounded right after friction limiting.
    pub lateral_force: f32,
    /// Longitudinal slip speed at the contact (m/s).
    pub longitudinal_slip: f32,
    /// Lateral slip speed at the contact (m/s).
    pub lateral_slip: f32,
}

/// Integrate one raycast wheel: suspension, drive, brake, lateral slip, friction cap.
///
/// Returns zero force when `ray_distance` exceeds `rest_length` (airborne).
/// Spring and damper act along the suspension axis; longitudinal and lateral
/// forces lie in the plane perpendicular to `ground_normal`. The combined
/// tangent force is scaled to `friction_coefficient * normal_load` when it
/// exceeds the Coulomb limit. Errors on non-finite inputs, invalid normals,
/// or out-of-range controls.
pub fn wheel_step(
    params: &SuspensionParams,
    axes: WheelAxes,
    contact: WheelContact,
    controls: WheelControls,
) -> Result<WheelStepResult, String> {
    validate_params(params)?;
    let suspension_dir = normalize_vec3(axes.suspension_dir, "suspension_dir")?;
    validate_contact(&contact)?;
    validate_controls(controls)?;

    let grounded = contact.ray_distance <= params.rest_length;
    if !grounded {
        return Ok(WheelStepResult {
            force: [0.0, 0.0, 0.0],
            grounded: false,
            compression: 0.0,
            normal_load: 0.0,
            longitudinal_force: 0.0,
            lateral_force: 0.0,
            longitudinal_slip: 0.0,
            lateral_slip: 0.0,
        });
    }

    let raw_compression = params.rest_length - contact.ray_distance;
    let compression = raw_compression.clamp(0.0, params.max_compression);
    let compression_rate = dot(contact.relative_velocity, suspension_dir);

    let normal_load =
        (params.spring_rate * compression + params.damping_rate * compression_rate).max(0.0);
    let susp_force = normal_load;
    let mut force = scale(suspension_dir, -susp_force);

    let normal = normalize_vec3(contact.ground_normal, "ground_normal")?;
    let forward = project_onto_plane(axes.forward, normal, "forward")?;
    let right = normalize_vec3(
        cross(normal, forward),
        "forward must not be parallel to ground_normal",
    )?;

    let v = contact.relative_velocity;
    let longitudinal_slip = dot(v, forward);
    let lateral_slip = dot(v, right);

    let mut f_long = controls.throttle * params.max_drive_force;
    // At rest the brake must not invent a signed force that would reverse the patch.
    if controls.brake > 0.0 && longitudinal_slip.abs() > 1e-8 {
        let oppose = -longitudinal_slip.signum() * controls.brake * params.max_brake_force;
        f_long += oppose;
    }

    let mut f_lat = -params.lateral_stiffness * lateral_slip;

    let tangent_mag = (f_long * f_long + f_lat * f_lat).sqrt();
    let friction_cap = params.friction_coefficient * normal_load;
    if tangent_mag > friction_cap && tangent_mag > 0.0 {
        let s = friction_cap / tangent_mag;
        f_long *= s;
        f_lat *= s;
    }

    force = add(force, add(scale(forward, f_long), scale(right, f_lat)));

    Ok(WheelStepResult {
        force,
        grounded: true,
        compression,
        normal_load,
        longitudinal_force: f_long,
        lateral_force: f_lat,
        longitudinal_slip,
        lateral_slip,
    })
}

fn validate_params(params: &SuspensionParams) -> Result<(), String> {
    if !params.spring_rate.is_finite() || params.spring_rate < 0.0 {
        return Err("spring_rate must be finite and >= 0".into());
    }
    if !params.damping_rate.is_finite() || params.damping_rate < 0.0 {
        return Err("damping_rate must be finite and >= 0".into());
    }
    if !params.rest_length.is_finite() || params.rest_length <= 0.0 {
        return Err("rest_length must be finite and > 0".into());
    }
    if !params.max_compression.is_finite() || params.max_compression < 0.0 {
        return Err("max_compression must be finite and >= 0".into());
    }
    if !params.lateral_stiffness.is_finite() || params.lateral_stiffness < 0.0 {
        return Err("lateral_stiffness must be finite and >= 0".into());
    }
    if !params.friction_coefficient.is_finite() || params.friction_coefficient < 0.0 {
        return Err("friction_coefficient must be finite and >= 0".into());
    }
    if !params.max_drive_force.is_finite() || params.max_drive_force < 0.0 {
        return Err("max_drive_force must be finite and >= 0".into());
    }
    if !params.max_brake_force.is_finite() || params.max_brake_force < 0.0 {
        return Err("max_brake_force must be finite and >= 0".into());
    }
    Ok(())
}

fn validate_contact(contact: &WheelContact) -> Result<(), String> {
    if !contact.ray_distance.is_finite() || contact.ray_distance < 0.0 {
        return Err("ray_distance must be finite and >= 0".into());
    }
    require_vec3(contact.relative_velocity, "relative_velocity")?;
    let _ = normalize_vec3(contact.ground_normal, "ground_normal")?;
    Ok(())
}

fn validate_controls(controls: WheelControls) -> Result<(), String> {
    if !controls.throttle.is_finite() {
        return Err("throttle must be finite".into());
    }
    if controls.throttle < -1.0 || controls.throttle > 1.0 {
        return Err("throttle must be in [-1, 1]".into());
    }
    if !controls.brake.is_finite() {
        return Err("brake must be finite".into());
    }
    if controls.brake < 0.0 || controls.brake > 1.0 {
        return Err("brake must be in [0, 1]".into());
    }
    Ok(())
}

fn require_vec3(v: [f32; 3], label: &str) -> Result<(), String> {
    if v[0].is_finite() && v[1].is_finite() && v[2].is_finite() {
        Ok(())
    } else {
        Err(format!("{label} must be finite"))
    }
}

fn normalize_vec3(v: [f32; 3], label: &str) -> Result<[f32; 3], String> {
    require_vec3(v, label)?;
    let len = length(v);
    if len <= 1e-8 {
        return Err(format!("{label} must be non-zero"));
    }
    Ok(scale(v, 1.0 / len))
}

fn project_onto_plane(
    v: [f32; 3],
    plane_normal: [f32; 3],
    label: &str,
) -> Result<[f32; 3], String> {
    require_vec3(v, label)?;
    let n = normalize_vec3(plane_normal, "plane_normal")?;
    let projected = sub(v, scale(n, dot(v, n)));
    normalize_vec3(projected, label)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

fn length(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_axes() -> WheelAxes {
        WheelAxes {
            suspension_dir: [0.0, -1.0, 0.0],
            forward: [1.0, 0.0, 0.0],
        }
    }

    fn assert_approx(actual: f32, expected: f32, tol: f32) {
        assert!(
            (actual - expected).abs() <= tol,
            "expected {expected} +/- {tol}, got {actual}"
        );
    }

    fn assert_vec3(actual: [f32; 3], expected: [f32; 3], tol: f32) {
        assert_approx(actual[0], expected[0], tol);
        assert_approx(actual[1], expected[1], tol);
        assert_approx(actual[2], expected[2], tol);
    }

    #[test]
    fn default_params_are_finite() {
        let p = SuspensionParams::default();
        validate_params(&p).unwrap();
    }

    #[test]
    fn flat_road_spring_and_damping_upward() {
        let params = SuspensionParams {
            spring_rate: 10_000.0,
            damping_rate: 1_000.0,
            rest_length: 0.5,
            max_compression: 0.25,
            lateral_stiffness: 5_000.0,
            friction_coefficient: 1.0,
            max_drive_force: 0.0,
            max_brake_force: 0.0,
        };
        let contact = WheelContact {
            ground_normal: [0.0, 1.0, 0.0],
            ray_distance: 0.4,
            relative_velocity: [0.0, -0.5, 0.0],
        };
        let r = wheel_step(
            &params,
            flat_axes(),
            contact,
            WheelControls {
                throttle: 0.0,
                brake: 0.0,
            },
        )
        .unwrap();
        assert!(r.grounded);
        assert_approx(r.compression, 0.1, 1e-5);
        assert_approx(r.normal_load, 10_000.0 * 0.1 + 1_000.0 * 0.5, 1.0);
        assert!(r.force[1] > 0.0);
        assert_approx(r.force[0], 0.0, 1e-3);
        assert_approx(r.force[2], 0.0, 1e-3);
    }

    #[test]
    fn airborne_when_ray_longer_than_rest() {
        let params = SuspensionParams::default();
        let contact = WheelContact {
            ground_normal: [0.0, 1.0, 0.0],
            ray_distance: params.rest_length + 0.05,
            relative_velocity: [0.0, 0.0, 0.0],
        };
        let r = wheel_step(
            &params,
            flat_axes(),
            contact,
            WheelControls {
                throttle: 1.0,
                brake: 0.0,
            },
        )
        .unwrap();
        assert!(!r.grounded);
        assert_vec3(r.force, [0.0, 0.0, 0.0], 1e-6);
        assert_approx(r.compression, 0.0, 1e-6);
    }

    #[test]
    fn slope_grounded_with_vertical_spring_on_tilted_normal() {
        let params = SuspensionParams {
            spring_rate: 20_000.0,
            damping_rate: 0.0,
            rest_length: 0.4,
            max_compression: 0.2,
            lateral_stiffness: 0.0,
            friction_coefficient: 0.0,
            max_drive_force: 0.0,
            max_brake_force: 0.0,
        };
        let normal = normalize_vec3([0.0, 1.0, 1.0], "n").unwrap();
        let contact = WheelContact {
            ground_normal: normal,
            ray_distance: 0.35,
            relative_velocity: [0.0, 0.0, 0.0],
        };
        let axes = WheelAxes {
            suspension_dir: [0.0, -1.0, 0.0],
            forward: [1.0, 0.0, 0.0],
        };
        let r = wheel_step(
            &params,
            axes,
            contact,
            WheelControls {
                throttle: 0.0,
                brake: 0.0,
            },
        )
        .unwrap();
        assert!(r.grounded);
        let load = 20_000.0 * 0.05;
        assert_approx(r.normal_load, load, 1.0);
        assert_vec3(r.force, [0.0, load, 0.0], 1.0);
    }

    #[test]
    fn braking_at_zero_slip_stays_stationary() {
        let params = SuspensionParams {
            spring_rate: 10_000.0,
            damping_rate: 0.0,
            rest_length: 0.5,
            max_compression: 0.2,
            lateral_stiffness: 5_000.0,
            friction_coefficient: 10.0,
            max_drive_force: 0.0,
            max_brake_force: 2_000.0,
        };
        let contact = WheelContact {
            ground_normal: [0.0, 1.0, 0.0],
            ray_distance: 0.48,
            relative_velocity: [0.0, 0.0, 0.0],
        };
        let r = wheel_step(
            &params,
            flat_axes(),
            contact,
            WheelControls {
                throttle: 0.0,
                brake: 1.0,
            },
        )
        .unwrap();
        assert!(r.grounded);
        assert_approx(r.longitudinal_slip, 0.0, 1e-8);
        assert_approx(r.longitudinal_force, 0.0, 1e-4);
        assert_approx(r.lateral_force, 0.0, 1e-4);
        assert_approx(r.force[0], 0.0, 1e-3);
        assert_approx(r.force[2], 0.0, 1e-3);
    }

    #[test]
    fn braking_opposes_forward_slip() {
        let params = SuspensionParams {
            spring_rate: 10_000.0,
            damping_rate: 0.0,
            rest_length: 0.5,
            max_compression: 0.2,
            lateral_stiffness: 0.0,
            friction_coefficient: 10.0,
            max_drive_force: 0.0,
            max_brake_force: 2_000.0,
        };
        let contact = WheelContact {
            ground_normal: [0.0, 1.0, 0.0],
            ray_distance: 0.48,
            relative_velocity: [10.0, 0.0, 0.0],
        };
        let r = wheel_step(
            &params,
            flat_axes(),
            contact,
            WheelControls {
                throttle: 0.0,
                brake: 1.0,
            },
        )
        .unwrap();
        assert_approx(r.longitudinal_force, -2_000.0, 1.0);
        assert!(r.force[0] < 0.0);
    }

    #[test]
    fn friction_limits_combined_slip_forces() {
        let params = SuspensionParams {
            spring_rate: 10_000.0,
            damping_rate: 0.0,
            rest_length: 0.5,
            max_compression: 0.2,
            lateral_stiffness: 50_000.0,
            friction_coefficient: 0.5,
            max_drive_force: 20_000.0,
            max_brake_force: 0.0,
        };
        let contact = WheelContact {
            ground_normal: [0.0, 1.0, 0.0],
            ray_distance: 0.45,
            relative_velocity: [0.0, 0.0, 5.0],
        };
        let r = wheel_step(
            &params,
            flat_axes(),
            contact,
            WheelControls {
                throttle: 1.0,
                brake: 0.0,
            },
        )
        .unwrap();
        let cap = 0.5 * r.normal_load;
        let mag = (r.longitudinal_force * r.longitudinal_force + r.lateral_force * r.lateral_force)
            .sqrt();
        assert_approx(mag, cap, 1.0);
    }

    #[test]
    fn rejects_non_finite_and_out_of_range_inputs() {
        let p = SuspensionParams::default();
        let axes = flat_axes();
        let contact = WheelContact {
            ground_normal: [0.0, 1.0, 0.0],
            ray_distance: 0.3,
            relative_velocity: [0.0, 0.0, 0.0],
        };
        assert!(wheel_step(
            &p,
            axes,
            contact,
            WheelControls {
                throttle: f32::NAN,
                brake: 0.0,
            },
        )
        .is_err());
        assert!(wheel_step(
            &p,
            axes,
            contact,
            WheelControls {
                throttle: 0.0,
                brake: 1.5,
            },
        )
        .is_err());
        let mut bad = p;
        bad.rest_length = 0.0;
        assert!(wheel_step(
            &bad,
            axes,
            contact,
            WheelControls {
                throttle: 0.0,
                brake: 0.0,
            },
        )
        .is_err());
        let bad_contact = WheelContact {
            ground_normal: [0.0, 0.0, 0.0],
            ray_distance: 0.3,
            relative_velocity: [0.0, 0.0, 0.0],
        };
        assert!(wheel_step(
            &p,
            axes,
            bad_contact,
            WheelControls {
                throttle: 0.0,
                brake: 0.0,
            },
        )
        .is_err());
    }

    #[test]
    fn wheel_step_is_deterministic() {
        let params = SuspensionParams::default();
        let contact = WheelContact {
            ground_normal: [0.0, 1.0, 0.0],
            ray_distance: 0.32,
            relative_velocity: [2.0, -0.2, 0.5],
        };
        let controls = WheelControls {
            throttle: 0.25,
            brake: 0.1,
        };
        let a = wheel_step(&params, flat_axes(), contact, controls).unwrap();
        let b = wheel_step(&params, flat_axes(), contact, controls).unwrap();
        assert_eq!(a, b);
    }
}

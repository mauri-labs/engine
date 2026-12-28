//! Tighter conservative culling for rigid local AABBs.
//! `visible` uses world-space frustum planes. `in_tile` expects an affine
//! orthographic clip matrix. Both stay allocation-free and keep a numeric margin.

use glam::{Mat4, Vec3, Vec4};

fn abs_half(half: Vec3) -> Vec3 {
    half.abs()
}

fn finite_input(matrix: Mat4, center: Vec3, half: Vec3) -> bool {
    matrix.is_finite() && center.is_finite() && half.is_finite()
}

fn clip_extent(matrix: Mat4, half: Vec3) -> Vec3 {
    matrix.x_axis.truncate().abs() * half.x
        + matrix.y_axis.truncate().abs() * half.y
        + matrix.z_axis.truncate().abs() * half.z
}

fn numeric_margin(extent: Vec3, center: Vec3, plane_len: f32) -> f32 {
    1e-5 * (1. + plane_len) * (1. + extent.abs().max_element() + center.abs().max_element())
}

fn plane_support(plane: Vec4, matrix: Mat4, world: Vec3, half: Vec3) -> f32 {
    let n = plane.truncate();
    plane.dot(world.extend(1.))
        + n.dot(matrix.x_axis.truncate()).abs() * half.x
        + n.dot(matrix.y_axis.truncate()).abs() * half.y
        + n.dot(matrix.z_axis.truncate()).abs() * half.z
}

/// Keep the box when its maximum support on every plane can still be inside.
pub(super) fn visible(planes: &[Vec4], matrix: Mat4, center: Vec3, half: Vec3) -> bool {
    if !finite_input(matrix, center, half) {
        return true;
    }
    let half = abs_half(half);
    let extent = clip_extent(matrix, half);
    let world = matrix.transform_point3(center);
    for &plane in planes {
        if !plane.is_finite() {
            return true;
        }
        let margin = numeric_margin(extent, world, plane.truncate().length());
        if plane_support(plane, matrix, world, half) + margin < 0. {
            return false;
        }
    }
    true
}

/// Keep the box when its transformed AABB overlaps `[-1,1]×[-1,1]×[0,1]`.
pub(super) fn in_tile(matrix: Mat4, center: Vec3, half: Vec3) -> bool {
    if !finite_input(matrix, center, half) {
        return true;
    }
    let half = abs_half(half);
    let p = matrix.transform_point3(center);
    let e = clip_extent(matrix, half);
    let m = numeric_margin(e, p, 1.);
    let lo = p - e - Vec3::splat(m);
    let hi = p + e + Vec3::splat(m);
    hi.cmpge(Vec3::new(-1., -1., 0.)).all() && lo.cmple(Vec3::ONE).all()
}

/// A directional caster can affect a visible receiver only if it lies in
/// the camera frustum extruded towards the sun. Retain just the planes
/// whose inside half-space contains that extrusion. Expand for the atlas
/// border clamp and filtered samples, including diagonal offsets.
pub(super) fn caster_planes(
    camera: [Vec4; 6],
    light: Mat4,
    tile_pixels: f32,
) -> ([Vec4; 6], usize) {
    let rows = light.transpose();
    let mut result = [Vec4::ZERO; 6];
    let mut count = 0;
    let scale = rows
        .x_axis
        .truncate()
        .length()
        .min(rows.y_axis.truncate().length());
    let Some(sun) = (-rows.z_axis.truncate()).try_normalize() else {
        return (result, 0);
    };
    let clearance = 6. * 2. / (tile_pixels * scale);
    if !clearance.is_finite() || light == Mat4::IDENTITY {
        return (result, 0);
    }
    for mut plane in camera {
        let n = plane.truncate();
        let len = n.length();
        if n.dot(sun) > 1e-5 * len {
            plane.w += clearance * len;
            result[count] = plane;
            count += 1;
        }
    }
    (result, count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Quat;

    #[test]
    fn sunlight_keeps_offscreen_casters_and_filter_margin() {
        let camera = [Vec4::X, -Vec4::X, Vec4::Y, -Vec4::Y, Vec4::Z, -Vec4::Z].map(|p| p + Vec4::W);
        let light = Mat4::orthographic_rh(-50., 50., -50., 50., 0.1, 100.)
            * Mat4::look_at_rh(Vec3::X * 50., Vec3::ZERO, Vec3::Y);
        let (planes, count) = caster_planes(camera, light, 1000.);
        let casts = |x| {
            visible(
                &planes[..count],
                Mat4::IDENTITY,
                Vec3::X * x,
                Vec3::splat(0.05),
            )
        };
        assert!(casts(20.));
        assert!(casts(-1.5));
        assert!(!casts(-2.));
        assert_eq!(caster_planes(camera, Mat4::IDENTITY, 1000.).1, 0);
    }

    fn corners(center: Vec3, half: Vec3) -> [Vec3; 8] {
        let mut out = [Vec3::ZERO; 8];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = center
                + Vec3::new(
                    if i & 1 == 0 { -half.x } else { half.x },
                    if i & 2 == 0 { -half.y } else { half.y },
                    if i & 4 == 0 { -half.z } else { half.z },
                );
        }
        out
    }

    fn brute_visible(planes: &[Vec4], matrix: Mat4, center: Vec3, half: Vec3) -> bool {
        let pts = corners(center, half).map(|p| matrix.transform_point3(p));
        planes.iter().all(|plane| {
            pts.iter()
                .map(|p| plane.dot(p.extend(1.)))
                .fold(f32::NEG_INFINITY, f32::max)
                >= 0.
        })
    }

    fn brute_in_tile(matrix: Mat4, center: Vec3, half: Vec3) -> bool {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for p in corners(center, half) {
            let t = matrix.transform_point3(p);
            lo = lo.min(t);
            hi = hi.max(t);
        }
        hi.cmpge(Vec3::new(-1., -1., 0.)).all() && lo.cmple(Vec3::ONE).all()
    }

    fn brute_support(plane: Vec4, matrix: Mat4, center: Vec3, half: Vec3) -> f32 {
        corners(center, half)
            .map(|p| plane.dot(matrix.transform_point3(p).extend(1.)))
            .into_iter()
            .fold(f32::NEG_INFINITY, f32::max)
    }

    fn unit_frustum() -> [Vec4; 6] {
        [
            Vec4::new(1., 0., 0., 1.),
            Vec4::new(-1., 0., 0., 1.),
            Vec4::new(0., 1., 0., 1.),
            Vec4::new(0., -1., 0., 1.),
            Vec4::new(0., 0., 1., 0.),
            Vec4::new(0., 0., -1., 1.),
        ]
    }

    fn clip_planes(clip: Mat4) -> [Vec4; 6] {
        let tr = clip.transpose();
        [
            tr.w_axis + tr.x_axis,
            tr.w_axis - tr.x_axis,
            tr.w_axis + tr.y_axis,
            tr.w_axis - tr.y_axis,
            tr.z_axis,
            tr.w_axis - tr.z_axis,
        ]
    }

    fn separated_from_tile(matrix: Mat4, center: Vec3, half: Vec3, gap: f32) -> bool {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for p in corners(center, half) {
            let t = matrix.transform_point3(p);
            lo = lo.min(t);
            hi = hi.max(t);
        }
        hi.x < -1. - gap
            || lo.x > 1. + gap
            || hi.y < -1. - gap
            || lo.y > 1. + gap
            || hi.z < 0. - gap
            || lo.z > 1. + gap
    }

    fn assert_matches_corners(planes: &[Vec4], matrix: Mat4, center: Vec3, half: Vec3) {
        for &plane in planes {
            let analytic = plane_support(plane, matrix, matrix.transform_point3(center), half);
            let brute = brute_support(plane, matrix, center, half);
            assert!(
                (analytic - brute).abs() <= 2e-4 * (1. + brute.abs()),
                "support {analytic} vs corners {brute}"
            );
        }
        let keep = visible(planes, matrix, center, half);
        if brute_visible(planes, matrix, center, half) {
            assert!(keep);
        }
        if planes
            .iter()
            .any(|&plane| brute_support(plane, matrix, center, half) < -1e-3)
        {
            assert!(!keep);
        }
    }

    fn assert_tile_matches_corners(matrix: Mat4, center: Vec3, half: Vec3) {
        let keep = in_tile(matrix, center, half);
        if brute_in_tile(matrix, center, half) {
            assert!(keep);
        }
        if separated_from_tile(matrix, center, half, 1e-3) {
            assert!(!keep);
        }
    }

    fn next_unit(state: &mut u32) -> f32 {
        *state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        (*state >> 8) as f32 / ((1u32 << 24) as f32)
    }

    fn sample_matrix(state: &mut u32) -> Mat4 {
        let yaw = (next_unit(state) - 0.5) * std::f32::consts::TAU;
        let pitch = (next_unit(state) - 0.5) * std::f32::consts::PI;
        let roll = (next_unit(state) - 0.5) * std::f32::consts::TAU;
        let sx = (next_unit(state) * 3. + 0.15) * if next_unit(state) < 0.5 { -1. } else { 1. };
        let sy = next_unit(state) * 2.5 + 0.2;
        let sz = (next_unit(state) * 2. + 0.1) * if next_unit(state) < 0.35 { -1. } else { 1. };
        let t = Vec3::new(
            (next_unit(state) - 0.5) * 8.,
            (next_unit(state) - 0.5) * 8.,
            (next_unit(state) - 0.5) * 8.,
        );
        Mat4::from_scale_rotation_translation(
            Vec3::new(sx, sy, sz),
            Quat::from_euler(glam::EulerRot::YXZ, yaw, pitch, roll),
            t,
        )
    }

    #[test]
    fn identity_box_stays_inside_unit_frustum_and_tile() {
        let half = Vec3::splat(0.25);
        assert!(visible(
            &unit_frustum(),
            Mat4::IDENTITY,
            Vec3::new(0., 0., 0.5),
            half
        ));
        assert!(in_tile(Mat4::IDENTITY, Vec3::new(0., 0., 0.5), half));
    }

    #[test]
    fn fully_outside_boxes_are_rejected() {
        let half = Vec3::splat(0.1);
        assert!(!visible(
            &unit_frustum(),
            Mat4::IDENTITY,
            Vec3::new(3., 0., 0.5),
            half
        ));
        assert!(!in_tile(Mat4::IDENTITY, Vec3::new(2.5, 0., 0.5), half));
        assert!(!in_tile(Mat4::IDENTITY, Vec3::new(0., 0., -1.5), half));
    }

    #[test]
    fn tile_boundaries_are_inclusive() {
        assert!(in_tile(Mat4::IDENTITY, Vec3::new(1., 0., 0.5), Vec3::ZERO));
        assert!(in_tile(Mat4::IDENTITY, Vec3::new(-1., 1., 0.), Vec3::ZERO));
        assert!(in_tile(Mat4::IDENTITY, Vec3::new(0., -1., 1.), Vec3::ZERO));
        assert!(in_tile(
            Mat4::IDENTITY,
            Vec3::new(1.05, 0., 0.5),
            Vec3::splat(0.05)
        ));
    }

    #[test]
    fn support_matches_brute_force_corners_under_rigid_maps() {
        let planes = unit_frustum();
        let cases = [
            (
                Mat4::from_scale(Vec3::new(2., 0.5, 1.5)),
                Vec3::new(0.2, -0.1, 0.4),
                Vec3::new(0.3, 0.8, 0.15),
            ),
            (
                Mat4::from_rotation_y(0.7) * Mat4::from_scale(Vec3::new(1.4, 0.6, 2.2)),
                Vec3::new(-0.3, 0.4, 0.5),
                Vec3::new(0.5, 0.2, 0.35),
            ),
            (
                Mat4::from_scale(Vec3::new(-1.5, 1., -0.8)) * Mat4::from_rotation_z(0.4),
                Vec3::new(0.1, 0.2, 0.6),
                Vec3::new(0.25, 0.4, 0.2),
            ),
        ];
        for (matrix, center, half) in cases {
            assert_matches_corners(&planes, matrix, center, half);
            assert_tile_matches_corners(matrix, center, half);
        }
    }

    #[test]
    fn nonuniform_scale_rotation_and_reflection_match_corners() {
        let eye = Vec3::new(0., 1.5, 4.);
        let view = Mat4::look_at_rh(eye, Vec3::new(0., 0.5, 0.), Vec3::Y);
        let planes = clip_planes(Mat4::perspective_rh(1.1, 1.3, 0.1, 40.) * view);
        let tile = Mat4::orthographic_rh(-4., 4., -4., 4., 0.1, 20.)
            * Mat4::look_at_rh(Vec3::new(0., 8., 0.1), Vec3::ZERO, Vec3::Z);
        let mut state = 0xC0FFEE_u32;
        for _ in 0..48 {
            let matrix = sample_matrix(&mut state);
            let center = Vec3::new(
                next_unit(&mut state) - 0.5,
                next_unit(&mut state) - 0.5,
                next_unit(&mut state) - 0.5,
            );
            let half = Vec3::new(
                next_unit(&mut state) * 0.8 + 0.05,
                next_unit(&mut state) * 0.8 + 0.05,
                next_unit(&mut state) * 0.8 + 0.05,
            );
            assert_matches_corners(&planes, matrix, center, half);
            assert_tile_matches_corners(tile * matrix, center, half);
        }
    }

    #[test]
    fn local_aabb_is_tighter_than_enclosing_sphere_for_thin_boxes() {
        let planes = unit_frustum();
        let center = Vec3::new(1.2, 0., 0.5);
        let half = Vec3::new(0.15, 0.9, 0.9);
        let radius = half.length();
        let sphere_visible = planes
            .iter()
            .all(|p| p.dot(center.extend(1.)) + p.truncate().length() * radius >= 0.);
        assert!(sphere_visible);
        assert!(!visible(&planes, Mat4::IDENTITY, center, half));
        assert!(!brute_visible(&planes, Mat4::IDENTITY, center, half));
    }

    #[test]
    fn non_finite_inputs_stay_conservative() {
        assert!(visible(
            &unit_frustum(),
            Mat4::IDENTITY,
            Vec3::splat(f32::NAN),
            Vec3::ONE
        ));
        assert!(in_tile(
            Mat4::IDENTITY,
            Vec3::ZERO,
            Vec3::splat(f32::INFINITY)
        ));
    }
}

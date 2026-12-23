//! Directional shadow cascade planning (CPU) for the shared depth atlas.

use super::lighting::Lighting;
use glam::{Mat4, Vec3};

pub const SHADOW_MAP_SIDE: u32 = 1024;
pub const TILE_WIDTH: f32 = 0.5;
/// Near-tile texel count along the atlas split (512×1024 tile).
const NEAR_TILE_TEXELS: f32 = SHADOW_MAP_SIDE as f32 * TILE_WIDTH;

/// Packed matrices and flags written into the `Scene` uniform block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowViews {
    pub far: Mat4,
    pub near: Mat4,
    pub dual: bool,
    pub near_radius: f32,
    pub anchor: Vec3,
    pub local_light: Option<usize>,
}

impl Default for ShadowViews {
    fn default() -> Self {
        Self {
            far: Mat4::IDENTITY,
            near: Mat4::IDENTITY,
            dual: false,
            near_radius: 0.,
            anchor: Vec3::ZERO,
            local_light: None,
        }
    }
}

/// Number of directional shadow tiles rendered this frame (1 or 2).
#[inline]
pub fn cascade_tile_count(views: &ShadowViews) -> u32 {
    if views.dual {
        2
    } else {
        1
    }
}

/// Opt-in near radius; non-finite and non-positive values disable the near tile.
pub fn valid_near_shadow_radius(radius: Option<f32>) -> Option<f32> {
    radius.filter(|r| r.is_finite() && *r > 0.)
}

#[cfg(test)]
fn plan(
    light: &Lighting,
    near_radius: Option<f32>,
    anchor: Vec3,
    caster_min: Vec3,
    caster_max: Vec3,
) -> ShadowViews {
    plan_with_extent(light, near_radius, anchor, caster_min, caster_max, None)
}

// Optionally bound near depth precision independently of distant scenery.
// The far projection always includes the full scene.
pub(crate) fn plan_with_extent(
    light: &Lighting,
    near_radius: Option<f32>,
    anchor: Vec3,
    caster_min: Vec3,
    caster_max: Vec3,
    extent: Option<f32>,
) -> ShadowViews {
    let far = light.matrix(caster_min, caster_max);
    let Some(radius) = valid_near_shadow_radius(near_radius) else {
        return ShadowViews {
            far,
            ..ShadowViews::default()
        };
    };
    let (lo, hi) = match valid_near_shadow_radius(extent) {
        Some(size) => {
            let half = Vec3::splat(size.max(radius));
            (anchor - half, anchor + half)
        }
        None => (caster_min, caster_max),
    };
    let near = near_matrix(light, anchor, radius, lo, hi);
    ShadowViews {
        far,
        near,
        dual: true,
        local_light: None,
        near_radius: radius,
        anchor: if anchor.is_finite() {
            anchor
        } else {
            Vec3::ZERO
        },
    }
}

/// Conservative clip bounds of an unskinned local sphere in an orthographic
/// tile. Test in light space so off-camera objects can still cast shadows.
pub(crate) fn intersects_tile(matrix: Mat4, center: Vec3, radius: f32) -> bool {
    let p = matrix.transform_point3(center);
    let extent = (matrix.x_axis.truncate().abs()
        + matrix.y_axis.truncate().abs()
        + matrix.z_axis.truncate().abs())
        * radius;
    (p + extent).cmpge(Vec3::new(-1., -1., 0.)).all()
        && (p - extent).cmple(Vec3::ONE).all()
}

/// World-unit size of one near-tile texel for a given radius.
#[inline]
fn near_texel_world(radius: f32) -> f32 {
    let r = radius.max(0.1);
    (2. * r) / NEAR_TILE_TEXELS.max(1.)
}

/// Orthographic light matrix for the near atlas tile.
///
/// Orientation is origin-anchored (stable light basis). Light-space XY of the
/// anchor is quantized to near-tile texels; XY extent is fixed to the near
/// radius. Z spans projected scene corners and the anchor, independent of XY
/// outliers.
pub fn near_matrix(
    light: &Lighting,
    anchor: Vec3,
    radius: f32,
    caster_min: Vec3,
    caster_max: Vec3,
) -> Mat4 {
    if !anchor.is_finite() || !radius.is_finite() || radius <= 0. {
        return Mat4::IDENTITY;
    }
    let r = radius.max(0.1);
    let l = Vec3::from(light.direction)
        .try_normalize()
        .unwrap_or(Vec3::Y);
    let up = if l.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
    // Origin-anchored basis: axes depend only on light direction, not the anchor.
    let orient = Mat4::look_at_rh(l, Vec3::ZERO, up);
    if !orient.is_finite() {
        return Mat4::IDENTITY;
    }
    let snap = near_texel_world(r);
    let ls = orient.transform_point3(anchor);
    if !ls.is_finite() {
        return Mat4::IDENTITY;
    }
    let snapped_ls = Vec3::new(
        (ls.x / snap).floor() * snap,
        (ls.y / snap).floor() * snap,
        ls.z,
    );
    let inv = orient.inverse();
    let center = if inv.is_finite() {
        inv.transform_point3(snapped_ls)
    } else {
        anchor
    };
    if !center.is_finite() {
        return Mat4::IDENTITY;
    }

    let casters_ok =
        caster_min.is_finite() && caster_max.is_finite() && caster_min.cmple(caster_max).all();
    // Pull the eye beyond every caster along the light so the full Z range is in front.
    let depth_pad = (r * 0.05).max(0.01);
    let mut eye_dist = 2. * r + depth_pad + 0.05;
    eye_dist = eye_dist.max((anchor - center).dot(l) + depth_pad + 0.05);
    if casters_ok {
        for p in scene_corners(caster_min, caster_max) {
            eye_dist = eye_dist.max((p - center).dot(l) + depth_pad + 0.05);
        }
    }
    let eye = center + l * eye_dist;
    if !eye.is_finite() {
        return Mat4::IDENTITY;
    }
    let view = Mat4::look_at_rh(eye, center, up);
    if !view.is_finite() {
        return Mat4::IDENTITY;
    }

    // Z from anchor and every scene corner — not filtered by XY.
    let mut z_min = view.transform_point3(anchor).z;
    let mut z_max = z_min;
    if casters_ok {
        for p in scene_corners(caster_min, caster_max) {
            let z = view.transform_point3(p).z;
            if z.is_finite() {
                z_min = z_min.min(z);
                z_max = z_max.max(z);
            }
        }
    }
    if !z_min.is_finite() || !z_max.is_finite() || z_min > z_max {
        z_min = -(4. * r + 0.1);
        z_max = -0.01;
    }
    z_min -= depth_pad;
    z_max += depth_pad;
    // View looks down −Z; ortho near/far are positive distances from the eye.
    let mut near_z = -z_max;
    let mut far_z = -z_min;
    if !(near_z.is_finite() && far_z.is_finite()) || near_z <= 0. || far_z <= near_z {
        near_z = 0.01;
        far_z = 4. * r + 0.1;
    }
    let m = Mat4::orthographic_rh(-r, r, -r, r, near_z, far_z) * view;
    if m.is_finite() {
        m
    } else {
        Mat4::IDENTITY
    }
}

fn scene_corners(min: Vec3, max: Vec3) -> [Vec3; 8] {
    [
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(min.x, max.y, max.z),
        Vec3::new(max.x, max.y, max.z),
    ]
}

/// Float offset (in `globals` vec) where cascade fields begin (before near view).
pub const CASCADE_UNIFORM_OFFSET_FLOATS: usize = 44;

/// Cascade block size: near mat4 (16) + cascade vec4 (4) + anchor vec4 (4).
pub const CASCADE_UNIFORM_FLOATS: usize = 24;

/// Append cascade fields after `shadow_view` (far matrix).
pub fn write_cascade_uniforms(data: &mut Vec<f32>, views: &ShadowViews) {
    debug_assert_eq!(
        data.len(),
        CASCADE_UNIFORM_OFFSET_FLOATS,
        "cascade uniforms require exactly {CASCADE_UNIFORM_OFFSET_FLOATS} floats before near view"
    );
    data.extend(views.near.to_cols_array());
    let dual = views.dual as u32 as f32;
    data.extend([
        dual,
        if views.dual { views.near_radius } else { 0. },
        if views.dual { TILE_WIDTH } else { 1. },
        if views.dual { 0.85 } else { 0. },
    ]);
    data.extend(
        views
            .anchor
            .extend(views.local_light.map_or(0., |i| (i + 1) as f32))
            .to_array(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighting::Lighting;

    fn light_right(light: &Lighting) -> Vec3 {
        let l = Vec3::from(light.direction)
            .try_normalize()
            .unwrap_or(Vec3::Y);
        let up = if l.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
        let orient = Mat4::look_at_rh(l, Vec3::ZERO, up);
        let inv = orient.inverse();
        let origin = inv.transform_point3(Vec3::ZERO);
        (inv.transform_point3(Vec3::X) - origin).normalize_or_zero()
    }

    #[test]
    fn optional_near_extent_keeps_far_view_and_restores_depth_precision() {
        let light = Lighting::default();
        let a = Vec3::new(22., 1., -10.);
        let bounds = Vec3::splat(1000.);
        let full = plan(&light, Some(20.), a, -bounds, bounds);
        let local = plan_with_extent(&light, Some(20.), a, -bounds, bounds, Some(48.));
        assert_eq!(full.far, local.far);
        assert_eq!(local.near, near_matrix(&light, a, 20., a - 48., a + 48.));
        assert_eq!(full, plan_with_extent(&light, Some(20.), a, -bounds, bounds, Some(f32::NAN)));
        let delta = |m: Mat4| m.transform_vector3(Vec3::from(light.direction)).z.abs();
        assert!(delta(local.near) > 10. * delta(full.near));
    }

    #[test]
    fn tile_culling_keeps_partial_and_scaled_casters() {
        let model = Mat4::from_translation(Vec3::new(1.5, 0., 0.5))
            * Mat4::from_scale(Vec3::new(2., 1., 1.));
        assert!(intersects_tile(model, Vec3::ZERO, 0.26));
        assert!(!intersects_tile(model, Vec3::ZERO, 0.24));
        assert!(!intersects_tile(Mat4::IDENTITY, -Vec3::Z, 0.9));
        assert!(intersects_tile(Mat4::IDENTITY, Vec3::Z, 0.1));
    }

    #[test]
    fn invalid_near_radius_disables_dual_mode() {
        let light = Lighting::default();
        let views = plan(&light, Some(0.), Vec3::ZERO, -Vec3::ONE, Vec3::ONE);
        assert!(!views.dual);
        let views = plan(&light, Some(f32::NAN), Vec3::ZERO, -Vec3::ONE, Vec3::ONE);
        assert!(!views.dual);
        assert_eq!(cascade_tile_count(&views), 1);
    }

    #[test]
    fn valid_near_shadow_radius_matches_renderer_api() {
        assert_eq!(valid_near_shadow_radius(Some(3.)), Some(3.));
        assert_eq!(valid_near_shadow_radius(Some(0.)), None);
        assert_eq!(valid_near_shadow_radius(Some(f32::NAN)), None);
    }

    #[test]
    fn opt_in_near_tile_changes_far_only_when_radius_set() {
        let light = Lighting::default();
        let lo = -Vec3::splat(4.);
        let hi = Vec3::splat(4.);
        let single = plan(&light, None, Vec3::ZERO, lo, hi);
        let dual = plan(&light, Some(3.), Vec3::ZERO, lo, hi);
        assert!(!single.dual);
        assert!(dual.dual);
        assert_ne!(single.near, dual.near);
        assert_eq!(single.far, dual.far);
        assert_eq!(cascade_tile_count(&dual), 2);
    }

    #[test]
    fn snapped_near_stable_below_texel_moves_beyond() {
        let light = Lighting::default();
        let radius = 4.;
        let texel = near_texel_world(radius);
        let l = Vec3::from(light.direction)
            .try_normalize()
            .unwrap_or(Vec3::Y);
        let up = if l.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
        let orient = Mat4::look_at_rh(l, Vec3::ZERO, up);
        let inv = orient.inverse();
        // Mid-texel in light XY so ±0.25 texel stays inside the same quantize bin.
        let base_ls = Vec3::new(texel * 2.5, texel * (-1.5), -2.);
        let base = inv.transform_point3(base_ls);
        let right = light_right(&light);
        assert!(right.length() > 0.5);
        let lo = -Vec3::splat(8.);
        let hi = Vec3::splat(8.);
        let a = plan(&light, Some(radius), base, lo, hi);
        let below = plan(&light, Some(radius), base + right * (texel * 0.25), lo, hi);
        let beyond = plan(&light, Some(radius), base + right * (texel * 1.5), lo, hi);
        assert!(a.dual && below.dual && beyond.dual);
        assert_eq!(a.near, below.near);
        assert_ne!(a.near, beyond.near);
    }

    #[test]
    fn cascade_uniform_block_size_matches_scene_layout() {
        let light = Lighting::default();
        let dual = plan(&light, Some(2.), Vec3::ZERO, -Vec3::ONE, Vec3::ONE);
        let data = light.globals(Mat4::IDENTITY, Vec3::ZERO, false, &dual);
        assert_eq!(data.len() * 4, crate::lighting::SCENE_BYTES as usize);
        assert_eq!(data[CASCADE_UNIFORM_OFFSET_FLOATS + 16], 1.);
        assert_eq!(
            data.len(),
            CASCADE_UNIFORM_OFFSET_FLOATS
                + CASCADE_UNIFORM_FLOATS
                + 32
                + engine_embedded::environment::UNIFORM_FLOATS
        );
    }

    #[test]
    fn write_cascade_uniforms_appends_twenty_four_floats() {
        let light = Lighting::default();
        let views = plan(
            &light,
            Some(2.),
            Vec3::new(1., 2., 3.),
            -Vec3::ONE,
            Vec3::ONE,
        );
        let mut data = vec![0.; CASCADE_UNIFORM_OFFSET_FLOATS];
        write_cascade_uniforms(&mut data, &views);
        assert_eq!(
            data.len(),
            CASCADE_UNIFORM_OFFSET_FLOATS + CASCADE_UNIFORM_FLOATS
        );
        assert_eq!(CASCADE_UNIFORM_FLOATS, 24);
        assert_eq!(CASCADE_UNIFORM_OFFSET_FLOATS, 44);
        assert_eq!(data[CASCADE_UNIFORM_OFFSET_FLOATS + 16], 1.);
        assert_eq!(data[CASCADE_UNIFORM_OFFSET_FLOATS + 17], 2.);
    }

    #[test]
    fn near_matrix_covers_anchor_in_light_clip() {
        let light = Lighting::default();
        let anchor = Vec3::new(3., 1., -2.);
        let m = near_matrix(&light, anchor, 5., -Vec3::splat(2.), Vec3::splat(2.));
        assert!(m.is_finite());
        let clip = m.project_point3(anchor);
        assert!(clip.x.abs() <= 1.001 && clip.y.abs() <= 1.001);
        assert!(
            (0. ..=1.).contains(&clip.z),
            "clip.z={} outside [0,1]",
            clip.z
        );
    }

    #[test]
    fn near_tighter_xy_than_wide_far() {
        let light = Lighting::default();
        let anchor = Vec3::ZERO;
        let radius = 3.;
        let views = plan(
            &light,
            Some(radius),
            anchor,
            -Vec3::splat(40.),
            Vec3::splat(40.),
        );
        assert!(views.dual);
        let offset = light_right(&light) * (radius * 0.5);
        let p = anchor + offset;
        let near_clip = views.near.project_point3(p);
        let far_clip = views.far.project_point3(p);
        let near_xy = near_clip.truncate().length();
        let far_xy = far_clip.truncate().length();
        assert!(near_xy > far_xy, "near={near_xy} far={far_xy}");
        assert!((0. ..=1.).contains(&near_clip.z), "near z={}", near_clip.z);
        assert!((0. ..=1.).contains(&far_clip.z), "far z={}", far_clip.z);
    }

    #[test]
    fn near_matrix_rejects_non_finite_anchor_and_radius() {
        let light = Lighting::default();
        assert_eq!(
            near_matrix(&light, Vec3::NAN, 2., -Vec3::ONE, Vec3::ONE),
            Mat4::IDENTITY
        );
        assert_eq!(
            near_matrix(&light, Vec3::ZERO, f32::NAN, -Vec3::ONE, Vec3::ONE),
            Mat4::IDENTITY
        );
        assert_eq!(
            near_matrix(&light, Vec3::ZERO, -1., -Vec3::ONE, Vec3::ONE),
            Mat4::IDENTITY
        );
    }

    #[test]
    fn near_xy_ignores_distant_caster_outliers() {
        let light = Lighting::default();
        let anchor = Vec3::ZERO;
        let radius = 2.;
        let tight = near_matrix(&light, anchor, radius, -Vec3::splat(1.), Vec3::splat(1.));
        let wide_casters = near_matrix(
            &light,
            anchor,
            radius,
            -Vec3::splat(100.),
            Vec3::splat(100.),
        );
        let p = light_right(&light) * radius;
        let a = tight.project_point3(p).truncate().length();
        let b = wide_casters.project_point3(p).truncate().length();
        assert!((a - b).abs() < 1e-4, "XY extent must stay fixed to radius");
    }

    #[test]
    fn vertical_light_uses_z_up_fallback() {
        let mut light = Lighting::default();
        light.direction = [0., 1., 0.];
        let m = near_matrix(&light, Vec3::new(1., 0., 1.), 3., -Vec3::ONE, Vec3::ONE);
        assert!(m.is_finite());
        let clip = m.project_point3(Vec3::new(1., 0., 1.));
        assert!(clip.x.abs() <= 1.001 && clip.y.abs() <= 1.001);
        assert!((0. ..=1.).contains(&clip.z), "clip.z={}", clip.z);
    }
}

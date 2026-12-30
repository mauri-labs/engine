//! Projected ground shadows, frustum visibility and plant-contact boxes.
//! One sun, the same centimetre height grid as the renderer, and no game types.
use engine_render::{Camera, Entity};

const SUNLIGHT: [f32; 3] = [-0.48, 0.79, 0.37];
const DX: f32 = -SUNLIGHT[0] / SUNLIGHT[1];
const DZ: f32 = -SUNLIGHT[2] / SUNLIGHT[1];
#[cfg(test)]
const GRID: usize = 337 * 193;
const COLOR: [f32; 3] = [0.014, 0.012, 0.023];

fn hypot2(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

fn hypot3(x: f32, y: f32, z: f32) -> f32 {
    (x * x + y * y + z * z).sqrt()
}

pub(crate) fn entity(
    id: String,
    asset: &str,
    position: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
    color: [f32; 4],
) -> Entity {
    Entity {
        id,
        lod: None,
        shape: None,
        asset: Some(asset.to_owned()),
        position,
        scale,
        rotation,
        color,
        visible: true,
        animation: None,
        animation_layers: Vec::new(),
    }
}

/// Unit-spaced, centred, row-major heights in centimetres. The diagonal
/// matches the two triangles used by the terrain collider.
#[derive(Clone, Copy, Default)]
pub struct HeightField<'a> {
    pub samples: &'a [u8],
    pub columns: usize,
}
pub fn ground_at(terrain: HeightField<'_>, x: f32, z: f32) -> f32 {
    let cols = terrain.columns;
    let terrain = terrain.samples;
    if cols < 2 || cols > terrain.len() || !x.is_finite() || !z.is_finite() {
        return 0.;
    }
    let rows = terrain.len() / cols;
    let mid_x = (cols - 1) / 2;
    let mid_z = (rows - 1) / 2;
    if x.abs() >= mid_x as f32 || z.abs() >= mid_z as f32 {
        return 0.;
    }
    let u = x.floor() as isize;
    let v = z.floor() as isize;
    let k = (u + mid_x as isize) as usize + cols * (v + mid_z as isize) as usize;
    let a = x - u as f32;
    let b = z - v as f32;
    let sample = |i: usize| terrain[i] as f32;
    0.01 * if a + b < 1.0 {
        sample(k) * (1.0 - a - b) + sample(k + 1) * a + sample(k + cols) * b
    } else {
        sample(k + cols + 1) * (a + b - 1.0)
            + sample(k + cols) * (1.0 - a)
            + sample(k + 1) * (1.0 - b)
    }
}

fn place(
    id: String,
    asset: &str,
    terrain: HeightField<'_>,
    x: f32,
    z: f32,
    yaw: f32,
    width: f32,
    depth: f32,
    opacity: f32,
    contact: bool,
) -> Entity {
    let ax = (yaw * 0.5).sin();
    let aw = (yaw * 0.5).cos();
    // Tilt the receiving plane to the local bank gradient.
    let mut rx = 0.0;
    let mut rz = 0.0;
    if !terrain.samples.is_empty() {
        rx = -(ground_at(terrain, x, z + 1.0) - ground_at(terrain, x, z - 1.0)) * 0.25;
        rz = (ground_at(terrain, x + 1.0, z) - ground_at(terrain, x - 1.0, z)) * 0.25;
    }
    let inv = 1.0 / (1.0 + rx * rx + rz * rz).sqrt();
    entity(
        id,
        asset,
        [
            x,
            ground_at(terrain, x, z) + if contact { 0.063 } else { 0.058 },
            z,
        ],
        [
            (rx * aw - rz * ax) * inv,
            ax * inv,
            (rz * aw + rx * ax) * inv,
            aw * inv,
        ],
        [width, 1.0, depth],
        [COLOR[0], COLOR[1], COLOR[2], opacity],
    )
}

// Match the atlas transition. Keep the small contact patch throughout, and
// restore the ground projection only as the distant tile takes over.
fn projected_weight(p: [f32; 3], focus: Option<([f32; 3], f32)>) -> f32 {
    let Some((c, radius)) = focus else {
        return 1.0;
    };
    let d = hypot3(p[0] - c[0], p[1] - c[1], p[2] - c[2]) / radius;
    let t = ((d - 0.85) / 0.15).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Cars, wheel contacts and the shared footprint used by scenery.
pub fn car(
    out: &mut Vec<Entity>,
    prefix: &str,
    poses: &[f32; 41],
    size: [f32; 4],
    terrain: HeightField<'_>,
    shadows: bool,
    focus: Option<([f32; 3], f32)>,
    eye: [f32; 3],
    tires: bool,
) {
    let yaw = (-poses[35]).atan2(-poses[37]);
    let [width, length, offset, radius] = size;
    let x = poses[0] + offset * yaw.sin();
    let z = poses[2] + offset * yaw.cos();
    let y = (poses[1] - ground_at(terrain, x, z)).max(0.0);
    let gap = (y - 0.56).max(0.0);
    let elevation = y + 0.14;
    let spread = 1.0 + 0.6_f32.min(0.09 * gap);
    let cross = (DX * yaw.cos() - DZ * yaw.sin()).abs();
    let along = (DX * yaw.sin() + DZ * yaw.cos()).abs();
    let sun_opacity = ((if shadows { 0.64 } else { 0.75 }) / (1.0 + gap * 0.5))
        * projected_weight([poses[0], poses[1], poses[2]], focus);
    if sun_opacity > 0.0 {
        out.push(place(
            format!("{prefix}shade"),
            "shadow-car",
            terrain,
            x + DX * elevation,
            z + DZ * elevation,
            yaw,
            ((width + cross * 0.92) * spread) / 0.76,
            ((length + along * 0.8) * spread) / 0.78,
            sun_opacity,
            false,
        ));
    }
    out.push(place(
        format!("{prefix}underbody"),
        "shadow-car",
        terrain,
        x,
        z,
        yaw,
        width * 1.48,
        length * 1.28,
        0.93 * (-gap * 3.2).exp(),
        true,
    ));
    if !tires {
        return;
    }
    // The chassis may still be near the ground when a single wheel lifts.
    // Use the interpolated hubs and tyre axis, which is invariant to wheel spin.
    let distance = hypot3(eye[0] - poses[0], eye[1] - poses[1], eye[2] - poses[2]);
    if distance >= 24.0 {
        return;
    }
    let fade = ((24.0 - distance) / 10.0).min(1.0);
    for i in 0..4 {
        let k = (i + 1) * 7;
        let x = poses[k];
        let z = poses[k + 2];
        let gap = (poses[k + 1] - radius - ground_at(terrain, x, z)).max(0.0);
        if gap > 0.42 {
            continue;
        }
        let a = poses[k + 3];
        let b = poses[k + 4];
        let c = poses[k + 5];
        let d = poses[k + 6];
        let yaw = (2.0 * (b * d - a * c)).atan2(1.0 - 2.0 * (b * b + c * c));
        out.push(place(
            format!("{prefix}tire-shadow-{i}"),
            "shadow-disc",
            terrain,
            x,
            z,
            yaw,
            radius * 1.88,
            radius * 2.55,
            fade * (-gap * 9.0).exp(),
            true,
        ));
    }
}

/// Orthographic vehicle grounding. A distant camera cannot resolve the
/// separate tread marks. Use one soft, tapered patch per axle instead.
/// Poses follow the same chassis and four hub layout as [car].
pub fn car_overhead(
    out: &mut Vec<Entity>,
    prefix: &str,
    poses: &[f32; 41],
    size: [f32; 4],
    terrain: HeightField<'_>,
    shadows: bool,
    focus: Option<([f32; 3], f32)>,
) {
    let yaw = (-poses[35]).atan2(-poses[37]);
    let (sin, cos) = yaw.sin_cos();
    let [width, length, offset, radius] = size;
    let x = poses[0] + offset * sin;
    let z = poses[2] + offset * cos;
    let y = (poses[1] - ground_at(terrain, x, z)).max(0.);
    let mut clearance = 0.;
    for (name, k) in [("front", 7), ("rear", 21)] {
        let hub_gap =
            |i: usize| (poses[i + 1] - radius - ground_at(terrain, poses[i], poses[i + 2])).max(0.);
        let gap = (hub_gap(k) + hub_gap(k + 7)) * 0.5;
        clearance += gap * 0.5;
        let opacity = 0.88 * (-gap * 5.).exp();
        if opacity < 1. / 255. {
            continue;
        }
        // Keep the soft centre between the axle and the cabin. Each end
        // samples the local bank independently, including on crests.
        let axle_x = (poses[k] + poses[k + 7]) * 0.5;
        let axle_z = (poses[k + 2] + poses[k + 9]) * 0.5;
        let along = ((axle_x - x) * sin + (axle_z - z) * cos).clamp(-length * 0.4, length * 0.4);
        let center = 0.62 * along;
        out.push(place(
            format!("{prefix}contact-{name}"),
            "shadow-disc",
            terrain,
            x + sin * center,
            z + cos * center,
            yaw,
            width * 1.53,
            (length - 2. * center.abs()) * 1.32,
            opacity,
            true,
        ));
    }
    let weight = projected_weight([poses[0], poses[1], poses[2]], focus);
    if weight > 0. {
        // The displaced silhouette softens with lift. Ground contact fades
        // much faster than the directional component.
        let height = y + radius;
        let spread = 1. + (clearance * 0.10).min(0.6);
        let across = (DX * cos - DZ * sin).abs();
        let along = (DX * sin + DZ * cos).abs();
        out.push(place(
            format!("{prefix}shade"),
            // A common soft mask keeps axle contacts and the projection
            // instanced even when transparent draws alternate in depth.
            "shadow-disc",
            terrain,
            x + DX * height,
            z + DZ * height,
            yaw,
            (width + across * radius * 2.) * spread / 0.71,
            (length + along * radius * 2.) * spread / 0.71,
            weight * (if shadows { 0.52 } else { 0.64 }) / (1. + clearance * 0.5),
            false,
        ));
    }
}

pub fn prop(
    out: &mut Vec<Entity>,
    index: usize,
    pos: [f32; 3],
    radius: f32,
    half: f32,
    ring: bool,
    terrain: HeightField<'_>,
    quality: u8,
    detail: bool,
    focus: Option<([f32; 3], f32)>,
) {
    prop_oriented(
        out,
        index,
        pos,
        [0.0, 0.0, 0.0, 1.0],
        radius,
        half,
        ring,
        terrain,
        quality,
        detail,
        focus,
    );
}

fn prop_oriented(
    out: &mut Vec<Entity>,
    index: usize,
    pos: [f32; 3],
    rotation: [f32; 4],
    r: f32,
    half: f32,
    ring: bool,
    terrain: HeightField<'_>,
    quality: u8,
    detail: bool,
    focus: Option<([f32; 3], f32)>,
) {
    let [x, y, z] = pos;
    let h = y - ground_at(terrain, x, z);
    let [a, b, c, d] = rotation;
    // Project the cylinder axis. The projected ring becomes an ellipse when a
    // cookie flips or a barrel rolls. A sphere has no preferred rotation.
    let ux = 2.0 * (a * b - c * d);
    let uy = 1.0 - 2.0 * (a * a + c * c);
    let uz = 2.0 * (b * c + a * d);
    let sphere = half == r;
    let support = if sphere {
        r
    } else {
        uy.abs() * half + (1.0 - uy * uy).max(0.0).sqrt() * r
    };
    let gap = (h - support).max(0.0);
    if h < -support || gap >= 10.0 {
        return;
    }
    let stretch = if sphere { 0.0 } else { half * half - r * r };
    let vx = ux + DX * uy;
    let vz = uz + DZ * uy;
    let xx = r * r * (1.0 + DX * DX) + stretch * vx * vx;
    let zz = r * r * (1.0 + DZ * DZ) + stretch * vz * vz;
    let xz = r * r * (DX * DZ) + stretch * vx * vz;
    let delta = hypot2(xx - zz, 2.0 * xz);
    let yaw = -0.5 * (2.0 * xz).atan2(xx - zz);
    let blur = gap * 0.11;
    let width = ((xx + zz + delta) * 0.5).max(0.001).sqrt();
    let depth = ((xx + zz - delta) * 0.5).max(0.001).sqrt();
    let opacity = ((if quality != 0 { 0.6 } else { 0.76 }) * ((10.0 - gap) * 0.4).min(1.0))
        / (1.0 + gap * 0.36)
        * projected_weight(pos, focus);
    let asset = if ring { "shadow-ring" } else { "shadow-disc" };
    if opacity > 0.0 {
        out.push(place(
            format!("load-shadow{index}"),
            asset,
            terrain,
            x + DX * h,
            z + DZ * h,
            yaw,
            ((width + blur) * 2.0) / 0.74,
            ((depth + blur) * 2.0) / 0.74,
            opacity,
            false,
        ));
    }
    if gap > 1.7 || !detail {
        return;
    }
    let contact_radius = if sphere { 0.68 * r } else { r };
    // Local contact darkening remains directly under the body.
    let edge = hypot2(uy * r, hypot2(ux, uz) * half);
    out.push(place(
        format!("load-contact{index}"),
        asset,
        terrain,
        x,
        z,
        ux.atan2(uz),
        contact_radius * 2.7,
        (if sphere { contact_radius } else { edge }) * 2.7,
        0.72 * (-gap * 3.6).exp(),
        true,
    ));
}

/// Keep a margin for shadows and near-plane crossings. Cameras use world up.
pub fn visible(camera: &Camera, aspect: f32, pos: [f32; 3], radius: f32) -> bool {
    let [x, y, z] = camera.eye;
    let [tx, ty, tz] = camera.target;
    let fov = camera.fov;
    let ortho_height = camera.ortho_height.unwrap_or_default();
    let dx = tx - x;
    let dy = ty - y;
    let dz = tz - z;
    let horizontal = hypot2(dx, dz);
    if horizontal < 1e-6 || aspect == 0.0 || aspect.is_nan() {
        return true;
    }
    let rx = -dz / horizontal;
    let rz = dx / horizontal;
    let len = hypot2(horizontal, dy);
    let pitch = dy / len;
    let flat = horizontal / len;
    let half = ortho_height / 2.0;
    let slope = if half != 0.0 {
        0.0
    } else {
        (fov * std::f32::consts::PI / 360.0).tan()
    };
    let pad = hypot2(1.0, slope * aspect.max(1.0));
    let u = pos[0] - x;
    let v = pos[1] - y;
    let w = pos[2] - z;
    let forward = u * rz - w * rx;
    let depth = forward * flat + v * pitch;
    if depth < -radius {
        return false;
    }
    let h = half + slope * depth.max(0.0);
    (u * rx + w * rz).abs() <= h * aspect + radius * pad
        && (v * flat - forward * pitch).abs() <= h + radius * pad
}

/// Match the projected chassis and its longitudinal offset, not its wheels.
/// Upright plants can reappear immediately behind the bumper.
pub fn contact_boxes(cars: &[([f32; 41], [f32; 4])]) -> Vec<f32> {
    let mut buffer = Vec::with_capacity(cars.len() * 8);
    contact_boxes_into(&mut buffer, cars);
    buffer
}

/// Refill retained contact storage, including the empty scene.
pub fn contact_boxes_into(buffer: &mut Vec<f32>, cars: &[([f32; 41], [f32; 4])]) {
    buffer.clear();
    for (poses, size) in cars {
        let [width, length, offset, _] = *size;
        let len = hypot2(poses[35], poses[37]);
        if len < 0.001 {
            continue;
        }
        let cos = -poses[37] / len;
        let sin = -poses[35] / len;
        buffer.extend_from_slice(&[
            poses[0] + offset * sin,
            poses[1],
            poses[2] + offset * cos,
            1.2,
            cos,
            -sin,
            width * 0.5 + 0.035,
            length * 0.5 + 0.05,
        ]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera(eye: [f32; 3], target: [f32; 3], fov: f32, ortho: f32) -> Camera {
        Camera {
            eye,
            target,
            fov,
            ortho_height: Some(ortho),
            ortho_min_width: None,
        }
    }

    fn pose() -> [f32; 41] {
        let mut p = [0.0; 41];
        p[37] = -1.0;
        p
    }

    fn close(a: f32, b: f32) {
        assert!((a - b).abs() < 2e-4, "{a} != {b}");
    }

    #[test]
    fn empty_terrain_is_flat_and_the_grid_interpolates_centimetres() {
        assert_eq!(ground_at(HeightField::default(), 2.2, 3.6), 0.0);
        assert_eq!(GRID, 337 * 193);
        close(DX, 0.48 / 0.79);
        close(DZ, -0.37 / 0.79);
        let mut grid = vec![0u8; GRID];
        // x=2.2, z=3.6 sits in cell (2, 3) with a=0.2, b=0.6, so a+b<1.
        let k = 2 + 168 + 337 * (3 + 96);
        grid[k] = 10;
        grid[k + 1] = 40;
        grid[k + 337] = 70;
        close(
            ground_at(
                HeightField {
                    samples: &grid,
                    columns: 337,
                },
                2.2,
                3.6,
            ),
            0.01 * (10.0 * 0.2 + 40.0 * 0.2 + 70.0 * 0.6),
        );
        let flat = vec![30u8; GRID];
        close(
            ground_at(
                HeightField {
                    samples: &flat,
                    columns: 337,
                },
                2.2,
                3.6,
            ),
            0.3,
        );
        assert_eq!(
            ground_at(
                HeightField {
                    samples: &flat,
                    columns: 337
                },
                168.0,
                0.0
            ),
            0.0
        );
    }

    #[test]
    fn car_silhouettes_fit_the_model_turn_and_follow_bank_height() {
        let grid = vec![30u8; GRID];
        let mut p = pose();
        p[1] = 0.86;
        let mut out = Vec::new();
        car(
            &mut out,
            "rival-",
            &p,
            [1.87, 4.1, 0.0, 0.31],
            HeightField {
                samples: &grid,
                columns: 337,
            },
            true,
            None,
            [0.0, 2.0, 8.0],
            false,
        );
        assert_eq!(out[0].id, "rival-shade");
        assert_eq!(out[1].id, "rival-underbody");
        assert!(out[1].position[1] > 0.3);
        assert!(out[0].position[0] > out[1].position[0]);
        let under = [out[1].scale[0], out[1].scale[2]];
        out.clear();
        car(
            &mut out,
            "",
            &p,
            [1.95, 4.4, 0.1, 0.32],
            HeightField {
                samples: &grid,
                columns: 337,
            },
            true,
            None,
            [0.0, 2.0, 8.0],
            false,
        );
        assert_ne!([out[1].scale[0], out[1].scale[2]], under);
        p[35] = 1.0;
        p[37] = 0.0;
        p[1] += 2.0;
        let shade_rot = out[0].rotation;
        out.clear();
        car(
            &mut out,
            "",
            &p,
            [1.87, 4.1, 0.0, 0.31],
            HeightField {
                samples: &grid,
                columns: 337,
            },
            true,
            None,
            [0.0, 2.0, 8.0],
            false,
        );
        assert_ne!(out[0].rotation, shade_rot);
        assert!(out[1].color[3] < 0.02);
    }

    #[test]
    fn tyre_contact_lifts_with_suspension_and_fades_out_at_distance() {
        let mut p = pose();
        for i in 0..4 {
            let k = (i + 1) * 7;
            p[k + 1] = 0.3;
            p[k + 6] = 1.0;
        }
        p[8] = 1.0;
        let mut out = Vec::new();
        car(
            &mut out,
            "t-",
            &p,
            [1.87, 4.1, 0.0, 0.3],
            HeightField::default(),
            true,
            None,
            [1.0, 4.0, 5.0],
            true,
        );
        let tires: Vec<_> = out
            .iter()
            .map(|e| e.id.as_str())
            .filter(|s| s.contains("tire"))
            .collect();
        assert_eq!(
            tires,
            ["t-tire-shadow-1", "t-tire-shadow-2", "t-tire-shadow-3"]
        );
        out.clear();
        car(
            &mut out,
            "t-",
            &p,
            [1.87, 4.1, 0.0, 0.3],
            HeightField::default(),
            true,
            None,
            [30.0, 1.0, 1.0],
            true,
        );
        assert!(out.iter().all(|e| !e.id.contains("tire")));
    }

    #[test]
    fn near_shadows_keep_contacts_and_hand_projections_to_the_far_tile() {
        let mut p = pose();
        p[1] = 0.56;
        let mut out = Vec::new();
        car(
            &mut out,
            "",
            &p,
            [1.87, 4.1, 0.0, 0.31],
            HeightField::default(),
            true,
            Some(([0.0, p[1], 0.0], 24.0)),
            [0.0, 2.0, 8.0],
            false,
        );
        assert_eq!(
            out.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["underbody"]
        );
        out.clear();
        car(
            &mut out,
            "",
            &p,
            [1.87, 4.1, 0.0, 0.31],
            HeightField::default(),
            true,
            Some(([25.0, p[1], 0.0], 24.0)),
            [0.0, 2.0, 8.0],
            false,
        );
        assert_eq!(
            out.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["shade", "underbody"]
        );
        let far = out[0].color[3];
        out.clear();
        car(
            &mut out,
            "",
            &p,
            [1.87, 4.1, 0.0, 0.31],
            HeightField::default(),
            true,
            Some(([22.2, p[1], 0.0], 24.0)),
            [0.0, 2.0, 8.0],
            false,
        );
        close(out[0].color[3], far / 2.0);
        out.clear();
        prop(
            &mut out,
            0,
            [1.0, 1.0, 1.0],
            1.0,
            1.0,
            false,
            HeightField::default(),
            2,
            true,
            Some(([0.0, 0.0, 0.0], 24.0)),
        );
        assert_eq!(
            out.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["load-contact0"]
        );
    }

    #[test]
    fn launched_berry_separates_from_contact_and_a_cookie_thins_on_edge() {
        let mut out = Vec::new();
        prop(
            &mut out,
            0,
            [0.0, 1.0, 0.0],
            1.0,
            1.0,
            false,
            HeightField::default(),
            2,
            true,
            None,
        );
        close(out[0].position[0], DX);
        close(out[0].position[2], DZ);
        assert_eq!(out[1].position[0], 0.0);
        let near = out[0].color[3];
        out.clear();
        prop(
            &mut out,
            0,
            [0.0, 4.0, 0.0],
            1.0,
            1.0,
            false,
            HeightField::default(),
            2,
            true,
            None,
        );
        assert_eq!(out.len(), 1);
        assert!(out[0].color[3] < near);
        close(out[0].position[0], DX * 4.0);
        out.clear();
        prop(
            &mut out,
            0,
            [0.0, 12.0, 0.0],
            1.0,
            1.0,
            false,
            HeightField::default(),
            2,
            true,
            None,
        );
        assert!(out.is_empty());
        let mut flat = Vec::new();
        prop(
            &mut flat,
            1,
            [0.0, 0.15, 0.0],
            1.0,
            0.15,
            false,
            HeightField::default(),
            2,
            true,
            None,
        );
        let mut tilted = Vec::new();
        prop_oriented(
            &mut tilted,
            1,
            [0.0, 1.0, 0.0],
            [
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
            ],
            1.0,
            0.15,
            false,
            HeightField::default(),
            2,
            true,
            None,
        );
        assert!(tilted[0].scale[2] < flat[0].scale[2]);
        assert!(tilted[1].scale[2] < flat[1].scale[2]);
    }

    #[test]
    fn visibility_rejects_small_off_screen_instances() {
        let top = camera([0.0, 10.0, 1.0], [0.0, 0.0, 0.0], 60.0, 10.0);
        assert!(visible(&top, 1.0, [0.0, 0.0, 0.0], 1.0));
        assert!(!visible(&top, 1.0, [-8.0, 0.0, 0.0], 1.0));
        assert!(visible(&top, 2.0, [-8.0, 0.0, 0.0], 1.0));
        let chase = camera([0.0, 2.0, 0.0], [1.0, 2.0, 0.0], 60.0, 0.0);
        assert!(visible(&chase, 1.0, [9.0, 2.0, 0.0], 1.0));
        assert!(!visible(&chase, 1.0, [9.0, 2.0, 10.0], 1.0));
        assert!(!visible(&chase, 1.0, [-9.0, 2.0, 0.0], 1.0));
    }

    #[test]
    fn plant_contact_follows_offset_and_heading() {
        let mut p = pose();
        p[35] = 1.0;
        p[37] = 0.0;
        let mut b = pose();
        b[2] = 10.0;
        let both = contact_boxes(&[(p, [2.0, 4.0, 0.25, 0.31]), (b, [1.8, 4.8, -0.25, 0.3])]);
        let expect = [
            -0.25, 0.0, 0.0, 1.2, 0.0, 1.0, 1.035, 2.05, 0.0, 0.0, 9.75, 1.2, 1.0, 0.0, 0.935, 2.45,
        ];
        assert_eq!(both.len(), 16);
        for (got, want) in both.iter().zip(expect) {
            close(*got, want);
        }
        assert_eq!(contact_boxes(&[(b, [1.8, 4.8, -0.25, 0.3])]).len(), 8);
        let mut flat = pose();
        flat[35] = 0.0;
        flat[37] = 0.0;
        assert!(contact_boxes(&[(flat, [2.0, 4.0, 0.0, 0.3])]).is_empty());
    }
}

#[test]
fn overhead_contacts_follow_each_axle_and_yield_to_the_atlas() {
    let mut p = [0.; 41];
    p[37] = -1.;
    p[1] = 0.55;
    for k in [7, 14, 21, 28] {
        p[k + 1] = if k < 21 { 0.3 } else { 1.6 };
        p[k + 2] = if k < 21 { -1.3 } else { 1.3 };
    }
    let mut out = Vec::new();
    let size = [1.8, 4.2, 0.1, 0.3];
    car_overhead(
        &mut out,
        "a-",
        &p,
        size,
        HeightField::default(),
        true,
        Some(([0.; 3], 24.)),
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, "a-contact-front");
    assert!(out[0].position[2] < 0.);
    p[22] = 0.3;
    p[29] = 0.3;
    out.clear();
    car_overhead(
        &mut out,
        "a-",
        &p,
        size,
        HeightField::default(),
        false,
        None,
    );
    assert_eq!(out.len(), 3);
    assert!(out[1].position[2] > 0.);
    assert!(out[2].position[0] > 0. && out[2].position[2] < 0.);
}

#[test]
fn overhead_cascade_fade_changes_only_the_sun_projection() {
    let mut p = [0.; 41];
    p[37] = -1.;
    let mut previous = 0.;
    for distance in [0., 44., 46., 48., 50., 52., 54.] {
        let mut out = Vec::new();
        car_overhead(
            &mut out,
            "",
            &p,
            [1.8, 4., 0., 0.3],
            HeightField::default(),
            true,
            Some(([distance, 0., 0.], 52.)),
        );
        assert_eq!(out[0].id, "contact-front");
        assert_eq!(out[1].id, "contact-rear");
        assert_eq!(out[0].color[3], 0.88);
        let opacity = out.get(2).map_or(0., |shade| shade.color[3]);
        assert!(opacity >= previous);
        if distance <= 44. {
            assert_eq!(out.len(), 2);
        }
        if distance >= 52. {
            assert_eq!(opacity, 0.52);
        }
        previous = opacity;
    }
}

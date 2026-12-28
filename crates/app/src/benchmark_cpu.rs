//! Fixed CPU probe: integrate, rotate, project, and cull a 3k-object scene.
use glam::{Mat4, Quat, Vec3};
use std::hint::black_box;

const OBJECTS: usize = 3_000;
const COLS: usize = 60;
const STEPS: usize = 4;
const WARMUP: u32 = 1;
const DT: f32 = 1.0 / 60.0;
const HALF: Vec3 = Vec3::new(0.35, 0.35, 0.35);
const CORNERS: [Vec3; 8] = [
    Vec3::new(-0.35, -0.35, -0.35),
    Vec3::new(0.35, -0.35, -0.35),
    Vec3::new(-0.35, 0.35, -0.35),
    Vec3::new(0.35, 0.35, -0.35),
    Vec3::new(-0.35, -0.35, 0.35),
    Vec3::new(0.35, -0.35, 0.35),
    Vec3::new(-0.35, 0.35, 0.35),
    Vec3::new(0.35, 0.35, 0.35),
];

fn mix(h: u32, x: u32) -> u32 {
    h.rotate_left(5).wrapping_add(x).wrapping_mul(0x9e37_79b9)
}

fn scene(phase: f32) -> (u32, u32) {
    let view = Mat4::look_at_rh(Vec3::new(0.0, 6.0, 14.0), Vec3::new(0.0, 1.0, 0.0), Vec3::Y);
    let proj = Mat4::perspective_rh(1.047_197_6, 16.0 / 9.0, 0.1, 90.0);
    let vp = proj * view;
    let spin = Quat::from_rotation_x(0.011) * Quat::from_rotation_y(0.017);
    let mut checksum = 0x811c_9dc5;
    let mut visible = 0u32;
    for i in 0..OBJECTS {
        let u = i as f32 + phase;
        let mut p = Vec3::new(
            ((i % COLS) as f32 - 29.5) * 0.72,
            0.4 + (u * 0.017).sin().abs(),
            ((i / COLS) as f32 - 24.5) * 0.72,
        );
        let mut v = Vec3::new(
            (u * 0.013).cos() * 0.8,
            (u * 0.021).sin() * 0.3,
            (u * 0.019).sin() * 0.8,
        );
        let mut q = Quat::from_rotation_y(u * 0.031);
        for _ in 0..STEPS {
            v.y -= 9.81 * DT;
            p += v * DT;
            if p.y < HALF.y {
                p.y = HALF.y;
                v.y = -v.y * 0.35;
            }
            q = (spin * q).normalize();
        }
        let model = Mat4::from_rotation_translation(q, p);
        let mut ndc_min = Vec3::splat(f32::INFINITY);
        let mut ndc_max = Vec3::splat(f32::NEG_INFINITY);
        let mut in_front = false;
        for corner in CORNERS {
            let clip = vp * model.transform_point3(corner).extend(1.0);
            checksum = mix(checksum, clip.x.to_bits() ^ clip.w.to_bits());
            if clip.w > 1e-5 {
                in_front = true;
                let ndc = clip.truncate() / clip.w;
                ndc_min = ndc_min.min(ndc);
                ndc_max = ndc_max.max(ndc);
                checksum = mix(checksum, ndc.z.to_bits());
            }
        }
        let shown = in_front
            && ndc_max.x >= -1.0
            && ndc_min.x <= 1.0
            && ndc_max.y >= -1.0
            && ndc_min.y <= 1.0
            && ndc_max.z >= -1.0
            && ndc_min.z <= 1.0;
        if shown {
            visible += 1;
        }
        checksum = mix(checksum, p.x.to_bits() ^ visible);
    }
    (checksum, visible)
}

fn median3(a: f64, b: f64, c: f64) -> f64 {
    a.min(b).max(a.max(b).min(c))
}

fn sample_ms() -> f64 {
    let t0 = super::now_ms();
    black_box(scene(t0.fract() as f32).0);
    super::now_ms() - t0
}

/// Median of three timed scene runs after a short fixed warmup.
pub(super) fn cpu_ms() -> f64 {
    for _ in 0..WARMUP {
        black_box(scene(0.).0);
    }
    median3(sample_ms(), sample_ms(), sample_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_is_deterministic() {
        let a = scene(0.);
        assert_eq!(a, scene(0.));
        assert_ne!(a.0, 0);
        assert!(a.1 > 0 && a.1 < OBJECTS as u32);
    }

    #[test]
    fn median_picks_middle_sample() {
        assert_eq!(median3(0.4, 1.2, 0.7), 0.7);
        assert_eq!(median3(1.5, 0.2, 0.9), 0.9);
        assert_eq!(median3(0.3, 0.3, 1.1), 0.3);
    }
}

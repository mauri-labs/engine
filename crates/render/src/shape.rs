use super::asset::{Primitive, Vertex};
use glam::Vec3;
fn v(p: Vec3, n: Vec3, uv: [f32; 2]) -> Vertex {
    Vertex {
        position: p.to_array(),
        normal: n.to_array(),
        uv,
        atlas_uv:[-1.;2],
        color: [1.; 4],
        weights: [0.; 4],
        joints: [0; 4],
    }
}
pub fn cube() -> Primitive {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for (n, u, t) in [
        (Vec3::X, -Vec3::Z, Vec3::Y),
        (-Vec3::X, Vec3::Z, Vec3::Y),
        (Vec3::Y, Vec3::X, -Vec3::Z),
        (-Vec3::Y, Vec3::X, Vec3::Z),
        (Vec3::Z, Vec3::X, Vec3::Y),
        (-Vec3::Z, -Vec3::X, Vec3::Y),
    ] {
        let a = vertices.len() as u32;
        for (x, y) in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
            vertices.push(v(
                (n + u * x + t * y) * 0.5,
                n,
                [(x + 1.) * 0.5, (1. - y) * 0.5],
            ));
        }
        indices.extend([a, a + 1, a + 2, a, a + 2, a + 3]);
    }
    Primitive {
        vertices,
        indices,
        material: 0,
    }
}
pub fn sphere() -> Primitive {
    const R: u32 = 16;
    const C: u32 = 24;
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for row in 0..=R {
        let a = row as f32 / R as f32 * std::f32::consts::PI;
        for col in 0..=C {
            let b = col as f32 / C as f32 * std::f32::consts::TAU;
            let n = Vec3::new(a.sin() * b.cos(), a.cos(), a.sin() * b.sin());
            vertices.push(v(
                n * 0.5,
                n,
                [col as f32 / C as f32, row as f32 / R as f32],
            ));
            if row < R && col < C {
                let i = row * (C + 1) + col;
                indices.extend([i, i + 1, i + C + 1, i + 1, i + C + 2, i + C + 1]);
            }
        }
    }
    Primitive {
        vertices,
        indices,
        material: 0,
    }
}

fn push_tri(indices: &mut Vec<u32>, a: u32, b: u32, c: u32) {
    indices.extend([a, b, c]);
}

/// Axis-aligned box with the given local half-extents.
pub(super) fn box_half(half: Vec3) -> Primitive {
    let mut primitive = cube();
    for vertex in &mut primitive.vertices {
        vertex.position[0] *= half.x * 2.;
        vertex.position[1] *= half.y * 2.;
        vertex.position[2] *= half.z * 2.;
    }
    primitive
}

/// Wheel cylinder along local X. Segment count stays small so four wheels fit the car budget.
pub(super) fn cylinder_x(radius: f32, half_width: f32, segments: u32) -> Primitive {
    let segments = segments.max(6);
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let ring = |x: f32, vertices: &mut Vec<Vertex>| {
        let start = vertices.len() as u32;
        for i in 0..segments {
            let a = i as f32 / segments as f32 * std::f32::consts::TAU;
            let (s, c) = a.sin_cos();
            vertices.push(v(
                Vec3::new(x, c * radius, s * radius),
                Vec3::new(0., c, s),
                [i as f32 / segments as f32, (x / half_width.max(1e-6) + 1.) * 0.5],
            ));
        }
        start
    };
    let left = ring(-half_width, &mut vertices);
    let right = ring(half_width, &mut vertices);
    for i in 0..segments {
        let n = (i + 1) % segments;
        let a = left + i;
        let b = left + n;
        let c = right + n;
        let d = right + i;
        push_tri(&mut indices, a, d, c);
        push_tri(&mut indices, a, c, b);
    }
    let left_cap = vertices.len() as u32;
    vertices.push(v(Vec3::new(-half_width, 0., 0.), -Vec3::X, [0.5, 0.5]));
    let right_cap = vertices.len() as u32;
    vertices.push(v(Vec3::new(half_width, 0., 0.), Vec3::X, [0.5, 0.5]));
    for i in 0..segments {
        let n = (i + 1) % segments;
        push_tri(&mut indices, left_cap, left + n, left + i);
        push_tri(&mut indices, right_cap, right + i, right + n);
    }
    Primitive {
        vertices,
        indices,
        material: 0,
    }
}

/// Conservative tapered multi-section hull. Length follows local Z, width X, height Y.
pub(super) fn hull(half: Vec3) -> Primitive {
    const STATIONS: [(f32, f32, f32); 6] = [
        (-1.00, 0.78, 0.52),
        (-0.58, 0.96, 0.90),
        (-0.12, 1.00, 1.00),
        (0.38, 1.00, 0.98),
        (0.72, 0.92, 0.80),
        (1.00, 0.74, 0.50),
    ];
    const SIDES: usize = 8;
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for &(z, width, height) in &STATIONS {
        for side in 0..SIDES {
            let a = side as f32 / SIDES as f32 * std::f32::consts::TAU;
            let (s, c) = a.sin_cos();
            let p = Vec3::new(c * half.x * width, s * half.y * height, z * half.z);
            let n = Vec3::new(c / half.x.max(1e-6), s / half.y.max(1e-6), 0.).normalize_or_zero();
            vertices.push(v(p, n, [side as f32 / SIDES as f32, (z + 1.) * 0.5]));
        }
    }
    for station in 0..STATIONS.len() - 1 {
        let a0 = (station * SIDES) as u32;
        let b0 = ((station + 1) * SIDES) as u32;
        for side in 0..SIDES as u32 {
            let n = (side + 1) % SIDES as u32;
            push_tri(&mut indices, a0 + side, a0 + n, b0 + n);
            push_tri(&mut indices, a0 + side, b0 + n, b0 + side);
        }
    }
    let rear = vertices.len() as u32;
    vertices.push(v(Vec3::new(0., 0., -half.z), -Vec3::Z, [0.5, 0.]));
    let nose = vertices.len() as u32;
    vertices.push(v(Vec3::new(0., 0., half.z), Vec3::Z, [0.5, 1.]));
    let last = ((STATIONS.len() - 1) * SIDES) as u32;
    for side in 0..SIDES as u32 {
        let n = (side + 1) % SIDES as u32;
        push_tri(&mut indices, rear, n, side);
        push_tri(&mut indices, nose, last + side, last + n);
    }
    Primitive {
        vertices,
        indices,
        material: 0,
    }
}

fn append_translated(dst: &mut Primitive, src: Primitive, offset: Vec3) {
    let base = dst.vertices.len() as u32;
    for mut vertex in src.vertices {
        vertex.position[0] += offset.x;
        vertex.position[1] += offset.y;
        vertex.position[2] += offset.z;
        dst.vertices.push(vertex);
    }
    dst.indices
        .extend(src.indices.into_iter().map(|index| index + base));
}

/// Hull plus four wheel cylinders in entity-local space. Built as one shadow mesh.
pub(super) fn car(
    hull_half: Vec3,
    wheel_radius: f32,
    wheel_half_width: f32,
    hubs: [Vec3; 4],
) -> Primitive {
    let mut primitive = hull(hull_half);
    for hub in hubs {
        append_translated(
            &mut primitive,
            cylinder_x(wheel_radius, wheel_half_width, 10),
            hub,
        );
    }
    primitive
}

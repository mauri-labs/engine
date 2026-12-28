//! Compact position-only rigid shadow batching for multi-primitive glTF meshes.
use crate::asset::Primitive;
use glam::Vec3;
use std::mem::size_of;
use wgpu::util::DeviceExt;

const MAX_BATCH_BYTES: usize = 16 * 1024 * 1024;
const POSITION_STRIDE: usize = size_of::<[f32; 3]>();
const INDEX_STRIDE: usize = size_of::<u32>();

pub(super) enum Depth {
    Single,
    Member,
    Batch(Box<Batch>),
}

pub(super) struct Batch {
    pub(super) v: wgpu::Buffer,
    pub(super) i: wgpu::Buffer,
    pub(super) n: u32,
    pub(super) center: Vec3,
    pub(super) half: Vec3,
}

struct Packed {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    center: Vec3,
    half: Vec3,
    first: usize,
}

fn combined_bytes(vertices: usize, indices: usize) -> Option<usize> {
    vertices
        .checked_mul(POSITION_STRIDE)?
        .checked_add(indices.checked_mul(INDEX_STRIDE)?)
}

fn pack(primitives: &[Primitive], eligible: &[bool]) -> Option<Packed> {
    if primitives.len() != eligible.len() {
        return None;
    }
    let mut first = None;
    let mut count = 0usize;
    let mut total_vertices = 0usize;
    let mut total_indices = 0usize;
    for (index, (p, &ok)) in primitives.iter().zip(eligible).enumerate() {
        if !ok {
            continue;
        }
        if p.vertices.is_empty() || p.indices.is_empty() || p.indices.len() % 3 != 0 {
            return None;
        }
        if p.indices.iter().any(|&i| i as usize >= p.vertices.len()) {
            return None;
        }
        if first.is_none() {
            first = Some(index);
        }
        count += 1;
        total_vertices = total_vertices.checked_add(p.vertices.len())?;
        total_indices = total_indices.checked_add(p.indices.len())?;
        if combined_bytes(total_vertices, total_indices)? > MAX_BATCH_BYTES {
            return None;
        }
    }
    if count < 2 {
        return None;
    }
    if u32::try_from(total_vertices).is_err() || u32::try_from(total_indices).is_err() {
        return None;
    }
    let mut positions = Vec::with_capacity(total_vertices);
    let mut indices = Vec::with_capacity(total_indices);
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for (p, &ok) in primitives.iter().zip(eligible) {
        if !ok {
            continue;
        }
        let base = positions.len() as u32;
        for v in &p.vertices {
            let pos = Vec3::from(v.position);
            if !pos.is_finite() {
                return None;
            }
            lo = lo.min(pos);
            hi = hi.max(pos);
            positions.push(v.position);
        }
        indices.extend(p.indices.iter().map(|&i| base + i));
    }
    let center = lo * 0.5 + hi * 0.5;
    let half = hi * 0.5 - lo * 0.5;
    if !center.is_finite() || !half.is_finite() {
        return None;
    }
    Some(Packed {
        positions,
        indices,
        center,
        half,
        first: first?,
    })
}

pub(super) fn build(
    device: &wgpu::Device,
    primitives: &[Primitive],
    eligible: &[bool],
) -> Vec<Depth> {
    let Some(packed) = pack(primitives, eligible) else {
        return (0..primitives.len()).map(|_| Depth::Single).collect();
    };
    let v = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("Depth batch vertices"),
        contents: bytemuck::cast_slice(&packed.positions),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let i = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("Depth batch indices"),
        contents: bytemuck::cast_slice(&packed.indices),
        usage: wgpu::BufferUsages::INDEX,
    });
    let mut batch = Some(Box::new(Batch {
        v,
        i,
        n: packed.indices.len() as u32,
        center: packed.center,
        half: packed.half,
    }));
    eligible
        .iter()
        .enumerate()
        .map(|(index, &ok)| {
            if !ok {
                Depth::Single
            } else if index == packed.first {
                Depth::Batch(batch.take().expect("first eligible primitive"))
            } else {
                Depth::Member
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asset::Vertex;

    fn vertex(position: [f32; 3]) -> Vertex {
        Vertex {
            position,
            normal: [0., 1., 0.],
            uv: [0., 0.],
            color: [1.; 4],
            joints: [0; 4],
            weights: [0.; 4],
            atlas_uv: [-1.; 2],
        }
    }

    fn primitive(positions: &[[f32; 3]], indices: &[u32]) -> Primitive {
        Primitive {
            vertices: positions.iter().copied().map(vertex).collect(),
            indices: indices.to_vec(),
            material: 0,
        }
    }

    #[test]
    fn merges_only_eligible_primitives_with_exact_remapped_indices_and_bounds() {
        let skipped_before = primitive(
            &[[100., 100., 100.], [101., 100., 100.], [100., 101., 100.]],
            &[0, 1, 2],
        );
        let first_ok = primitive(
            &[[-2., 0., 1.], [0., 0., 1.], [0., 4., 1.], [-2., 4., 1.]],
            &[2, 1, 0, 0, 3, 2],
        );
        let skipped_middle = primitive(
            &[[-200., -50., 0.], [-199., -50., 0.], [-200., -49., 0.]],
            &[0, 1, 2],
        );
        let second_ok = primitive(&[[2., -2., -3.], [4., 2., 5.], [1., 0., 0.]], &[1, 0, 2]);
        let primitives = [skipped_before, first_ok, skipped_middle, second_ok];
        let eligible = [false, true, false, true];

        let packed = pack(&primitives, &eligible).expect("batch should pack");
        assert_eq!(packed.first, 1);
        assert_eq!(packed.positions.len(), 7);
        assert_eq!(packed.indices, vec![2, 1, 0, 0, 3, 2, 5, 4, 6]);

        let expected_positions: Vec<[f32; 3]> = primitives[1]
            .indices
            .iter()
            .map(|&i| primitives[1].vertices[i as usize].position)
            .chain(
                primitives[3]
                    .indices
                    .iter()
                    .map(|&i| primitives[3].vertices[i as usize].position),
            )
            .collect();
        let actual_positions: Vec<[f32; 3]> = packed
            .indices
            .iter()
            .map(|&i| packed.positions[i as usize])
            .collect();
        assert_eq!(actual_positions, expected_positions);

        // Combined AABB across eligible primitives only: lo=(-2,-2,-3), hi=(4,4,5).
        assert_eq!(packed.center, Vec3::new(1., 1., 1.));
        assert_eq!(packed.half, Vec3::new(3., 3., 4.));
    }

    #[test]
    fn requires_at_least_two_eligible_and_matching_mask() {
        let tri = primitive(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]], &[0, 1, 2]);
        assert!(pack(&[], &[]).is_none());
        assert!(pack(&[tri.clone()], &[true]).is_none());
        assert!(pack(&[tri.clone(), tri.clone()], &[true, false]).is_none());
        assert!(pack(&[tri.clone(), tri.clone()], &[true]).is_none());
        assert!(pack(&[tri.clone(), tri.clone()], &[true, true, true]).is_none());
        assert!(pack(&[tri.clone(), tri], &[true, true]).is_some());
    }

    #[test]
    fn rejects_invalid_eligible_but_ignores_invalid_ineligible() {
        let valid = primitive(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]], &[0, 1, 2]);
        let empty_verts = primitive(&[], &[0, 1, 2]);
        let empty_idx = primitive(&[[0., 0., 0.]], &[]);
        let non_tri = primitive(&[[0., 0., 0.], [1., 0., 0.]], &[0, 1]);
        let out_of_bounds = primitive(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]], &[0, 1, 3]);
        let non_finite = primitive(&[[f32::NAN, 0., 0.], [1., 0., 0.], [0., 1., 0.]], &[0, 1, 2]);

        for bad in [empty_verts, empty_idx, non_tri, out_of_bounds, non_finite] {
            assert!(pack(&[valid.clone(), bad.clone()], &[true, true]).is_none());
            assert!(pack(&[valid.clone(), bad, valid.clone()], &[true, false, true]).is_some());
        }
    }

    #[test]
    fn enforces_16_mib_combined_size_cap() {
        assert_eq!(POSITION_STRIDE, 12);
        assert_eq!(INDEX_STRIDE, 4);
        assert_eq!(combined_bytes(1, 0), Some(12));
        assert_eq!(combined_bytes(0, 1), Some(4));

        // Two 1-vertex primitives (24 bytes of positions) + indices right at/over 16 MiB.
        let max_indices = (MAX_BATCH_BYTES - 2 * POSITION_STRIDE) / INDEX_STRIDE;
        let per_prim = (max_indices / 2) - ((max_indices / 2) % 3);
        let at_cap = [
            primitive(&[[0., 0., 0.]], &vec![0; per_prim]),
            primitive(&[[1., 0., 0.]], &vec![0; per_prim]),
        ];
        assert!(combined_bytes(2, per_prim * 2).unwrap() <= MAX_BATCH_BYTES);
        let packed = pack(&at_cap, &[true, true]).expect("exact cap should fit");
        assert_eq!(packed.positions.len(), 2);
        assert_eq!(packed.indices.len(), per_prim * 2);

        let over_cap = [
            primitive(&[[0., 0., 0.]], &vec![0; per_prim + 3]),
            primitive(&[[1., 0., 0.]], &vec![0; per_prim + 3]),
        ];
        assert!(combined_bytes(2, (per_prim + 3) * 2).unwrap() > MAX_BATCH_BYTES);
        assert!(pack(&over_cap, &[true, true]).is_none());
    }
}

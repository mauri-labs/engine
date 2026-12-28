//! Checked little-endian mesh pages. Decode stays on the CPU.
use crate::asset::{Primitive, Vertex};

const MAGIC: u32 = 0x3147_504d;
const MAX_PAYLOAD: usize = 32 * 1024 * 1024;
const MAX_PRIMITIVES: u32 = 256;
const VERTEX_FLOATS: usize = 14;
const VERTEX_STRIDE: usize = VERTEX_FLOATS * 4;

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(n)
            .ok_or_else(|| "Mesh page is truncated".to_string())?;
        if end > self.bytes.len() {
            return Err("Mesh page is truncated".into());
        }
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
    }
}

fn read_vertex(raw: &[u8]) -> Result<Vertex, String> {
    let mut f = [0f32; VERTEX_FLOATS];
    for (i, slot) in f.iter_mut().enumerate() {
        let o = i * 4;
        *slot = f32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
        if !slot.is_finite() {
            return Err("Mesh page contains a non-finite vertex attribute".into());
        }
    }
    Ok(Vertex {
        position: [f[0], f[1], f[2]],
        normal: [f[3], f[4], f[5]],
        uv: [f[6], f[7]],
        color: [f[8], f[9], f[10], f[11]],
        joints: [0; 4],
        weights: [0.; 4],
        atlas_uv: [f[12], f[13]],
    })
}

/// Decode one rigid mesh page. `materials[i]` is the material index of primitive `i`.
pub(super) fn decode(bytes: &[u8], materials: &[usize]) -> Result<Vec<Primitive>, String> {
    if bytes.len() > MAX_PAYLOAD {
        return Err("Mesh page exceeds 32 MiB".into());
    }
    let mut cur = Cursor { bytes, at: 0 };
    if cur.u32()? != MAGIC {
        return Err("Mesh page magic is invalid".into());
    }
    let count = cur.u32()?;
    if count > MAX_PRIMITIVES {
        return Err("Mesh page exceeds 256 primitives".into());
    }
    if count as usize != materials.len() {
        return Err("Mesh page primitive count does not match materials".into());
    }
    let mut primitives = Vec::new();
    primitives
        .try_reserve_exact(count as usize)
        .map_err(|_| "Mesh page allocation failed".to_string())?;
    for i in 0..count as usize {
        let vertex_count = cur.u32()?;
        let index_count = cur.u32()?;
        if vertex_count == 0 || index_count == 0 {
            return Err("Mesh page primitive is empty".into());
        }
        if index_count % 3 != 0 {
            return Err("Mesh page primitive is not triangles".into());
        }
        let v_bytes = (vertex_count as usize)
            .checked_mul(VERTEX_STRIDE)
            .ok_or_else(|| "Mesh page allocation failed".to_string())?;
        let i_bytes = (index_count as usize)
            .checked_mul(4)
            .ok_or_else(|| "Mesh page allocation failed".to_string())?;
        let need = v_bytes
            .checked_add(i_bytes)
            .ok_or_else(|| "Mesh page allocation failed".to_string())?;
        if cur.remaining() < need {
            return Err("Mesh page is truncated".into());
        }
        let raw_v = cur.take(v_bytes)?;
        let mut vertices = Vec::new();
        vertices
            .try_reserve_exact(vertex_count as usize)
            .map_err(|_| "Mesh page allocation failed".to_string())?;
        for chunk in raw_v.chunks_exact(VERTEX_STRIDE) {
            vertices.push(read_vertex(chunk)?);
        }
        let raw_i = cur.take(i_bytes)?;
        let mut indices = Vec::new();
        indices
            .try_reserve_exact(index_count as usize)
            .map_err(|_| "Mesh page allocation failed".to_string())?;
        for chunk in raw_i.chunks_exact(4) {
            let index = u32::from_le_bytes(chunk.try_into().unwrap());
            if index >= vertex_count {
                return Err("Mesh page index is out of range".into());
            }
            indices.push(index);
        }
        primitives.push(Primitive {
            vertices,
            indices,
            material: materials[i],
        });
    }
    if cur.remaining() != 0 {
        return Err("Mesh page has trailing bytes".into());
    }
    Ok(primitives)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_u32(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    fn push_f32(out: &mut Vec<u8>, v: f32) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    fn triangle_vertex(p: [f32; 3], uv: [f32; 2]) -> [f32; 14] {
        [
            p[0], p[1], p[2], 0., 0., 1., uv[0], uv[1], 1., 1., 1., 1., -1., -1.,
        ]
    }

    fn pack_page(prims: &[(Vec<[f32; 14]>, Vec<u32>)]) -> Vec<u8> {
        let mut out = Vec::new();
        push_u32(&mut out, MAGIC);
        push_u32(&mut out, prims.len() as u32);
        for (vertices, indices) in prims {
            push_u32(&mut out, vertices.len() as u32);
            push_u32(&mut out, indices.len() as u32);
            for v in vertices {
                for x in v {
                    push_f32(&mut out, *x);
                }
            }
            for i in indices {
                push_u32(&mut out, *i);
            }
        }
        out
    }

    fn triangle() -> (Vec<[f32; 14]>, Vec<u32>) {
        (
            vec![
                triangle_vertex([0., 0., 0.], [0., 0.]),
                triangle_vertex([1., 0., 0.], [1., 0.]),
                triangle_vertex([0., 1., 0.], [0., 1.]),
            ],
            vec![0, 1, 2],
        )
    }

    #[test]
    fn decodes_valid_page_with_rigid_defaults() {
        let bytes = pack_page(&[triangle()]);
        let prims = decode(&bytes, &[7]).unwrap();
        assert_eq!(prims.len(), 1);
        assert_eq!(prims[0].material, 7);
        assert_eq!(prims[0].indices, [0, 1, 2]);
        assert_eq!(prims[0].vertices.len(), 3);
        let v = prims[0].vertices[1];
        assert_eq!(v.position, [1., 0., 0.]);
        assert_eq!(v.normal, [0., 0., 1.]);
        assert_eq!(v.uv, [1., 0.]);
        assert_eq!(v.color, [1.; 4]);
        assert_eq!(v.atlas_uv, [-1., -1.]);
        assert_eq!(v.joints, [0; 4]);
        assert_eq!(v.weights, [0.; 4]);
    }

    #[test]
    fn decodes_two_primitives_and_local_indices() {
        let first = triangle();
        let second = (
            vec![
                triangle_vertex([2., 0., 0.], [0., 0.]),
                triangle_vertex([3., 0., 0.], [1., 0.]),
                triangle_vertex([2., 1., 0.], [0., 1.]),
            ],
            vec![0, 1, 2],
        );
        let bytes = pack_page(&[first, second]);
        let prims = decode(&bytes, &[1, 4]).unwrap();
        assert_eq!(prims.len(), 2);
        assert_eq!(prims[0].material, 1);
        assert_eq!(prims[1].material, 4);
        assert_eq!(prims[1].vertices[0].position, [2., 0., 0.]);
        assert_eq!(prims[1].indices, [0, 1, 2]);
    }

    #[test]
    fn rejects_malformed_pages() {
        let valid = pack_page(&[triangle()]);
        assert!(decode(&[], &[0]).is_err());
        assert!(decode(&valid[..valid.len() - 1], &[0]).is_err());

        let mut trailing = valid.clone();
        trailing.push(0);
        assert!(decode(&trailing, &[0]).is_err());

        let mut bad_magic = valid.clone();
        bad_magic[0] ^= 0xff;
        assert!(decode(&bad_magic, &[0]).is_err());

        assert!(decode(&valid, &[]).is_err());
        assert!(decode(&valid, &[0, 1]).is_err());

        let mut too_many = Vec::new();
        push_u32(&mut too_many, MAGIC);
        push_u32(&mut too_many, 257);
        assert!(decode(&too_many, &vec![0; 257]).is_err());

        let oversized = vec![0u8; MAX_PAYLOAD + 1];
        assert!(decode(&oversized, &[0]).is_err());

        let mut nonfinite = valid.clone();
        nonfinite[16..20].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(decode(&nonfinite, &[0]).is_err());

        let mut zero_verts = Vec::new();
        push_u32(&mut zero_verts, MAGIC);
        push_u32(&mut zero_verts, 1);
        push_u32(&mut zero_verts, 0);
        push_u32(&mut zero_verts, 3);
        assert!(decode(&zero_verts, &[0]).is_err());

        let mut zero_indices = Vec::new();
        push_u32(&mut zero_indices, MAGIC);
        push_u32(&mut zero_indices, 1);
        push_u32(&mut zero_indices, 3);
        push_u32(&mut zero_indices, 0);
        assert!(decode(&zero_indices, &[0]).is_err());

        let mut nontriangle = pack_page(&[(triangle().0, vec![0, 1, 2, 0])]);
        assert!(decode(&nontriangle, &[0]).is_err());
        nontriangle.clear();

        let ranged = pack_page(&[(triangle().0, vec![0, 1, 3])]);
        assert!(decode(&ranged, &[0]).is_err());
    }
}

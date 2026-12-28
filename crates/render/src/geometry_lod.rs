//! Index-only mesh levels. Original vertex buffers stay put; `mesh.i`/`n`/`fmt`
//! always describe the active index set.
use super::{Mesh, Renderer, Vertex};
use std::mem::size_of;
use wgpu::util::DeviceExt;
use wgpu::{Buffer, Device, IndexFormat};

const MAX_LEVEL: u32 = 6;

#[derive(Clone, Copy)]
struct MeshLimit {
    vertices: u32,
    original_n: u32,
}

struct IndexSet {
    buffer: Buffer,
    n: u32,
    fmt: IndexFormat,
}

enum Slot {
    Retain,
    Indices(IndexSet),
}

/// Per-mesh original and installed index buffers. `Default` is the uploaded original.
#[derive(Default)]
pub(super) struct Levels {
    original: Option<IndexSet>,
    slots: [Option<Slot>; MAX_LEVEL as usize],
    active: u32,
}

impl Levels {
    fn original_n(&self, mesh: &Mesh) -> u32 {
        self.original.as_ref().map_or(mesh.n, |o| o.n)
    }

    fn capture_original(&mut self, mesh: &Mesh) {
        if self.original.is_none() {
            self.original = Some(IndexSet {
                buffer: mesh.i.clone(),
                n: mesh.n,
                fmt: mesh.fmt,
            });
        }
    }

    fn installed(&self, level: u32) -> bool {
        slot_index(level).is_some_and(|i| self.slots[i].is_some())
    }

    fn apply(&mut self, mesh: &mut Mesh, level: u32) {
        self.capture_original(mesh);
        self.active = level;
        let set = match slot_index(level).and_then(|i| self.slots[i].as_ref()) {
            Some(Slot::Indices(set)) => set,
            _ => self.original.as_ref().expect("original index set"),
        };
        mesh.i = set.buffer.clone();
        mesh.n = set.n;
        mesh.fmt = set.fmt;
    }

    /// GPU index bytes kept besides the active `mesh.i` buffer.
    pub(super) fn extra_bytes(&self) -> u64 {
        let mut bytes = 0u64;
        if let Some(original) = &self.original {
            bytes += original.buffer.size();
        }
        for slot in self.slots.iter().flatten() {
            if let Slot::Indices(set) = slot {
                bytes += set.buffer.size();
            }
        }
        bytes.saturating_sub(self.active_bytes())
    }

    fn active_bytes(&self) -> u64 {
        match slot_index(self.active).and_then(|i| self.slots[i].as_ref()) {
            Some(Slot::Indices(set)) => set.buffer.size(),
            _ => self.original.as_ref().map_or(0, |o| o.buffer.size()),
        }
    }
}

fn slot_index(level: u32) -> Option<usize> {
    (1..=MAX_LEVEL)
        .contains(&level)
        .then(|| (level - 1) as usize)
}

fn rigid_model(model: &super::Model) -> bool {
    model
        .skeleton
        .as_ref()
        .is_none_or(|sk| sk.skins.is_empty() && sk.nodes.iter().all(|node| node.skin.is_none()))
}

fn mesh_limit(mesh: &Mesh) -> MeshLimit {
    MeshLimit {
        vertices: (mesh.v.size() / size_of::<Vertex>() as u64) as u32,
        original_n: mesh.lod.as_ref().map_or(mesh.n, |l| l.original_n(mesh)),
    }
}

/// Split `[count, index..., count, index...]` in mesh order. `count == 0` keeps the original.
fn parse_packed(packed: &[u32], meshes: &[MeshLimit]) -> Result<Vec<Option<Vec<u32>>>, String> {
    let mut offset = 0usize;
    let mut out = Vec::with_capacity(meshes.len());
    for (mesh_index, limit) in meshes.iter().enumerate() {
        let Some(&count) = packed.get(offset) else {
            return Err(format!(
                "Index LOD packed data ended before mesh {mesh_index}"
            ));
        };
        offset += 1;
        if count == 0 {
            out.push(None);
            continue;
        }
        if count % 3 != 0 {
            return Err(format!(
                "Index LOD mesh {mesh_index} count {count} is not a triangle list"
            ));
        }
        if count > limit.original_n {
            return Err(format!(
                "Index LOD mesh {mesh_index} count {count} exceeds original {}",
                limit.original_n
            ));
        }
        let end = offset
            .checked_add(count as usize)
            .ok_or_else(|| format!("Index LOD mesh {mesh_index} count overflow"))?;
        let Some(indices) = packed.get(offset..end) else {
            return Err(format!(
                "Index LOD mesh {mesh_index} is missing {count} indices"
            ));
        };
        if let Some(&bad) = indices.iter().find(|&&i| i >= limit.vertices) {
            return Err(format!(
                "Index LOD mesh {mesh_index} index {bad} is outside {} vertices",
                limit.vertices
            ));
        }
        offset = end;
        out.push(Some(indices.to_vec()));
    }
    if offset != packed.len() {
        return Err("Index LOD packed data has trailing values".into());
    }
    Ok(out)
}

fn upload_indices(device: &Device, indices: &[u32]) -> IndexSet {
    let short = indices.iter().all(|&v| v <= u16::MAX as u32);
    let packed: Vec<u16> = if short {
        indices.iter().map(|&v| v as u16).collect()
    } else {
        Vec::new()
    };
    let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("Mesh LOD indices"),
        contents: if short {
            bytemuck::cast_slice(&packed)
        } else {
            bytemuck::cast_slice(indices)
        },
        usage: wgpu::BufferUsages::INDEX,
    });
    IndexSet {
        buffer,
        n: indices.len() as u32,
        fmt: if short {
            IndexFormat::Uint16
        } else {
            IndexFormat::Uint32
        },
    }
}

impl Renderer {
    /// Install index-only level `1..=6` for every mesh of a rigid model.
    ///
    /// `packed` is `[count, index..., count, index...]` in original mesh order.
    /// `count == 0` keeps that mesh's original indices. Validation runs for the
    /// whole payload before any GPU upload.
    pub fn install_index_lod(
        &mut self,
        key: &str,
        level: u32,
        packed: &[u32],
    ) -> Result<(), String> {
        if slot_index(level).is_none() {
            return Err(format!(
                "Index LOD level must be 1..={MAX_LEVEL}, got {level}"
            ));
        }
        let limits = {
            let model = self
                .models
                .get(key)
                .ok_or_else(|| format!("Renderable is not loaded: {key}"))?;
            if model.atlas.is_some() {
                return Err(format!("Index LOD cannot override paged geometry: {key}"));
            }
            if !rigid_model(model) {
                return Err(format!("Index LOD requires a rigid model: {key}"));
            }
            model.meshes.iter().map(mesh_limit).collect::<Vec<_>>()
        };
        let parsed = parse_packed(packed, &limits)?;
        let uploaded: Vec<Option<IndexSet>> = parsed
            .into_iter()
            .map(|indices| indices.map(|idx| upload_indices(&self.device, &idx)))
            .collect();
        let slot = slot_index(level).expect("validated level");
        let model = self
            .models
            .get_mut(key)
            .ok_or_else(|| format!("Renderable is not loaded: {key}"))?;
        for (mesh, uploaded) in model.meshes.iter_mut().zip(uploaded) {
            let mut lod = mesh.lod.take().unwrap_or_default();
            lod.capture_original(mesh);
            lod.slots[slot] = Some(match uploaded {
                None => Slot::Retain,
                Some(set) => Slot::Indices(set),
            });
            if lod.active == level {
                lod.apply(mesh, level);
            }
            mesh.lod = Some(lod);
        }
        Ok(())
    }

    /// Switch a rigid model to original (`0`) or an installed index level (`1..=6`).
    pub fn select_index_lod(&mut self, key: &str, level: u32) -> Result<(), String> {
        if level > MAX_LEVEL {
            return Err(format!(
                "Index LOD level must be 0..={MAX_LEVEL}, got {level}"
            ));
        }
        let model = self
            .models
            .get_mut(key)
            .ok_or_else(|| format!("Renderable is not loaded: {key}"))?;
        if !rigid_model(model) {
            return Err(format!("Index LOD requires a rigid model: {key}"));
        }
        if level != 0
            && model
                .meshes
                .iter()
                .any(|mesh| !mesh.lod.as_ref().is_some_and(|l| l.installed(level)))
        {
            return Err(format!("Index LOD level {level} is not installed: {key}"));
        }
        model.original_indices = level == 0;
        for mesh in &mut model.meshes {
            if let Some(mut lod) = mesh.lod.take() {
                if lod.active != level {
                    lod.apply(mesh, level);
                }
                mesh.lod = Some(lod);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_is_not_an_alternate_slot() {
        assert_eq!(slot_index(0), None);
        assert_eq!(slot_index(6), Some(5));
        assert_eq!(slot_index(7), None);
    }
    fn limits(pairs: &[(u32, u32)]) -> Vec<MeshLimit> {
        pairs
            .iter()
            .map(|&(vertices, original_n)| MeshLimit {
                vertices,
                original_n,
            })
            .collect()
    }

    #[test]
    fn packed_counts_and_indices_follow_mesh_order() {
        let parsed = parse_packed(
            &[3, 0, 1, 2, 6, 0, 1, 2, 2, 3, 0],
            &limits(&[(3, 3), (4, 6)]),
        )
        .unwrap();
        assert_eq!(parsed[0].as_deref(), Some([0, 1, 2].as_slice()));
        assert_eq!(parsed[1].as_deref(), Some([0, 1, 2, 2, 3, 0].as_slice()));
    }

    #[test]
    fn zero_count_retains_original_mesh() {
        let parsed = parse_packed(&[0, 3, 0, 1, 2], &limits(&[(8, 12), (3, 3)])).unwrap();
        assert_eq!(parsed[0], None);
        assert_eq!(parsed[1].as_deref(), Some([0, 1, 2].as_slice()));
    }

    #[test]
    fn rejects_truncated_missing_and_trailing_payloads() {
        let mesh = limits(&[(3, 3)]);
        assert!(parse_packed(&[], &mesh).is_err());
        assert!(parse_packed(&[3, 0, 1], &mesh).is_err());
        assert!(parse_packed(&[3, 0, 1, 2, 0], &mesh).is_err());
        assert!(parse_packed(&[0], &limits(&[(3, 3), (3, 3)])).is_err());
    }

    #[test]
    fn rejects_non_triangles_and_counts_above_original() {
        let mesh = limits(&[(4, 6)]);
        assert!(parse_packed(&[4, 0, 1, 2, 3], &mesh).is_err());
        assert!(parse_packed(&[9, 0, 1, 2, 0, 1, 2, 0, 1, 2], &mesh).is_err());
    }

    #[test]
    fn rejects_indices_outside_vertex_buffer() {
        let mesh = limits(&[(3, 6)]);
        assert!(parse_packed(&[3, 0, 1, 3], &mesh).is_err());
        assert!(parse_packed(&[3, 0, 1, 2], &mesh).unwrap()[0].is_some());
    }

    #[test]
    fn empty_model_requires_empty_packed() {
        assert!(parse_packed(&[], &[]).unwrap().is_empty());
        assert!(parse_packed(&[0], &[]).is_err());
    }
}

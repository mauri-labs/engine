//! Nearest-vertex clothing weight transfer for embedded GLB assets.
//!
//! # Supported assumptions
//!
//! - Both inputs are GLB 2.0 with one embedded buffer, no buffer/image URIs,
//!   no sparse accessors, and no required extensions other than
//!   `KHR_materials_unlit`.
//! - The body has one scene and exactly one skinned mesh node. That mesh has
//!   triangle primitives with float `POSITION`, `JOINTS_0` (`u8` or `u16`
//!   `VEC4`) and `WEIGHTS_0` (float or normalized `u8`/`u16` `VEC4`). Joint
//!   indices address the body's single skin. Morph targets and extra joint
//!   sets are rejected.
//! - Body `POSITION` is used in mesh space. The skinned mesh node transform
//!   is ignored, matching typical glTF skinning.
//! - The garment is a static unskinned mesh already placed for the body bind
//!   pose. It has one scene and exactly one mesh node. Garment mesh-node
//!   world transforms are applied so a placed node still lands in body mesh
//!   space. Morphs, skins and non-triangle primitives are rejected.
//! - Each garment vertex copies `JOINTS_0`/`WEIGHTS_0` from the nearest body
//!   vertex in that shared bind-pose space. Ties keep the lowest body vertex
//!   index. Any garment vertex farther than `max_distance` is rejected.
//! - The output keeps the body rig, skin, inverse-bind matrices and
//!   animations. The body mesh is replaced by the skinned garment. Garment
//!   materials, textures and embedded images are appended when present.
//!
//! Lookup uses a uniform grid with cell size `max_distance` (or the body
//! extent when that radius is zero).

use crate::kit::{parse_glb, write_glb};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

const MODE_TRIANGLES: u64 = 4;
const COMP_U8: u64 = 5121;
const COMP_U16: u64 = 5123;
const COMP_U32: u64 = 5125;
const COMP_F32: u64 = 5126;
const MAX_VERTICES: usize = 250_000;
const MAX_TRIANGLES: usize = 500_000;

/// Transfer body skin weights onto a bind-pose garment and return a skinned GLB.
///
/// See the module documentation for the supported asset shape. On success the
/// JSON report contains nearest-vertex distance statistics.
#[cfg(test)]
fn bind(body: &[u8], garment: &[u8], max_distance: f32) -> Result<(Vec<u8>, Value)> {
    bind_with(body, garment, max_distance, &Value::Null)
}

// Each control is [bind-space y, depth multiplier, z offset]. Transform normals
// by the inverse transpose of the local deformation gradient.
fn fit_depth(mesh: &mut GarmentMesh, controls: &Value) -> Result<()> {
    let rows: Vec<[f32; 3]> = serde_json::from_value(controls.clone())?;
    ensure!(
        (2..=32).contains(&rows.len())
            && rows
                .iter()
                .all(|v| v.iter().all(|x| x.is_finite()) && v[1] > 0.)
            && rows.windows(2).all(|p| p[1][0] > p[0][0]),
        "expected increasing depthProfile rows [y, positive scale, offset]"
    );
    let mut start = 0;
    for prim in &mut mesh.primitives {
        let count = prim
            .attributes
            .iter()
            .find(|(key, _)| key == "POSITION")
            .context("missing position")?
            .1
            .count;
        for i in 0..count {
            let p = &mut mesh.positions[start + i];
            let y = p[1];
            let z = p[2];
            let j = rows.partition_point(|r| r[0] < y);
            let (k, b, slope) = if j == 0 || j == rows.len() {
                let r = rows[if j == 0 { 0 } else { j - 1 }];
                (r[1], r[2], 0.)
            } else {
                let (a, b) = (rows[j - 1], rows[j]);
                let dy = b[0] - a[0];
                let t = (y - a[0]) / dy;
                (
                    a[1] + t * (b[1] - a[1]),
                    a[2] + t * (b[2] - a[2]),
                    (z * (b[1] - a[1]) + b[2] - a[2]) / dy,
                )
            };
            p[2] = z * k + b;
            ensure!(
                p[2].is_finite() && slope.is_finite(),
                "invalid depth transform"
            );
            for (key, a) in &mut prim.attributes {
                if !matches!(key.as_str(), "POSITION" | "NORMAL" | "TANGENT") {
                    continue;
                }
                let off = i * if key == "TANGENT" { 16 } else { 12 };
                let mut v = *p;
                if key != "POSITION" {
                    v = [
                        f32_le(&a.data, off)?,
                        f32_le(&a.data, off + 4)?,
                        f32_le(&a.data, off + 8)?,
                    ];
                    if key == "NORMAL" {
                        v[2] /= k;
                        v[1] -= slope * v[2];
                    } else {
                        v[2] = v[2] * k + slope * v[1];
                    }
                    let norm = v[0].hypot(v[1]).hypot(v[2]);
                    ensure!(norm.is_finite() && norm > 0., "invalid direction");
                    v = v.map(|n| n / norm);
                }
                for (i, f) in v.iter().enumerate() {
                    a.data[off + 4 * i..off + 4 * i + 4].copy_from_slice(&f.to_le_bytes());
                }
            }
        }
        start += count;
    }
    Ok(())
}

fn restrict(body: &mut BodyMesh, doc: &Value, names: &Value) -> Result<()> {
    let names: Vec<String> = serde_json::from_value(names.clone())?;
    let js = doc["skins"][0]["joints"]
        .as_array()
        .context("missing joints")?;
    ensure!(
        !names.is_empty() && names.len() <= js.len(),
        "invalid bones"
    );
    let mut keep = vec![false; js.len()];
    for name in names {
        let matches: Vec<_> = js
            .iter()
            .enumerate()
            .filter(|(_, n)| {
                n.as_u64()
                    .is_some_and(|i| doc["nodes"][i as usize]["name"] == name)
            })
            .collect();
        ensure!(
            matches.len() == 1 && !keep[matches[0].0],
            "unknown, duplicated or ambiguous bone: {name}"
        );
        keep[matches[0].0] = true;
    }
    let mut dest = 0;
    for i in 0..body.positions.len() {
        let mut j = body.joints[i];
        let mut w = body.weights[i];
        for a in 0..4 {
            if !keep[j[a] as usize] {
                j[a] = 0;
                w[a] = 0.;
            }
        }
        let total = w.iter().sum::<f32>();
        if total < 0.5 {
            continue;
        }
        body.positions[dest] = body.positions[i];
        body.joints[dest] = j;
        body.weights[dest] = w.map(|v| v / total);
        dest += 1;
    }
    ensure!(dest > 0, "no body vertices dominated by selected bones");
    body.positions.truncate(dest);
    body.joints.truncate(dest);
    body.weights.truncate(dest);
    body.weight_comp = COMP_F32;
    body.weight_norm = false;
    Ok(())
}

pub fn bind_with(
    body: &[u8],
    garment: &[u8],
    max_distance: f32,
    step: &Value,
) -> Result<(Vec<u8>, Value)> {
    ensure!(
        max_distance.is_finite() && max_distance >= 0.0,
        "max_distance must be a finite value >= 0"
    );
    gltf::Gltf::from_slice(body).map_err(|e| anyhow!("Expected body GLB: {e}"))?;
    gltf::Gltf::from_slice(garment).map_err(|e| anyhow!("Expected garment GLB: {e}"))?;

    let (mut body_doc, mut bin) = parse_glb(body)?;
    let (garment_doc, garment_bin) = parse_glb(garment)?;
    check_embedded(&body_doc, "body")?;
    check_embedded(&garment_doc, "garment")?;

    let mut body_mesh = load_body(&body_doc, &bin)?;
    let mut garment_mesh = load_garment(garment, &garment_doc, &garment_bin)?;
    if let Some(names) = step.get("bones") {
        restrict(&mut body_mesh, &body_doc, names)?;
    }
    if let Some(rows) = step.get("depthProfile") {
        fit_depth(&mut garment_mesh, rows)?;
    }

    ensure!(
        body_mesh
            .positions
            .len()
            .saturating_mul(garment_mesh.vertex_count)
            <= 500_000_000,
        "transfer budget exceeded"
    );
    let grid = VertexGrid::build(&body_mesh.positions, max_distance);
    let mut joints = Vec::with_capacity(garment_mesh.vertex_count);
    let mut weights = Vec::with_capacity(garment_mesh.vertex_count);
    let mut distances = Vec::with_capacity(garment_mesh.vertex_count);
    for (gi, p) in garment_mesh.positions.iter().enumerate() {
        let (bi, dist) = grid.nearest(&body_mesh.positions, *p);
        if dist > max_distance {
            bail!(
                "Garment vertex {gi} is {dist} from the body, farther than max_distance {max_distance}"
            );
        }
        joints.push(body_mesh.joints[bi]);
        weights.push(body_mesh.weights[bi]);
        distances.push(dist);
    }

    let material_offset =
        merge_garment_resources(&mut body_doc, &mut bin, &garment_doc, &garment_bin)?;
    let mesh_index = write_skinned_garment(
        &mut body_doc,
        &mut bin,
        &garment_mesh,
        &joints,
        &weights,
        &body_mesh,
        material_offset,
    )?;
    replace_body_mesh(&mut body_doc, body_mesh.mesh_node, mesh_index)?;
    set_buffer_length(&mut body_doc, bin.len())?;

    let out = write_glb(&body_doc, &bin)?;
    gltf::Gltf::from_slice(&out).context("Invalid bound GLB")?;
    Ok((
        out,
        distance_stats(&distances, body_mesh.positions.len(), max_distance),
    ))
}

struct BodyMesh {
    mesh_node: usize,
    positions: Vec<[f32; 3]>,
    joints: Vec<[u16; 4]>,
    weights: Vec<[f32; 4]>,
    joint_comp: u64,
    weight_comp: u64,
    weight_norm: bool,
}

struct GarmentPrim {
    attributes: Vec<(String, Attr)>,
    indices: Vec<u32>,
    material: Option<usize>,
}

struct GarmentMesh {
    primitives: Vec<GarmentPrim>,
    positions: Vec<[f32; 3]>,
    vertex_count: usize,
    name: Option<String>,
}

#[derive(Clone)]
struct Attr {
    ty: String,
    component: u64,
    normalized: bool,
    count: usize,
    data: Vec<u8>,
}

struct View<'a> {
    doc: &'a Value,
    bin: &'a [u8],
}

impl<'a> View<'a> {
    fn accessor(&self, index: usize) -> Result<&'a Value> {
        self.doc
            .get("accessors")
            .and_then(Value::as_array)
            .and_then(|a| a.get(index))
            .ok_or_else(|| anyhow!("Invalid glTF accessor"))
    }

    fn view_range(&self, bv_index: usize) -> Result<(usize, usize, Option<usize>)> {
        let bv = self
            .doc
            .get("bufferViews")
            .and_then(Value::as_array)
            .and_then(|a| a.get(bv_index))
            .ok_or_else(|| anyhow!("Invalid glTF bufferView"))?;
        ensure!(
            bv.get("buffer").and_then(Value::as_u64).unwrap_or(0) == 0,
            "Expected buffer 0"
        );
        let offset = bv.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let length = bv
            .get("byteLength")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Invalid glTF bufferView"))? as usize;
        let stride = bv
            .get("byteStride")
            .and_then(Value::as_u64)
            .map(|s| s as usize);
        ensure!(
            offset
                .checked_add(length)
                .is_some_and(|e| e <= self.bin.len()),
            "Invalid glTF bufferView"
        );
        Ok((offset, length, stride))
    }

    fn read_attr(&self, index: usize) -> Result<Attr> {
        let acc = self.accessor(index)?;
        ensure!(
            acc.get("sparse").is_none(),
            "Sparse accessors are not supported"
        );
        let ty = acc
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Invalid glTF accessor"))?
            .to_string();
        let component = acc
            .get("componentType")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Invalid glTF accessor"))?;
        let count = acc
            .get("count")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Invalid glTF accessor"))? as usize;
        let elems = type_elems(&ty)?;
        let width = comp_width(component)?;
        let packed = elems * width;
        let bv = acc
            .get("bufferView")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Invalid glTF accessor"))? as usize;
        let (base, _, stride) = self.view_range(bv)?;
        let extra = acc.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let start = base
            .checked_add(extra)
            .ok_or_else(|| anyhow!("Invalid glTF accessor"))?;
        let step = stride.unwrap_or(packed);
        ensure!(step >= packed, "Invalid glTF bufferView");
        let mut data = Vec::with_capacity(count.saturating_mul(packed));
        for i in 0..count {
            let at = start
                .checked_add(
                    i.checked_mul(step)
                        .ok_or_else(|| anyhow!("Invalid glTF accessor"))?,
                )
                .ok_or_else(|| anyhow!("Invalid glTF accessor"))?;
            let end = at
                .checked_add(packed)
                .ok_or_else(|| anyhow!("Invalid glTF accessor"))?;
            ensure!(end <= self.bin.len(), "Invalid glTF accessor");
            data.extend_from_slice(&self.bin[at..end]);
        }
        Ok(Attr {
            ty,
            component,
            normalized: acc
                .get("normalized")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            count,
            data,
        })
    }

    fn read_positions(&self, index: usize) -> Result<Vec<[f32; 3]>> {
        let a = self.read_attr(index)?;
        ensure!(
            a.ty == "VEC3" && a.component == COMP_F32,
            "A mesh requires float POSITION/VEC3"
        );
        let mut out = Vec::with_capacity(a.count);
        for i in 0..a.count {
            let at = i * 12;
            let p = [
                f32_le(&a.data, at)?,
                f32_le(&a.data, at + 4)?,
                f32_le(&a.data, at + 8)?,
            ];
            ensure!(p.iter().all(|v| v.is_finite()), "Invalid position");
            out.push(p);
        }
        Ok(out)
    }

    fn read_indices(&self, prim: &Value, vert_count: usize) -> Result<Vec<u32>> {
        let indices = if let Some(ix) = prim.get("indices").and_then(Value::as_u64) {
            let a = self.read_attr(ix as usize)?;
            ensure!(a.ty == "SCALAR", "Invalid triangle index count");
            let mut out = Vec::with_capacity(a.count);
            for i in 0..a.count {
                out.push(read_index(&a, i)?);
            }
            out
        } else {
            (0..vert_count as u32).collect()
        };
        ensure!(
            indices.len() >= 3 && indices.len() % 3 == 0,
            "Invalid triangle index count"
        );
        ensure!(
            indices.len() / 3 <= MAX_TRIANGLES,
            "Mesh exceeds triangle bound"
        );
        for &i in &indices {
            ensure!((i as usize) < vert_count, "Index out of range");
        }
        Ok(indices)
    }
}

fn load_body(doc: &Value, bin: &[u8]) -> Result<BodyMesh> {
    ensure!(
        doc.get("scenes").and_then(Value::as_array).map(|s| s.len()) == Some(1),
        "Expected one body scene"
    );
    ensure!(
        doc.get("skins").and_then(Value::as_array).map(|s| s.len()) == Some(1),
        "Expected one skinned body mesh"
    );
    let meshes = doc
        .get("meshes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected one skinned body mesh"))?;
    ensure!(meshes.len() == 1, "Expected one skinned body mesh");
    let nodes = doc
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected one skinned body mesh"))?;
    let mesh_nodes: Vec<usize> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.get("mesh").is_some())
        .map(|(i, _)| i)
        .collect();
    ensure!(mesh_nodes.len() == 1, "Expected one skinned body mesh");
    let mesh_node = mesh_nodes[0];
    ensure!(
        nodes[mesh_node].get("skin").and_then(Value::as_u64) == Some(0),
        "Expected one skinned body mesh"
    );
    ensure!(
        nodes[mesh_node].get("mesh").and_then(Value::as_u64) == Some(0),
        "Expected one skinned body mesh"
    );
    let joint_count = doc["skins"][0]
        .get("joints")
        .and_then(Value::as_array)
        .map(|j| j.len())
        .ok_or_else(|| anyhow!("Expected one skinned body mesh"))?;
    ensure!(joint_count > 0, "Expected one skinned body mesh");

    let view = View { doc, bin };
    let prims = meshes[0]
        .get("primitives")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected one skinned body mesh"))?;
    ensure!(!prims.is_empty(), "Expected one skinned body mesh");

    let mut positions = Vec::new();
    let mut joints = Vec::new();
    let mut weights = Vec::new();
    let mut joint_comp = None;
    let mut weight_comp = None;
    let mut weight_norm = None;
    for prim in prims {
        reject_unsupported_prim(prim, true)?;
        let attrs = prim
            .get("attributes")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("Expected primitive attributes"))?;
        let pos_i = attr_index(attrs, "POSITION")?;
        let j_i = attr_index(attrs, "JOINTS_0")?;
        let w_i = attr_index(attrs, "WEIGHTS_0")?;
        let pos = view.read_positions(pos_i)?;
        let j_attr = view.read_attr(j_i)?;
        let w_attr = view.read_attr(w_i)?;
        ensure!(
            j_attr.ty == "VEC4" && (j_attr.component == COMP_U8 || j_attr.component == COMP_U16),
            "JOINTS_0 must be unsigned VEC4"
        );
        ensure!(
            w_attr.ty == "VEC4"
                && (w_attr.component == COMP_F32
                    || ((w_attr.component == COMP_U8 || w_attr.component == COMP_U16)
                        && w_attr.normalized)),
            "WEIGHTS_0 must be float or normalized VEC4"
        );
        ensure!(
            j_attr.count == pos.len() && w_attr.count == pos.len(),
            "Skin attribute count mismatch"
        );
        match joint_comp {
            None => joint_comp = Some(j_attr.component),
            Some(c) => ensure!(c == j_attr.component, "Mixed JOINTS_0 component types"),
        }
        match weight_comp {
            None => {
                weight_comp = Some(w_attr.component);
                weight_norm = Some(w_attr.normalized);
            }
            Some(c) => ensure!(
                c == w_attr.component && weight_norm == Some(w_attr.normalized),
                "Mixed WEIGHTS_0 component types"
            ),
        }
        let _ = view.read_indices(prim, pos.len())?;
        for i in 0..pos.len() {
            let j = read_joints(&j_attr, i)?;
            for &ji in &j {
                ensure!((ji as usize) < joint_count, "Joint index out of range");
            }
            joints.push(j);
            weights.push(read_weights(&w_attr, i)?);
        }
        positions.extend(pos);
        ensure!(positions.len() <= MAX_VERTICES, "Body exceeds vertex bound");
    }
    ensure!(!positions.is_empty(), "Expected one skinned body mesh");
    Ok(BodyMesh {
        mesh_node,
        positions,
        joints,
        weights,
        joint_comp: joint_comp.unwrap(),
        weight_comp: weight_comp.unwrap(),
        weight_norm: weight_norm.unwrap(),
    })
}

fn load_garment(bytes: &[u8], doc: &Value, bin: &[u8]) -> Result<GarmentMesh> {
    ensure!(
        doc.get("skins")
            .and_then(Value::as_array)
            .map(|s| s.is_empty())
            .unwrap_or(true),
        "Expected a static garment mesh"
    );
    let meshes = doc
        .get("meshes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected a static garment mesh"))?;
    ensure!(meshes.len() == 1, "Expected a static garment mesh");
    let gltf = gltf::Gltf::from_slice(bytes).map_err(|e| anyhow!("Expected garment GLB: {e}"))?;
    let mesh_nodes: Vec<_> = gltf.nodes().filter(|n| n.mesh().is_some()).collect();
    ensure!(mesh_nodes.len() == 1, "Expected a static garment mesh");
    ensure!(
        mesh_nodes[0].skin().is_none(),
        "Expected a static garment mesh"
    );
    let world = garment_world(&gltf, mesh_nodes[0].index())?;
    // Cofactors are proportional to the inverse transpose for positive determinant.
    let mut normals = world;
    for (i, row) in normals.iter_mut().enumerate() {
        for (j, slot) in row.iter_mut().enumerate() {
            let (a, b, c, d) = ((i + 1) % 3, (i + 2) % 3, (j + 1) % 3, (j + 2) % 3);
            *slot = world[a][c] * world[b][d] - world[a][d] * world[b][c];
        }
    }
    let det = (0..3).map(|j| world[0][j] * normals[0][j]).sum::<f32>();
    ensure!(
        det.is_finite() && det > 0.,
        "mirrored or singular garment transform"
    );

    let view = View { doc, bin };
    let prims = meshes[0]
        .get("primitives")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected a static garment mesh"))?;
    ensure!(!prims.is_empty(), "Expected a static garment mesh");

    let mut primitives = Vec::new();
    let mut positions = Vec::new();
    for prim in prims {
        reject_unsupported_prim(prim, false)?;
        let attrs = prim
            .get("attributes")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("Expected primitive attributes"))?;
        ensure!(
            !attrs
                .keys()
                .any(|k| k.starts_with("JOINTS_") || k.starts_with("WEIGHTS_")),
            "Expected a static garment mesh"
        );
        let mut decoded = Vec::new();
        let mut local_pos = None;
        let mut keys: Vec<_> = attrs.keys().cloned().collect();
        keys.sort();
        for key in keys {
            ensure!(
                matches!(
                    key.as_str(),
                    "POSITION" | "NORMAL" | "TANGENT" | "TEXCOORD_0" | "TEXCOORD_1" | "COLOR_0"
                ),
                "Unsupported garment attribute {key}"
            );
            let mut attr = view.read_attr(attr_index(attrs, &key)?)?;
            if key == "POSITION" {
                let pos = view.read_positions(attr_index(attrs, "POSITION")?)?;
                ensure!(pos.len() == attr.count, "POSITION count mismatch");
                let mut baked = Vec::with_capacity(pos.len());
                for p in pos {
                    baked.push(transform_point(&world, p));
                }
                attr.data = pack_vec3(&baked);
                local_pos = Some(baked);
            } else if key == "NORMAL" {
                ensure!(
                    attr.ty == "VEC3" && attr.component == COMP_F32,
                    "NORMAL must be float VEC3"
                );
                let mut nrms = Vec::with_capacity(attr.count);
                for i in 0..attr.count {
                    let at = i * 12;
                    nrms.push(transform_direction(
                        &normals,
                        [
                            f32_le(&attr.data, at)?,
                            f32_le(&attr.data, at + 4)?,
                            f32_le(&attr.data, at + 8)?,
                        ],
                    ));
                }
                attr.data = pack_vec3(&nrms);
            } else if key == "TANGENT" {
                ensure!(
                    attr.ty == "VEC4" && attr.component == COMP_F32,
                    "TANGENT must be float VEC4"
                );
                for i in 0..attr.count {
                    let at = i * 16;
                    let t = transform_direction(
                        &world,
                        [
                            f32_le(&attr.data, at)?,
                            f32_le(&attr.data, at + 4)?,
                            f32_le(&attr.data, at + 8)?,
                        ],
                    );
                    attr.data[at..at + 4].copy_from_slice(&t[0].to_le_bytes());
                    attr.data[at + 4..at + 8].copy_from_slice(&t[1].to_le_bytes());
                    attr.data[at + 8..at + 12].copy_from_slice(&t[2].to_le_bytes());
                }
            }
            decoded.push((key, attr));
        }
        let pos = local_pos.ok_or_else(|| anyhow!("Garment primitive requires POSITION"))?;
        let vert_count = pos.len();
        ensure!(vert_count > 0, "Garment primitive requires POSITION");
        for (_, a) in &decoded {
            ensure!(a.count == vert_count, "Garment attribute count mismatch");
        }
        let indices = view.read_indices(prim, vert_count)?;
        positions.extend(pos);
        ensure!(
            positions.len() <= MAX_VERTICES,
            "Garment exceeds vertex bound"
        );
        primitives.push(GarmentPrim {
            attributes: decoded,
            indices,
            material: prim
                .get("material")
                .and_then(Value::as_u64)
                .map(|m| m as usize),
        });
    }
    Ok(GarmentMesh {
        primitives,
        vertex_count: positions.len(),
        positions,
        name: meshes[0]
            .get("name")
            .and_then(Value::as_str)
            .map(|s| s.to_string()),
    })
}

fn reject_unsupported_prim(prim: &Value, body: bool) -> Result<()> {
    let mode = prim
        .get("mode")
        .and_then(Value::as_u64)
        .unwrap_or(MODE_TRIANGLES);
    ensure!(
        mode == MODE_TRIANGLES,
        "Only triangle primitives are supported"
    );
    ensure!(
        prim.get("targets")
            .and_then(Value::as_array)
            .map(|t| t.is_empty())
            .unwrap_or(true),
        "Morph targets are not supported"
    );
    if body {
        let attrs = prim
            .get("attributes")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("Expected primitive attributes"))?;
        ensure!(
            !attrs
                .keys()
                .any(|k| k.starts_with("JOINTS_") && k != "JOINTS_0"
                    || k.starts_with("WEIGHTS_") && k != "WEIGHTS_0"),
            "Only four skin weights are supported"
        );
    }
    Ok(())
}

fn garment_world(gltf: &gltf::Gltf, node_i: usize) -> Result<[[f32; 4]; 4]> {
    let scenes: Vec<_> = gltf.scenes().collect();
    ensure!(scenes.len() == 1, "Expected one garment scene");
    let n = gltf.nodes().count();
    let mut parents = vec![None; n];
    for root in scenes[0].nodes() {
        fill_parents(root, None, &mut parents);
    }
    ensure!(
        parents[node_i].is_some() || scenes[0].nodes().any(|n| n.index() == node_i),
        "Detached garment mesh"
    );
    Ok(world_matrix(gltf, &parents, node_i))
}

fn fill_parents(node: gltf::Node<'_>, parent: Option<usize>, parents: &mut [Option<usize>]) {
    parents[node.index()] = parent;
    for child in node.children() {
        fill_parents(child, Some(node.index()), parents);
    }
}

fn world_matrix(gltf: &gltf::Gltf, parents: &[Option<usize>], node_i: usize) -> [[f32; 4]; 4] {
    let local = gltf.nodes().nth(node_i).unwrap().transform().matrix();
    if let Some(p) = parents[node_i] {
        mat4_mul(&world_matrix(gltf, parents, p), &local)
    } else {
        local
    }
}

fn mat4_mul(a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    std::array::from_fn(|c| std::array::from_fn(|r| (0..4).map(|k| a[k][r] * b[c][k]).sum()))
}

fn transform_point(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    [
        p[0] * m[0][0] + p[1] * m[1][0] + p[2] * m[2][0] + m[3][0],
        p[0] * m[0][1] + p[1] * m[1][1] + p[2] * m[2][1] + m[3][1],
        p[0] * m[0][2] + p[1] * m[1][2] + p[2] * m[2][2] + m[3][2],
    ]
}

fn transform_direction(m: &[[f32; 4]; 4], v: [f32; 3]) -> [f32; 3] {
    let out = [
        v[0] * m[0][0] + v[1] * m[1][0] + v[2] * m[2][0],
        v[0] * m[0][1] + v[1] * m[1][1] + v[2] * m[2][1],
        v[0] * m[0][2] + v[1] * m[1][2] + v[2] * m[2][2],
    ];
    let len = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2]).sqrt();
    if len > 0.0 && len.is_finite() {
        [out[0] / len, out[1] / len, out[2] / len]
    } else {
        out
    }
}

struct VertexGrid {
    cell: f32,
    buckets: HashMap<(i32, i32, i32), Vec<u32>>,
}

impl VertexGrid {
    fn build(points: &[[f32; 3]], max_distance: f32) -> Self {
        let cell = if max_distance > 0.0 {
            max_distance
        } else {
            extent_cell(points)
        };
        let mut buckets: HashMap<(i32, i32, i32), Vec<u32>> = HashMap::new();
        for (i, p) in points.iter().enumerate() {
            buckets
                .entry(cell_key(*p, cell))
                .or_default()
                .push(i as u32);
        }
        Self { cell, buckets }
    }

    fn nearest(&self, points: &[[f32; 3]], p: [f32; 3]) -> (usize, f32) {
        let (cx, cy, cz) = cell_key(p, self.cell);
        let mut best_i = 0usize;
        let mut best_d = f32::INFINITY;
        let radius = 1i32;
        for dz in -radius..=radius {
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    let key = (
                        cx.saturating_add(dx),
                        cy.saturating_add(dy),
                        cz.saturating_add(dz),
                    );
                    let Some(ids) = self.buckets.get(&key) else {
                        continue;
                    };
                    for &id in ids {
                        let i = id as usize;
                        let d = dist(points[i], p);
                        if d < best_d || (d == best_d && i < best_i) {
                            best_d = d;
                            best_i = i;
                        }
                    }
                }
            }
        }
        if best_d.is_finite() {
            return (best_i, best_d);
        }
        // Outside the 3x3x3 neighborhood: fall back to a bounded full scan.
        for (i, q) in points.iter().enumerate() {
            let d = dist(*q, p);
            if d < best_d || (d == best_d && i < best_i) {
                best_d = d;
                best_i = i;
            }
        }
        (best_i, best_d)
    }
}

fn extent_cell(points: &[[f32; 3]]) -> f32 {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for p in points {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    let dx = (hi[0] - lo[0]).max(hi[1] - lo[1]).max(hi[2] - lo[2]);
    if dx.is_finite() && dx > 0.0 {
        dx
    } else {
        1.0
    }
}

fn cell_key(p: [f32; 3], cell: f32) -> (i32, i32, i32) {
    (
        (p[0] / cell).floor() as i32,
        (p[1] / cell).floor() as i32,
        (p[2] / cell).floor() as i32,
    )
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn merge_garment_resources(
    body: &mut Value,
    body_bin: &mut Vec<u8>,
    garment: &Value,
    garment_bin: &[u8],
) -> Result<usize> {
    let mat_off = array_len(body, "materials");
    let tex_off = array_len(body, "textures");
    let img_off = array_len(body, "images");
    let samp_off = array_len(body, "samplers");
    if array_len(garment, "materials") == 0
        && array_len(garment, "textures") == 0
        && array_len(garment, "images") == 0
    {
        return Ok(mat_off);
    }

    let mut view_map = HashMap::new();
    if let Some(images) = garment.get("images").and_then(Value::as_array) {
        for image in images {
            ensure!(
                image.get("uri").is_none(),
                "Expected embedded garment images"
            );
            if let Some(bv) = image.get("bufferView").and_then(Value::as_u64) {
                let src = bv as usize;
                if let std::collections::hash_map::Entry::Vacant(e) = view_map.entry(src) {
                    let copied = copy_buffer_view(body, body_bin, garment, garment_bin, src)?;
                    e.insert(copied);
                }
            }
        }
    }

    if let Some(samplers) = garment.get("samplers").and_then(Value::as_array) {
        let dest = ensure_array(body, "samplers");
        dest.extend(samplers.iter().cloned());
    }
    if let Some(images) = garment.get("images").and_then(Value::as_array) {
        let dest = ensure_array(body, "images");
        for image in images {
            let mut img = image.clone();
            if let Some(bv) = img.get("bufferView").and_then(Value::as_u64) {
                img["bufferView"] = json!(view_map[&(bv as usize)]);
            }
            dest.push(img);
        }
    }
    if let Some(textures) = garment.get("textures").and_then(Value::as_array) {
        let dest = ensure_array(body, "textures");
        for texture in textures {
            let mut t = texture.clone();
            if let Some(src) = t.get("source").and_then(Value::as_u64) {
                t["source"] = json!(src as usize + img_off);
            }
            if let Some(s) = t.get("sampler").and_then(Value::as_u64) {
                t["sampler"] = json!(s as usize + samp_off);
            }
            dest.push(t);
        }
    }
    if let Some(materials) = garment.get("materials").and_then(Value::as_array) {
        let dest = ensure_array(body, "materials");
        for material in materials {
            dest.push(remap_material(material, tex_off));
        }
    }
    Ok(mat_off)
}

fn copy_buffer_view(
    body: &mut Value,
    body_bin: &mut Vec<u8>,
    garment: &Value,
    garment_bin: &[u8],
    src: usize,
) -> Result<usize> {
    let bv = garment
        .get("bufferViews")
        .and_then(Value::as_array)
        .and_then(|a| a.get(src))
        .ok_or_else(|| anyhow!("Invalid garment bufferView"))?;
    let offset = bv.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let length = bv
        .get("byteLength")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Invalid garment bufferView"))? as usize;
    let end = offset
        .checked_add(length)
        .ok_or_else(|| anyhow!("Invalid garment bufferView"))?;
    ensure!(end <= garment_bin.len(), "Invalid garment bufferView");
    pad4(body_bin);
    let dest_off = body_bin.len();
    body_bin.extend_from_slice(&garment_bin[offset..end]);
    let mut out = Map::new();
    out.insert("buffer".into(), json!(0));
    out.insert("byteOffset".into(), json!(dest_off));
    out.insert("byteLength".into(), json!(length));
    if let Some(stride) = bv.get("byteStride") {
        out.insert("byteStride".into(), stride.clone());
    }
    if let Some(target) = bv.get("target") {
        out.insert("target".into(), target.clone());
    }
    let views = ensure_array(body, "bufferViews");
    let idx = views.len();
    views.push(Value::Object(out));
    Ok(idx)
}

fn remap_material(material: &Value, tex_off: usize) -> Value {
    let mut m = material.clone();
    remap_tex_info(
        m.pointer_mut("/pbrMetallicRoughness/baseColorTexture"),
        tex_off,
    );
    remap_tex_info(
        m.pointer_mut("/pbrMetallicRoughness/metallicRoughnessTexture"),
        tex_off,
    );
    remap_tex_info(m.pointer_mut("/normalTexture"), tex_off);
    remap_tex_info(m.pointer_mut("/occlusionTexture"), tex_off);
    remap_tex_info(m.pointer_mut("/emissiveTexture"), tex_off);
    m
}

fn remap_tex_info(info: Option<&mut Value>, tex_off: usize) {
    if let Some(info) = info {
        if let Some(i) = info.get("index").and_then(Value::as_u64) {
            info["index"] = json!(i as usize + tex_off);
        }
    }
}

fn write_skinned_garment(
    doc: &mut Value,
    bin: &mut Vec<u8>,
    garment: &GarmentMesh,
    joints: &[[u16; 4]],
    weights: &[[f32; 4]],
    body: &BodyMesh,
    material_offset: usize,
) -> Result<usize> {
    let (joint_comp, weight_comp, weight_norm) =
        (body.joint_comp, body.weight_comp, body.weight_norm);
    let mut cursor = 0usize;
    let mut primitives = Vec::new();
    for prim in &garment.primitives {
        let count = prim
            .attributes
            .iter()
            .find(|(k, _)| k == "POSITION")
            .map(|(_, a)| a.count)
            .ok_or_else(|| anyhow!("Garment primitive requires POSITION"))?;
        let mut attrs = Map::new();
        let mut pos_min = [f32::INFINITY; 3];
        let mut pos_max = [f32::NEG_INFINITY; 3];
        for (key, attr) in &prim.attributes {
            let acc = push_accessor(
                doc,
                bin,
                &attr.data,
                &attr.ty,
                attr.component,
                attr.count,
                attr.normalized,
            )?;
            if key == "POSITION" {
                for i in 0..attr.count {
                    let at = i * 12;
                    for a in 0..3 {
                        let v = f32_le(&attr.data, at + a * 4)?;
                        pos_min[a] = pos_min[a].min(v);
                        pos_max[a] = pos_max[a].max(v);
                    }
                }
                doc["accessors"][acc]["min"] = json!(pos_min);
                doc["accessors"][acc]["max"] = json!(pos_max);
            }
            attrs.insert(key.clone(), json!(acc));
        }
        let j_bytes = pack_joints(&joints[cursor..cursor + count], joint_comp)?;
        let w_bytes = pack_weights(&weights[cursor..cursor + count], weight_comp, weight_norm)?;
        let j_acc = push_accessor(doc, bin, &j_bytes, "VEC4", joint_comp, count, false)?;
        let w_acc = push_accessor(doc, bin, &w_bytes, "VEC4", weight_comp, count, weight_norm)?;
        attrs.insert("JOINTS_0".into(), json!(j_acc));
        attrs.insert("WEIGHTS_0".into(), json!(w_acc));
        let (ix_bytes, ix_comp) = pack_indices(&prim.indices);
        let ix_acc = push_accessor(
            doc,
            bin,
            &ix_bytes,
            "SCALAR",
            ix_comp,
            prim.indices.len(),
            false,
        )?;
        let mut p = Map::new();
        p.insert("attributes".into(), Value::Object(attrs));
        p.insert("indices".into(), json!(ix_acc));
        p.insert("mode".into(), json!(MODE_TRIANGLES));
        if let Some(m) = prim.material {
            p.insert("material".into(), json!(m + material_offset));
        }
        primitives.push(Value::Object(p));
        cursor += count;
    }
    ensure!(cursor == joints.len(), "Garment weight count mismatch");
    let mut mesh = Map::new();
    if let Some(name) = &garment.name {
        mesh.insert("name".into(), json!(name));
    }
    mesh.insert("primitives".into(), Value::Array(primitives));
    let meshes = ensure_array(doc, "meshes");
    meshes.clear();
    meshes.push(Value::Object(mesh));
    Ok(0)
}

fn replace_body_mesh(doc: &mut Value, mesh_node: usize, mesh_index: usize) -> Result<()> {
    let nodes = doc
        .get_mut("nodes")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("Invalid body nodes"))?;
    let node = nodes
        .get_mut(mesh_node)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow!("Invalid body mesh node"))?;
    node.insert("mesh".into(), json!(mesh_index));
    node.insert("skin".into(), json!(0));
    node.remove("translation");
    node.remove("rotation");
    node.remove("scale");
    node.remove("matrix");
    Ok(())
}

fn distance_stats(distances: &[f32], body_vertices: usize, max_distance: f32) -> Value {
    let mut min = f32::INFINITY;
    let mut max = 0.0f32;
    let mut sum = 0.0f32;
    for &d in distances {
        min = min.min(d);
        max = max.max(d);
        sum += d;
    }
    if distances.is_empty() {
        min = 0.0;
    }
    json!({
        "method": "nearest-body-vertex",
        "bodyVertices": body_vertices,
        "garmentVertices": distances.len(),
        "maxDistance": max_distance,
        "min": min,
        "max": max,
        "mean": if distances.is_empty() { 0.0 } else { sum / distances.len() as f32 },
    })
}

fn push_accessor(
    doc: &mut Value,
    bin: &mut Vec<u8>,
    data: &[u8],
    ty: &str,
    component: u64,
    count: usize,
    normalized: bool,
) -> Result<usize> {
    pad4(bin);
    let offset = bin.len();
    bin.extend_from_slice(data);
    let views = ensure_array(doc, "bufferViews");
    let bv = views.len();
    views.push(json!({
        "buffer": 0,
        "byteOffset": offset,
        "byteLength": data.len(),
        "target": if ty=="SCALAR"{34963}else{34962},
    }));
    let accessors = ensure_array(doc, "accessors");
    let acc = accessors.len();
    let mut obj = json!({
        "bufferView": bv,
        "componentType": component,
        "count": count,
        "type": ty,
    });
    if normalized {
        obj["normalized"] = json!(true);
    }
    accessors.push(obj);
    Ok(acc)
}

fn pack_joints(joints: &[[u16; 4]], component: u64) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(joints.len() * if component == COMP_U8 { 4 } else { 8 });
    for j in joints {
        for &v in j {
            if component == COMP_U8 {
                ensure!(v <= 255, "Joint index exceeds u8 JOINTS_0");
                out.push(v as u8);
            } else {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    Ok(out)
}

fn pack_weights(weights: &[[f32; 4]], component: u64, normalized: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for w in weights {
        for &v in w {
            ensure!(v.is_finite(), "Invalid skin weight");
            match (component, normalized) {
                (COMP_F32, _) => out.extend_from_slice(&v.to_le_bytes()),
                (COMP_U8, true) => out.push((v.clamp(0.0, 1.0) * 255.0).round() as u8),
                (COMP_U16, true) => {
                    let q = (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
                    out.extend_from_slice(&q.to_le_bytes());
                }
                _ => bail!("Unsupported WEIGHTS_0 component type"),
            }
        }
    }
    Ok(out)
}

fn pack_indices(indices: &[u32]) -> (Vec<u8>, u64) {
    let max = indices.iter().copied().max().unwrap_or(0);
    if max <= 255 {
        (indices.iter().map(|&i| i as u8).collect(), COMP_U8)
    } else if max <= u16::MAX as u32 {
        let mut out = Vec::with_capacity(indices.len() * 2);
        for &i in indices {
            out.extend_from_slice(&(i as u16).to_le_bytes());
        }
        (out, COMP_U16)
    } else {
        let mut out = Vec::with_capacity(indices.len() * 4);
        for &i in indices {
            out.extend_from_slice(&i.to_le_bytes());
        }
        (out, COMP_U32)
    }
}

fn pack_vec3(v: &[[f32; 3]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 12);
    for p in v {
        for c in p {
            out.extend_from_slice(&c.to_le_bytes());
        }
    }
    out
}

fn read_joints(attr: &Attr, i: usize) -> Result<[u16; 4]> {
    let width = if attr.component == COMP_U8 { 1 } else { 2 };
    let at = i * 4 * width;
    let mut out = [0u16; 4];
    for (k, slot) in out.iter_mut().enumerate() {
        *slot = if width == 1 {
            *attr
                .data
                .get(at + k)
                .ok_or_else(|| anyhow!("Invalid JOINTS_0"))? as u16
        } else {
            u16::from_le_bytes(
                attr.data
                    .get(at + k * 2..at + k * 2 + 2)
                    .ok_or_else(|| anyhow!("Invalid JOINTS_0"))?
                    .try_into()
                    .unwrap(),
            )
        };
    }
    Ok(out)
}

fn read_weights(attr: &Attr, i: usize) -> Result<[f32; 4]> {
    let mut out = [0f32; 4];
    match attr.component {
        COMP_F32 => {
            let at = i * 16;
            for (k, slot) in out.iter_mut().enumerate() {
                *slot = f32_le(&attr.data, at + k * 4)?;
            }
        }
        COMP_U8 => {
            let at = i * 4;
            for (k, slot) in out.iter_mut().enumerate() {
                let b = *attr
                    .data
                    .get(at + k)
                    .ok_or_else(|| anyhow!("Invalid WEIGHTS_0"))?;
                *slot = b as f32 / 255.0;
            }
        }
        COMP_U16 => {
            let at = i * 8;
            for (k, slot) in out.iter_mut().enumerate() {
                let v = u16::from_le_bytes(
                    attr.data
                        .get(at + k * 2..at + k * 2 + 2)
                        .ok_or_else(|| anyhow!("Invalid WEIGHTS_0"))?
                        .try_into()
                        .unwrap(),
                );
                *slot = v as f32 / 65535.0;
            }
        }
        _ => bail!("Unsupported WEIGHTS_0 component type"),
    }
    Ok(out)
}

fn read_index(attr: &Attr, i: usize) -> Result<u32> {
    Ok(match attr.component {
        COMP_U8 => *attr.data.get(i).ok_or_else(|| anyhow!("Invalid index"))? as u32,
        COMP_U16 => {
            let at = i * 2;
            u16::from_le_bytes(
                attr.data
                    .get(at..at + 2)
                    .ok_or_else(|| anyhow!("Invalid index"))?
                    .try_into()
                    .unwrap(),
            ) as u32
        }
        COMP_U32 => {
            let at = i * 4;
            u32::from_le_bytes(
                attr.data
                    .get(at..at + 4)
                    .ok_or_else(|| anyhow!("Invalid index"))?
                    .try_into()
                    .unwrap(),
            )
        }
        _ => bail!("Unsupported index component type"),
    })
}

fn attr_index(attrs: &Map<String, Value>, name: &str) -> Result<usize> {
    attrs
        .get(name)
        .and_then(Value::as_u64)
        .map(|i| i as usize)
        .ok_or_else(|| anyhow!("Missing {name}"))
}

fn array_len(doc: &Value, key: &str) -> usize {
    doc.get(key)
        .and_then(Value::as_array)
        .map(|a| a.len())
        .unwrap_or(0)
}

fn ensure_array<'a>(doc: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    let obj = doc.as_object_mut().expect("glTF document");
    if !obj.get(key).map(Value::is_array).unwrap_or(false) {
        obj.insert(key.into(), json!([]));
    }
    obj.get_mut(key).unwrap().as_array_mut().unwrap()
}

fn set_buffer_length(doc: &mut Value, len: usize) -> Result<()> {
    let buffers = doc
        .get_mut("buffers")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("Requires a self-contained GLB"))?;
    ensure!(buffers.len() == 1, "Requires a self-contained GLB");
    buffers[0]
        .as_object_mut()
        .ok_or_else(|| anyhow!("Invalid glTF buffer"))?
        .insert("byteLength".into(), json!(len));
    Ok(())
}

fn check_embedded(doc: &Value, label: &str) -> Result<()> {
    if doc
        .get("extensionsRequired")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|ext| ext.as_str() != Some("KHR_materials_unlit"))
    {
        bail!("{label} GLB requires an unsupported extension");
    }
    let buffers = doc
        .get("buffers")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("{label} requires a self-contained GLB"))?;
    ensure!(
        buffers.len() == 1 && buffers[0].get("uri").is_none(),
        "{label} requires a self-contained GLB"
    );
    if let Some(images) = doc.get("images").and_then(Value::as_array) {
        ensure!(
            images.iter().all(|i| i.get("uri").is_none()),
            "{label} requires embedded images"
        );
    }
    if let Some(accessors) = doc.get("accessors").and_then(Value::as_array) {
        ensure!(
            accessors.iter().all(|a| a.get("sparse").is_none()),
            "Sparse accessors are not supported"
        );
    }
    Ok(())
}

fn type_elems(ty: &str) -> Result<usize> {
    Ok(match ty {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT4" => 16,
        _ => bail!("Unsupported accessor type {ty}"),
    })
}

fn comp_width(component: u64) -> Result<usize> {
    Ok(match component {
        COMP_U8 => 1,
        COMP_U16 => 2,
        COMP_U32 | COMP_F32 => 4,
        _ => bail!("Unsupported component type {component}"),
    })
}

fn f32_le(data: &[u8], at: usize) -> Result<f32> {
    let bytes = data
        .get(at..at + 4)
        .ok_or_else(|| anyhow!("Truncated accessor"))?;
    Ok(f32::from_le_bytes(bytes.try_into().unwrap()))
}

fn pad4(bin: &mut Vec<u8>) {
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn append_f32(bin: &mut Vec<u8>, vals: &[f32]) {
        for v in vals {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }

    fn body_glb() -> Vec<u8> {
        let mut bin = Vec::new();
        append_f32(&mut bin, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let pos_len = bin.len();
        // JOINTS_0 u16: v0->j0, v1->j1, v2->j0
        for j in [0u16, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0] {
            bin.extend_from_slice(&j.to_le_bytes());
        }
        let joints_off = pos_len;
        let joints_len = bin.len() - joints_off;
        append_f32(
            &mut bin,
            &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0],
        );
        let weights_off = joints_off + joints_len;
        let weights_len = bin.len() - weights_off;
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let idx_off = weights_off + weights_len;
        let idx_len = bin.len() - idx_off;
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        // inverse bind: identity, then translate -1 on x (column-major)
        let ibm: [f32; 32] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, //
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 1.0,
        ];
        let ibm_off = bin.len();
        append_f32(&mut bin, &ibm);
        let ibm_len = bin.len() - ibm_off;
        let time_off = bin.len();
        append_f32(&mut bin, &[0.0, 1.0]);
        let anim_off = bin.len();
        append_f32(&mut bin, &[1.0, 0.0, 0.0, 1.2, 0.0, 0.0]);
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0, 3]}],
            "nodes": [
                {"name": "root", "children": [1, 2]},
                {"name": "j0"},
                {"name": "j1", "translation": [1.0, 0.0, 0.0]},
                {"name": "body", "mesh": 0, "skin": 0}
            ],
            "meshes": [{
                "primitives": [{
                    "attributes": {"POSITION": 0, "JOINTS_0": 1, "WEIGHTS_0": 2},
                    "indices": 3,
                    "mode": 4
                }]
            }],
            "skins": [{"joints": [1, 2], "inverseBindMatrices": 4, "skeleton": 0}],
            "animations": [{
                "name": "shift",
                "channels": [{"sampler": 0, "target": {"node": 2, "path": "translation"}}],
                "samplers": [{"input": 5, "output": 6, "interpolation": "LINEAR"}]
            }],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0,0,0], "max": [1,1,0]},
                {"bufferView": 1, "componentType": 5123, "count": 3, "type": "VEC4"},
                {"bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC4"},
                {"bufferView": 3, "componentType": 5123, "count": 3, "type": "SCALAR"},
                {"bufferView": 4, "componentType": 5126, "count": 2, "type": "MAT4"},
                {"bufferView": 5, "componentType": 5126, "count": 2, "type": "SCALAR"},
                {"bufferView": 6, "componentType": 5126, "count": 2, "type": "VEC3"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": pos_len},
                {"buffer": 0, "byteOffset": joints_off, "byteLength": joints_len},
                {"buffer": 0, "byteOffset": weights_off, "byteLength": weights_len},
                {"buffer": 0, "byteOffset": idx_off, "byteLength": idx_len},
                {"buffer": 0, "byteOffset": ibm_off, "byteLength": ibm_len},
                {"buffer": 0, "byteOffset": time_off, "byteLength": 8},
                {"buffer": 0, "byteOffset": anim_off, "byteLength": 24}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        write_glb(&doc, &bin).unwrap()
    }

    fn garment_glb(positions: &[[f32; 3]], translation: Option<[f32; 3]>) -> Vec<u8> {
        let mut bin = Vec::new();
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for p in positions {
            append_f32(&mut bin, p);
            for a in 0..3 {
                lo[a] = lo[a].min(p[a]);
                hi[a] = hi[a].max(p[a]);
            }
        }
        let pos_len = bin.len();
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let idx_off = pos_len;
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let mut node = json!({"name": "cloth", "mesh": 0});
        if let Some(t) = translation {
            node["translation"] = json!(t);
        }
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [node],
            "meshes": [{
                "name": "shirt",
                "primitives": [{
                    "attributes": {"POSITION": 0},
                    "indices": 1,
                    "mode": 4,
                    "material": 0
                }]
            }],
            "materials": [{"name": "cloth", "pbrMetallicRoughness": {"baseColorFactor": [0.2, 0.3, 0.8, 1.0]}}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": lo, "max": hi},
                {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": pos_len},
                {"buffer": 0, "byteOffset": idx_off, "byteLength": 6}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        write_glb(&doc, &bin).unwrap()
    }

    #[test]
    fn transfers_nearest_weights_and_keeps_rig() {
        let body = body_glb();
        let garment = garment_glb(
            &[[0.02, 0.0, 0.0], [1.01, 0.0, 0.0], [0.0, 0.98, 0.0]],
            None,
        );
        let (out, stats) = bind(&body, &garment, 0.1).unwrap();
        assert_eq!(stats["garmentVertices"], 3);
        assert_eq!(stats["bodyVertices"], 3);
        assert!(stats["max"].as_f64().unwrap() < 0.05);
        let gltf = gltf::Gltf::from_slice(&out).unwrap();
        assert_eq!(gltf.skins().count(), 1);
        assert_eq!(gltf.animations().count(), 1);
        assert_eq!(gltf.animations().next().unwrap().name(), Some("shift"));
        let mesh_node = gltf.nodes().find(|n| n.mesh().is_some()).unwrap();
        assert!(mesh_node.skin().is_some());
        let prim = mesh_node.mesh().unwrap().primitives().next().unwrap();
        let reader = prim.reader(|_| gltf.blob.as_deref());
        let joints: Vec<_> = reader.read_joints(0).unwrap().into_u16().collect();
        assert_eq!(joints[0][0], 0);
        assert_eq!(joints[1][0], 1);
        assert_eq!(joints[2][0], 0);
        let positions: Vec<_> = reader.read_positions().unwrap().collect();
        assert_eq!(positions.len(), 3);
        assert!((positions[1][0] - 1.01).abs() < 1e-5);
        assert_eq!(gltf.materials().count(), 1);
    }

    #[test]
    fn applies_garment_node_translation() {
        let body = body_glb();
        let garment = garment_glb(
            &[[-0.98, 0.0, 0.0], [0.01, 0.0, 0.0], [-1.0, 0.98, 0.0]],
            Some([1.0, 0.0, 0.0]),
        );
        let (out, _) = bind(&body, &garment, 0.1).unwrap();
        let gltf = gltf::Gltf::from_slice(&out).unwrap();
        let prim = gltf.meshes().next().unwrap().primitives().next().unwrap();
        let reader = prim.reader(|_| gltf.blob.as_deref());
        let joints: Vec<_> = reader.read_joints(0).unwrap().into_u16().collect();
        assert_eq!(joints[1][0], 1);
        let positions: Vec<_> = reader.read_positions().unwrap().collect();
        assert!((positions[1][0] - 1.01).abs() < 1e-4);
    }

    #[test]
    fn rejects_vertices_beyond_max_distance() {
        let body = body_glb();
        let garment = garment_glb(&[[5.0, 0.0, 0.0], [6.0, 0.0, 0.0], [5.0, 1.0, 0.0]], None);
        let err = bind(&body, &garment, 0.1).unwrap_err().to_string();
        assert!(err.contains("max_distance"), "{err}");
    }

    #[test]
    fn rejects_unskinned_body_and_bad_radius() {
        let garment = garment_glb(&[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], None);
        let err = bind(&garment, &garment, 0.2).unwrap_err().to_string();
        assert!(err.contains("skinned") || err.contains("body"), "{err}");
        let err = bind(&body_glb(), &garment, f32::NAN)
            .unwrap_err()
            .to_string();
        assert!(err.contains("max_distance"), "{err}");
    }
    #[test]
    fn profile_and_bone_mask_follow_the_selected_region() {
        let body = body_glb();
        let item = garment_glb(&[[0.0, 0.0, 0.1], [1.0, 0.0, 0.1], [0.0, 1.0, 0.1]], None);
        let settings = json!({"bones":["j0"],"depthProfile":[[0.,2.,0.],[1.,1.,0.05]]});
        let (out, _) = bind_with(&body, &item, 1.2, &settings).unwrap();
        let doc = gltf::Gltf::from_slice(&out).unwrap();
        let p = doc.meshes().next().unwrap().primitives().next().unwrap();
        let reader = p.reader(|_| doc.blob.as_deref());
        let z: Vec<_> = reader.read_positions().unwrap().map(|p| p[2]).collect();
        assert_eq!(z, vec![0.2, 0.2, 0.15]);
        assert!(reader.read_joints(0).unwrap().into_u16().all(|x| x[0] == 0));
        assert!(bind_with(&body, &item, 0.25, &settings).is_err());
        for bad in [
            json!({"bones":["missing"]}),
            json!({"bones":["j1","j1"]}),
            json!({"depthProfile":[[1.,1.,0.],[0.,2.,0.]]}),
        ] {
            assert!(bind_with(&body, &item, 1.2, &bad).is_err());
        }
    }
}

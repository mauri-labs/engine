//! Split a static single-primitive triangle GLB into named mesh parts.
//!
//! Each group lists face indices into the original primitive. Attributes and
//! indices are compacted per part. Materials and embedded textures are kept.
//! Optional normalize scales each part to unit height with bottom-center at the origin.

use crate::kit::{parse_glb, write_glb};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

const MODE_TRIANGLES: u64 = 4;
const COMPONENT_I8: u64 = 5120;
const COMPONENT_U8: u64 = 5121;
const COMPONENT_I16: u64 = 5122;
const COMPONENT_U16: u64 = 5123;
const COMPONENT_U32: u64 = 5125;
const COMPONENT_F32: u64 = 5126;
const ARRAY_BUFFER: u64 = 34962;
const ELEMENT_ARRAY_BUFFER: u64 = 34963;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_VERTICES: usize = 250_000;
const MAX_TRIANGLES: usize = 500_000;
const MAX_GROUPS: usize = 256;
const MAX_NAME: usize = 128;
const MAX_ATTRS: usize = 16;
const UNLIT: &str = "KHR_materials_unlit";

/// Split `bytes` into one GLB whose nodes match `groups`.
///
/// Face indices address triangles of the single input primitive. Unused faces
/// and vertices are dropped. When `normalize` is true, each part is scaled to
/// unit height and translated so the AABB bottom-center sits at the origin.
pub fn split(bytes: &[u8], groups: &[(String, Vec<usize>)], normalize: bool) -> Result<Vec<u8>> {
    ensure!(bytes.len() <= MAX_BYTES, "GLB too large");
    ensure!(!groups.is_empty(), "Expected at least one group");
    ensure!(groups.len() <= MAX_GROUPS, "Too many groups");
    for (name, faces) in groups {
        ensure!(
            !name.is_empty() && name.len() <= MAX_NAME,
            "Invalid group name"
        );
        ensure!(!faces.is_empty(), "Empty group {name}");
    }

    crate::kit::check(bytes)?;
    let (doc, bin) = parse_glb(bytes)?;
    let src = load_source(&doc, &bin)?;
    let tri_count = src.indices.len() / 3;
    ensure!(
        tri_count > 0 && tri_count <= MAX_TRIANGLES,
        "Invalid triangle count"
    );

    let mut packed = Packed::default();
    packed.copy_material_graph(&doc, &bin, src.material)?;

    let mut nodes = Vec::with_capacity(groups.len());
    let mut meshes = Vec::with_capacity(groups.len());
    for (name, faces) in groups {
        let mut seen = HashSet::new();
        let mut selected = Vec::with_capacity(faces.len() * 3);
        for &face in faces {
            ensure!(face < tri_count, "Face index {face} out of range");
            ensure!(seen.insert(face), "Duplicate face index {face} in {name}");
            let base = face * 3;
            selected.extend_from_slice(&src.indices[base..base + 3]);
        }
        let part = compact_part(&src, &selected, normalize)?;
        let mesh_i = meshes.len();
        meshes.push(packed.push_part(&part)?);
        nodes.push(json!({
            "name": name,
            "mesh": mesh_i,
        }));
    }

    packed.finish(nodes, meshes)
}

struct Source {
    attributes: Vec<Attr>,
    indices: Vec<u32>,
    material: Option<usize>,
    vertex_count: usize,
}

struct Attr {
    name: String,
    ty: String,
    component: u64,
    normalized: bool,
    stride: usize,
    data: Vec<u8>,
}

struct Part {
    attributes: Vec<Attr>,
    indices: Vec<u32>,
}

#[derive(Default)]
struct Packed {
    bin: Vec<u8>,
    accessors: Vec<Value>,
    buffer_views: Vec<Value>,
    materials: Vec<Value>,
    textures: Vec<Value>,
    images: Vec<Value>,
    samplers: Vec<Value>,
    extensions_used: Vec<Value>,
}

impl Packed {
    fn copy_material_graph(
        &mut self,
        doc: &Value,
        bin: &[u8],
        material: Option<usize>,
    ) -> Result<()> {
        let Some(mat_i) = material else {
            return Ok(());
        };
        let mats = doc
            .get("materials")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("Invalid material index"))?;
        let mat = mats
            .get(mat_i)
            .ok_or_else(|| anyhow!("Invalid material index"))?
            .clone();
        let mut used_tex = Vec::new();
        collect_texture_indices(&mat, &mut used_tex);
        used_tex.sort_unstable();
        used_tex.dedup();

        let textures = doc.get("textures").and_then(Value::as_array);
        let images = doc.get("images").and_then(Value::as_array);
        let samplers = doc.get("samplers").and_then(Value::as_array);
        let mut tex_map = HashMap::new();
        let mut img_map = HashMap::new();
        let mut samp_map = HashMap::new();

        for &ti in &used_tex {
            let tex = textures
                .and_then(|a| a.get(ti))
                .ok_or_else(|| anyhow!("Invalid texture index"))?;
            if let Some(si) = tex.get("sampler").and_then(Value::as_u64) {
                let si = si as usize;
                if let std::collections::hash_map::Entry::Vacant(e) = samp_map.entry(si) {
                    let samp = samplers
                        .and_then(|a| a.get(si))
                        .ok_or_else(|| anyhow!("Invalid sampler index"))?
                        .clone();
                    e.insert(self.samplers.len());
                    self.samplers.push(samp);
                }
            }
            let src_img = tex
                .get("source")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("Invalid image index"))? as usize;
            if let std::collections::hash_map::Entry::Vacant(e) = img_map.entry(src_img) {
                let img = images
                    .and_then(|a| a.get(src_img))
                    .ok_or_else(|| anyhow!("Invalid image index"))?;
                ensure!(
                    img.get("uri").is_none(),
                    "External image URI is not supported"
                );
                let bv = img
                    .get("bufferView")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("Image requires embedded bufferView"))?
                    as usize;
                let bytes = read_view_bytes(doc, bin, bv)?;
                let view = self.push_bytes(&bytes, None);
                let mut out = Map::new();
                if let Some(name) = img.get("name") {
                    out.insert("name".into(), name.clone());
                }
                if let Some(mime) = img.get("mimeType") {
                    out.insert("mimeType".into(), mime.clone());
                }
                out.insert("bufferView".into(), json!(view));
                e.insert(self.images.len());
                self.images.push(Value::Object(out));
            }
            let mut out_tex = tex.clone();
            if let Some(obj) = out_tex.as_object_mut() {
                if let Some(si) = tex.get("sampler").and_then(Value::as_u64) {
                    obj.insert("sampler".into(), json!(samp_map[&(si as usize)]));
                }
                obj.insert("source".into(), json!(img_map[&src_img]));
            }
            tex_map.insert(ti, self.textures.len());
            self.textures.push(out_tex);
        }

        let mut out_mat = mat;
        remap_texture_indices(&mut out_mat, &tex_map)?;
        if material_uses_unlit(&out_mat) {
            self.extensions_used.push(json!(UNLIT));
        }
        self.materials.push(out_mat);
        Ok(())
    }

    fn push_part(&mut self, part: &Part) -> Result<Value> {
        let mut attrs = Map::new();
        for attr in &part.attributes {
            let view = self.push_bytes(&attr.data, Some(ARRAY_BUFFER));
            let acc = self.accessors.len();
            let mut accessor = json!({
                "bufferView": view,
                "componentType": attr.component,
                "count": attr.data.len() / attr.stride,
                "type": attr.ty,
            });
            if attr.normalized {
                accessor["normalized"] = json!(true);
            }
            if attr.name == "POSITION" {
                let (min, max) = position_minmax(&attr.data)?;
                accessor["min"] = json!(min);
                accessor["max"] = json!(max);
            }
            self.accessors.push(accessor);
            attrs.insert(attr.name.clone(), json!(acc));
        }
        let (component, raw) = encode_indices(&part.indices);
        let view = self.push_bytes(&raw, Some(ELEMENT_ARRAY_BUFFER));
        let acc = self.accessors.len();
        let min_i = part.indices.iter().copied().min().unwrap_or(0);
        let max_i = part.indices.iter().copied().max().unwrap_or(0);
        self.accessors.push(json!({
            "bufferView": view,
            "componentType": component,
            "count": part.indices.len(),
            "type": "SCALAR",
            "min": [min_i],
            "max": [max_i],
        }));
        let mut prim = json!({
            "attributes": attrs,
            "indices": acc,
            "mode": MODE_TRIANGLES,
        });
        if !self.materials.is_empty() {
            prim["material"] = json!(0);
        }
        Ok(json!({ "primitives": [prim] }))
    }

    fn push_bytes(&mut self, data: &[u8], target: Option<u64>) -> usize {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
        let offset = self.bin.len();
        self.bin.extend_from_slice(data);
        let mut view = json!({
            "buffer": 0,
            "byteOffset": offset,
            "byteLength": data.len(),
        });
        if let Some(t) = target {
            view["target"] = json!(t);
        }
        let i = self.buffer_views.len();
        self.buffer_views.push(view);
        i
    }

    fn finish(mut self, nodes: Vec<Value>, meshes: Vec<Value>) -> Result<Vec<u8>> {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
        let scene_nodes: Vec<usize> = (0..nodes.len()).collect();
        let mut doc = json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": scene_nodes }],
            "nodes": nodes,
            "meshes": meshes,
            "accessors": self.accessors,
            "bufferViews": self.buffer_views,
            "buffers": [{ "byteLength": self.bin.len() }],
        });
        let obj = doc.as_object_mut().unwrap();
        if !self.materials.is_empty() {
            obj.insert("materials".into(), Value::Array(self.materials));
        }
        if !self.textures.is_empty() {
            obj.insert("textures".into(), Value::Array(self.textures));
        }
        if !self.images.is_empty() {
            obj.insert("images".into(), Value::Array(self.images));
        }
        if !self.samplers.is_empty() {
            obj.insert("samplers".into(), Value::Array(self.samplers));
        }
        if !self.extensions_used.is_empty() {
            obj.insert("extensionsUsed".into(), Value::Array(self.extensions_used));
        }
        let out = write_glb(&doc, &self.bin)?;
        gltf::Gltf::from_slice(&out).context("Invalid split GLB")?;
        Ok(out)
    }
}

fn load_source(doc: &Value, bin: &[u8]) -> Result<Source> {
    check_supported(doc)?;
    let meshes = doc
        .get("meshes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected a single mesh"))?;
    ensure!(meshes.len() == 1, "Expected a single mesh");
    let prims = meshes[0]
        .get("primitives")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected mesh primitives"))?;
    ensure!(prims.len() == 1, "Expected a single primitive");
    let prim = &prims[0];
    let mode = prim
        .get("mode")
        .and_then(Value::as_u64)
        .unwrap_or(MODE_TRIANGLES);
    ensure!(
        mode == MODE_TRIANGLES,
        "Only triangle primitives are supported"
    );
    if prim
        .pointer("/extensions/KHR_draco_mesh_compression")
        .is_some()
    {
        bail!("Decode Draco meshes before split");
    }
    if prim
        .get("targets")
        .and_then(Value::as_array)
        .is_some_and(|t| !t.is_empty())
    {
        bail!("Morph targets are not supported");
    }
    let attrs_obj = prim
        .get("attributes")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("Expected primitive attributes"))?;
    ensure!(
        attrs_obj.contains_key("POSITION"),
        "A mesh requires float POSITION/VEC3"
    );
    ensure!(attrs_obj.len() <= MAX_ATTRS, "Too many attributes");
    ensure!(
        attrs_obj
            .keys()
            .all(|k| !k.starts_with("JOINTS_") && !k.starts_with("WEIGHTS_")),
        "Skinned attributes are not supported"
    );

    let mut names: Vec<&String> = attrs_obj.keys().collect();
    names.sort_by(|a, b| attr_order(a).cmp(&attr_order(b)).then(a.cmp(b)));
    let mut attributes = Vec::with_capacity(names.len());
    let mut vertex_count = None;
    for name in names {
        ensure!(supported_attr(name), "Unsupported attribute {name}");
        let acc_i = attrs_obj[name]
            .as_u64()
            .ok_or_else(|| anyhow!("Invalid attribute index"))? as usize;
        let attr = read_attribute(doc, bin, name, acc_i)?;
        let count = attr.data.len() / attr.stride;
        if let Some(n) = vertex_count {
            ensure!(n == count, "Vertex attribute length mismatch");
        } else {
            vertex_count = Some(count);
        }
        attributes.push(attr);
    }
    let vertex_count =
        vertex_count.ok_or_else(|| anyhow!("A mesh requires float POSITION/VEC3"))?;
    ensure!(
        vertex_count > 0 && vertex_count <= MAX_VERTICES,
        "Invalid vertex count"
    );
    let pos = attributes
        .iter()
        .find(|a| a.name == "POSITION")
        .ok_or_else(|| anyhow!("A mesh requires float POSITION/VEC3"))?;
    ensure!(
        pos.ty == "VEC3" && pos.component == COMPONENT_F32 && !pos.normalized,
        "A mesh requires float POSITION/VEC3"
    );
    check_finite_positions(&pos.data)?;

    let indices = if let Some(ix) = prim.get("indices").and_then(Value::as_u64) {
        read_indices(doc, bin, ix as usize)?
    } else {
        (0..vertex_count as u32).collect()
    };
    ensure!(
        !indices.is_empty() && indices.len().is_multiple_of(3),
        "Invalid triangle index count"
    );
    ensure!(
        indices.iter().all(|&i| (i as usize) < vertex_count),
        "Index out of range"
    );
    let material = prim
        .get("material")
        .and_then(Value::as_u64)
        .map(|m| m as usize);
    if let Some(m) = material {
        let mats = doc.get("materials").and_then(Value::as_array);
        ensure!(mats.is_some_and(|a| m < a.len()), "Invalid material index");
    }
    Ok(Source {
        attributes,
        indices,
        material,
        vertex_count,
    })
}

fn check_supported(doc: &Value) -> Result<()> {
    ensure!(
        doc.pointer("/asset/version").and_then(Value::as_str) == Some("2.0"),
        "Expected glTF 2.0"
    );
    if let Some(req) = doc.get("extensionsRequired").and_then(Value::as_array) {
        for ext in req {
            ensure!(
                ext.as_str() == Some(UNLIT),
                "Unsupported required GLB extension"
            );
        }
    }
    if let Some(used) = doc.get("extensionsUsed").and_then(Value::as_array) {
        for ext in used {
            ensure!(ext.as_str() == Some(UNLIT), "Unsupported GLB extension");
        }
    }
    if doc
        .get("bufferViews")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|v| {
            v.pointer("/extensions/EXT_meshopt_compression").is_some()
                || v.pointer("/extensions/KHR_meshopt_compression").is_some()
        })
    {
        bail!("Decode compressed mesh buffers before split");
    }
    for key in ["skins", "animations", "cameras"] {
        if doc
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            bail!("Expected a static mesh");
        }
    }
    let buffers = doc
        .get("buffers")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Requires a self-contained GLB"))?;
    ensure!(
        buffers.len() == 1 && buffers[0].get("uri").is_none(),
        "Requires a self-contained GLB"
    );
    if let Some(images) = doc.get("images").and_then(Value::as_array) {
        ensure!(
            images.iter().all(|i| i.get("uri").is_none()),
            "External image URI is not supported"
        );
    }
    if let Some(accessors) = doc.get("accessors").and_then(Value::as_array) {
        ensure!(
            accessors.iter().all(|a| a.get("sparse").is_none()),
            "Sparse accessors are not supported"
        );
    }

    let scenes = doc
        .get("scenes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected a single identity root"))?;
    ensure!(scenes.len() == 1, "Expected a single identity root");
    let roots = scenes[0]
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected a single identity root"))?;
    ensure!(roots.len() == 1, "Expected a single identity root");
    let root_i = roots[0]
        .as_u64()
        .ok_or_else(|| anyhow!("Expected a single identity root"))? as usize;
    let nodes = doc
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected a single identity root"))?;
    ensure!(
        nodes.len() == 1 && root_i == 0,
        "Expected a single identity root"
    );
    let node = &nodes[0];
    ensure!(
        node.get("mesh").and_then(Value::as_u64) == Some(0),
        "Expected a single identity root mesh"
    );
    ensure!(
        node.get("children").is_none(),
        "Expected a single identity root"
    );
    ensure!(
        node.get("skin").is_none() && node.get("camera").is_none() && node.get("weights").is_none(),
        "Expected a static mesh"
    );
    ensure!(identity_node(node), "Expected an identity root transform");
    Ok(())
}

fn identity_node(node: &Value) -> bool {
    if let Some(m) = node.get("matrix") {
        let Some(vals) = m.as_array() else {
            return false;
        };
        if vals.len() != 16 {
            return false;
        }
        let ident = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        return vals.iter().zip(ident).all(|(v, e)| v.as_f64() == Some(e));
    }
    fn vec_eq(v: Option<&Value>, expect: &[f64]) -> bool {
        match v {
            None => true,
            Some(Value::Array(a)) if a.len() == expect.len() => {
                a.iter().zip(expect).all(|(x, e)| x.as_f64() == Some(*e))
            }
            _ => false,
        }
    }
    vec_eq(node.get("translation"), &[0.0, 0.0, 0.0])
        && vec_eq(node.get("rotation"), &[0.0, 0.0, 0.0, 1.0])
        && vec_eq(node.get("scale"), &[1.0, 1.0, 1.0])
}

fn compact_part(src: &Source, selected: &[u32], normalize: bool) -> Result<Part> {
    let mut map = vec![u32::MAX; src.vertex_count];
    let mut order = Vec::new();
    let mut indices = Vec::with_capacity(selected.len());
    for &old in selected {
        let oi = old as usize;
        if map[oi] == u32::MAX {
            map[oi] = order.len() as u32;
            order.push(oi);
        }
        indices.push(map[oi]);
    }
    let mut attributes = Vec::with_capacity(src.attributes.len());
    for attr in &src.attributes {
        let mut data = Vec::with_capacity(order.len() * attr.stride);
        for &vi in &order {
            let at = vi * attr.stride;
            data.extend_from_slice(&attr.data[at..at + attr.stride]);
        }
        attributes.push(Attr {
            name: attr.name.clone(),
            ty: attr.ty.clone(),
            component: attr.component,
            normalized: attr.normalized,
            stride: attr.stride,
            data,
        });
    }
    if normalize {
        let pos = attributes
            .iter_mut()
            .find(|a| a.name == "POSITION")
            .ok_or_else(|| anyhow!("A mesh requires float POSITION/VEC3"))?;
        normalize_positions(&mut pos.data)?;
    }
    Ok(Part {
        attributes,
        indices,
    })
}

fn normalize_positions(data: &mut [u8]) -> Result<()> {
    ensure!(
        data.len().is_multiple_of(12),
        "A mesh requires float POSITION/VEC3"
    );
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for chunk in data.as_chunks::<12>().0 {
        for i in 0..3 {
            let v = f32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
            ensure!(v.is_finite(), "Invalid position");
            min[i] = min[i].min(v);
            max[i] = max[i].max(v);
        }
    }
    let height = max[1] - min[1];
    ensure!(
        height.is_finite() && height > 0.0,
        "Cannot normalize zero height"
    );
    let cx = (min[0] + max[0]) * 0.5;
    let cz = (min[2] + max[2]) * 0.5;
    let scale = 1.0 / height;
    for chunk in data.as_chunks_mut::<12>().0 {
        let mut p = [0.0f32; 3];
        for i in 0..3 {
            p[i] = f32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        p[0] = (p[0] - cx) * scale;
        p[1] = (p[1] - min[1]) * scale;
        p[2] = (p[2] - cz) * scale;
        ensure!(
            p.iter().all(|v| v.is_finite()),
            "Invalid normalized position"
        );
        for i in 0..3 {
            chunk[i * 4..i * 4 + 4].copy_from_slice(&p[i].to_le_bytes());
        }
    }
    Ok(())
}

fn read_attribute(doc: &Value, bin: &[u8], name: &str, acc_i: usize) -> Result<Attr> {
    let acc = accessor(doc, acc_i)?;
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
    let elems = type_count(&ty)?;
    let width = component_width(component)?;
    let stride = elems * width;
    let normalized = acc
        .get("normalized")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let bv = acc
        .get("bufferView")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Invalid glTF accessor"))? as usize;
    let (base, len, view_stride) = view_range(doc, bin, bv)?;
    let extra = acc.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let start = base
        .checked_add(extra)
        .ok_or_else(|| anyhow!("Invalid glTF accessor"))?;
    let step = view_stride.unwrap_or(stride);
    ensure!(step >= stride, "Invalid glTF bufferView");
    if count > 0 {
        let last = start
            .checked_add(
                (count - 1)
                    .checked_mul(step)
                    .ok_or_else(|| anyhow!("Invalid glTF accessor"))?,
            )
            .and_then(|n| n.checked_add(stride))
            .ok_or_else(|| anyhow!("Invalid glTF accessor"))?;
        ensure!(
            last <= base + len && last <= bin.len(),
            "Invalid glTF accessor"
        );
    }
    let mut data = Vec::with_capacity(count.saturating_mul(stride));
    for i in 0..count {
        let at = start + i * step;
        data.extend_from_slice(&bin[at..at + stride]);
    }
    Ok(Attr {
        name: name.to_string(),
        ty,
        component,
        normalized,
        stride,
        data,
    })
}

fn read_indices(doc: &Value, bin: &[u8], acc_i: usize) -> Result<Vec<u32>> {
    let acc = accessor(doc, acc_i)?;
    ensure!(
        acc.get("type").and_then(Value::as_str) == Some("SCALAR"),
        "Invalid triangle index count"
    );
    ensure!(
        acc.get("sparse").is_none(),
        "Sparse accessors are not supported"
    );
    ensure!(
        acc.get("normalized").and_then(Value::as_bool) != Some(true),
        "Invalid triangle index count"
    );
    let count = acc
        .get("count")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Invalid triangle index count"))? as usize;
    let component = acc
        .get("componentType")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Invalid glTF accessor"))?;
    let width = match component {
        COMPONENT_U8 => 1usize,
        COMPONENT_U16 => 2,
        COMPONENT_U32 => 4,
        _ => bail!("Unsupported index component type"),
    };
    let bv = acc
        .get("bufferView")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Invalid glTF accessor"))? as usize;
    let (base, len, stride) = view_range(doc, bin, bv)?;
    let extra = acc.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let start = base
        .checked_add(extra)
        .ok_or_else(|| anyhow!("Invalid glTF accessor"))?;
    let step = stride.unwrap_or(width);
    ensure!(step >= width, "Invalid glTF bufferView");
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = start
            .checked_add(
                i.checked_mul(step)
                    .ok_or_else(|| anyhow!("Invalid glTF accessor"))?,
            )
            .ok_or_else(|| anyhow!("Invalid glTF accessor"))?;
        ensure!(
            at + width <= base + len && at + width <= bin.len(),
            "Invalid glTF accessor"
        );
        let value = match width {
            1 => bin[at] as u32,
            2 => u16::from_le_bytes([bin[at], bin[at + 1]]) as u32,
            _ => u32::from_le_bytes(bin[at..at + 4].try_into().unwrap()),
        };
        out.push(value);
    }
    Ok(out)
}

fn read_view_bytes(doc: &Value, bin: &[u8], bv: usize) -> Result<Vec<u8>> {
    let (base, len, _) = view_range(doc, bin, bv)?;
    Ok(bin[base..base + len].to_vec())
}

fn accessor(doc: &Value, index: usize) -> Result<&Value> {
    doc.get("accessors")
        .and_then(Value::as_array)
        .and_then(|a| a.get(index))
        .ok_or_else(|| anyhow!("Invalid glTF accessor"))
}

fn view_range(doc: &Value, bin: &[u8], bv_index: usize) -> Result<(usize, usize, Option<usize>)> {
    let bv = doc
        .get("bufferViews")
        .and_then(Value::as_array)
        .and_then(|a| a.get(bv_index))
        .ok_or_else(|| anyhow!("Invalid glTF bufferView"))?;
    ensure!(
        bv.get("buffer").and_then(Value::as_u64).unwrap_or(0) == 0,
        "Invalid glTF bufferView"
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
        offset.checked_add(length).is_some_and(|e| e <= bin.len()),
        "Invalid glTF bufferView"
    );
    Ok((offset, length, stride))
}

fn check_finite_positions(data: &[u8]) -> Result<()> {
    for chunk in data.as_chunks::<12>().0 {
        for i in 0..3 {
            let v = f32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
            ensure!(v.is_finite(), "Invalid position");
        }
    }
    Ok(())
}

fn position_minmax(data: &[u8]) -> Result<([f32; 3], [f32; 3])> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    ensure!(
        !data.is_empty() && data.len().is_multiple_of(12),
        "Invalid position"
    );
    for chunk in data.as_chunks::<12>().0 {
        for i in 0..3 {
            let v = f32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
            min[i] = min[i].min(v);
            max[i] = max[i].max(v);
        }
    }
    Ok((min, max))
}

fn encode_indices(indices: &[u32]) -> (u64, Vec<u8>) {
    let max_index = indices.iter().copied().max().unwrap_or(0);
    if max_index <= u16::MAX as u32 {
        let mut raw = Vec::with_capacity(indices.len() * 2);
        for &i in indices {
            raw.extend_from_slice(&(i as u16).to_le_bytes());
        }
        (COMPONENT_U16, raw)
    } else {
        let mut raw = Vec::with_capacity(indices.len() * 4);
        for &i in indices {
            raw.extend_from_slice(&i.to_le_bytes());
        }
        (COMPONENT_U32, raw)
    }
}

fn collect_texture_indices(v: &Value, out: &mut Vec<usize>) {
    match v {
        Value::Object(map) => {
            if is_texture_info(map) {
                if let Some(i) = map.get("index").and_then(Value::as_u64) {
                    out.push(i as usize);
                }
            }
            for val in map.values() {
                collect_texture_indices(val, out);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_texture_indices(val, out);
            }
        }
        _ => {}
    }
}

fn remap_texture_indices(v: &mut Value, map: &HashMap<usize, usize>) -> Result<()> {
    match v {
        Value::Object(obj) => {
            if is_texture_info(obj) {
                if let Some(i) = obj.get("index").and_then(Value::as_u64) {
                    let mapped = map
                        .get(&(i as usize))
                        .ok_or_else(|| anyhow!("Invalid texture index"))?;
                    obj.insert("index".into(), json!(mapped));
                }
            }
            for val in obj.values_mut() {
                remap_texture_indices(val, map)?;
            }
        }
        Value::Array(arr) => {
            for val in arr {
                remap_texture_indices(val, map)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_texture_info(map: &Map<String, Value>) -> bool {
    map.contains_key("index")
        && map.keys().all(|k| {
            matches!(
                k.as_str(),
                "index" | "texCoord" | "scale" | "strength" | "extensions" | "extras"
            )
        })
}

fn material_uses_unlit(mat: &Value) -> bool {
    mat.pointer("/extensions/KHR_materials_unlit").is_some()
}

fn supported_attr(name: &str) -> bool {
    matches!(name, "POSITION" | "NORMAL" | "TANGENT")
        || name.starts_with("TEXCOORD_")
        || name.starts_with("COLOR_")
        || name.starts_with('_')
}

fn attr_order(name: &str) -> u8 {
    match name {
        "POSITION" => 0,
        "NORMAL" => 1,
        "TANGENT" => 2,
        _ => 3,
    }
}

fn type_count(ty: &str) -> Result<usize> {
    Ok(match ty {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        _ => bail!("Unsupported accessor type {ty}"),
    })
}

fn component_width(component: u64) -> Result<usize> {
    Ok(match component {
        COMPONENT_I8 | COMPONENT_U8 => 1,
        COMPONENT_I16 | COMPONENT_U16 => 2,
        COMPONENT_U32 | COMPONENT_F32 => 4,
        _ => bail!("Unsupported component type {component}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(doc: &Value, bin: &[u8]) -> Vec<u8> {
        write_glb(doc, bin).expect("glb")
    }

    fn pad4(bin: &mut Vec<u8>) {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
    }

    fn quad_glb() -> Vec<u8> {
        let positions: [[f32; 3]; 4] = [
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 4.0, 0.0],
            [0.0, 4.0, 0.0],
        ];
        let normals = [[0.0f32, 0.0, 1.0]; 4];
        let uvs: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let mut bin = Vec::new();
        for p in positions {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let pos_len = bin.len();
        for n in normals {
            for c in n {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let nrm_off = pos_len;
        let nrm_len = bin.len() - nrm_off;
        for uv in uvs {
            for c in uv {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let uv_off = nrm_off + nrm_len;
        let uv_len = bin.len() - uv_off;
        let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];
        let idx_off = bin.len();
        for i in indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let idx_len = bin.len() - idx_off;
        pad4(&mut bin);
        let img_off = bin.len();
        let image = b"PNGDATA!";
        bin.extend_from_slice(image);
        pad4(&mut bin);
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{
                "primitives": [{
                    "attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2},
                    "indices": 3,
                    "material": 0,
                    "mode": 4
                }]
            }],
            "materials": [{
                "pbrMetallicRoughness": {
                    "baseColorTexture": {"index": 0},
                    "metallicFactor": 0.0
                }
            }],
            "textures": [{"sampler": 0, "source": 0}],
            "images": [{"mimeType": "image/png", "bufferView": 4}],
            "samplers": [{"magFilter": 9729, "minFilter": 9729}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [2.0, 4.0, 0.0]},
                {"bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3"},
                {"bufferView": 2, "componentType": 5126, "count": 4, "type": "VEC2"},
                {"bufferView": 3, "componentType": 5123, "count": 6, "type": "SCALAR"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": pos_len},
                {"buffer": 0, "byteOffset": nrm_off, "byteLength": nrm_len},
                {"buffer": 0, "byteOffset": uv_off, "byteLength": uv_len},
                {"buffer": 0, "byteOffset": idx_off, "byteLength": idx_len},
                {"buffer": 0, "byteOffset": img_off, "byteLength": image.len()}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        write_fixture(&doc, &bin)
    }

    fn parse(bytes: &[u8]) -> (Value, Vec<u8>) {
        parse_glb(bytes).expect("parse")
    }

    fn positions_of(bytes: &[u8], mesh: usize) -> Vec<[f32; 3]> {
        let gltf = gltf::Gltf::from_slice(bytes).unwrap();
        let blob = gltf.blob.as_deref().unwrap();
        let prim = gltf
            .meshes()
            .nth(mesh)
            .unwrap()
            .primitives()
            .next()
            .unwrap();
        prim.reader(|b| (b.index() == 0).then_some(blob))
            .read_positions()
            .unwrap()
            .collect()
    }

    #[test]
    fn splits_faces_into_named_compact_nodes() {
        let src = quad_glb();
        let out = split(
            &src,
            &[("left".into(), vec![0]), ("right".into(), vec![1])],
            false,
        )
        .expect("split");
        let gltf = gltf::Gltf::from_slice(&out).expect("valid");
        let names: Vec<_> = gltf
            .nodes()
            .map(|n| n.name().unwrap().to_string())
            .collect();
        assert_eq!(names, ["left", "right"]);
        assert_eq!(gltf.meshes().count(), 2);
        let left = positions_of(&out, 0);
        let right = positions_of(&out, 1);
        assert_eq!(left, [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, 4.0, 0.0]]);
        assert_eq!(right, [[0.0, 0.0, 0.0], [2.0, 4.0, 0.0], [0.0, 4.0, 0.0]]);
        let (doc, bin) = parse(&out);
        assert_eq!(doc["meshes"][0]["primitives"][0]["material"], 0);
        assert_eq!(doc["meshes"][1]["primitives"][0]["material"], 0);
        assert_eq!(doc["images"].as_array().unwrap().len(), 1);
        assert_eq!(doc["materials"].as_array().unwrap().len(), 1);
        assert!(
            doc["meshes"][0]["primitives"][0]["attributes"]["TEXCOORD_0"]
                .as_u64()
                .is_some()
        );
        assert!(doc["meshes"][0]["primitives"][0]["attributes"]["NORMAL"]
            .as_u64()
            .is_some());
        assert!(doc["accessors"].as_array().unwrap().len() <= 10);
        let img_view = doc["images"][0]["bufferView"].as_u64().unwrap() as usize;
        let off = doc["bufferViews"][img_view]["byteOffset"]
            .as_u64()
            .unwrap_or(0) as usize;
        let len = doc["bufferViews"][img_view]["byteLength"].as_u64().unwrap() as usize;
        assert_eq!(&bin[off..off + len], b"PNGDATA!");
        // Compact binary: two parts share no leftover 4-vertex source buffers.
        assert!(bin.len() < 400);
    }

    #[test]
    fn subset_drops_unused_faces() {
        let src = quad_glb();
        let out = split(&src, &[("only".into(), vec![1])], false).unwrap();
        let gltf = gltf::Gltf::from_slice(&out).unwrap();
        assert_eq!(gltf.nodes().count(), 1);
        assert_eq!(positions_of(&out, 0).len(), 3);
        let (doc, _) = parse(&out);
        let idx = doc["meshes"][0]["primitives"][0]["indices"]
            .as_u64()
            .unwrap() as usize;
        assert_eq!(doc["accessors"][idx]["count"], 3);
    }

    #[test]
    fn normalize_unit_height_bottom_center() {
        let src = quad_glb();
        let out = split(&src, &[("part".into(), vec![0])], true).unwrap();
        let pos = positions_of(&out, 0);
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in &pos {
            for i in 0..3 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        assert!((max[1] - min[1] - 1.0).abs() < 1e-5);
        assert!(min[1].abs() < 1e-5);
        assert!(((min[0] + max[0]) * 0.5).abs() < 1e-5);
        assert!(((min[2] + max[2]) * 0.5).abs() < 1e-5);
    }

    #[test]
    fn preserves_coordinates_without_normalize() {
        let src = quad_glb();
        let out = split(&src, &[("part".into(), vec![0, 1])], false).unwrap();
        let pos = positions_of(&out, 0);
        assert_eq!(pos.len(), 4);
        assert_eq!(pos[2], [2.0, 4.0, 0.0]);
    }

    #[test]
    fn rejects_external_and_malformed() {
        let err = split(b"not-a-glb", &[("a".into(), vec![0])], false).unwrap_err();
        assert!(err.to_string().contains("GLB") || err.to_string().contains("Invalid"));

        let doc = json!({
            "asset": {"version": "2.0"},
            "buffers": [{"uri": "mesh.bin", "byteLength": 3}],
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]
        });
        let bytes = write_fixture(&doc, &[1, 2, 3, 0]);
        assert!(split(&bytes, &[("a".into(), vec![0])], false).is_err());

        let src = quad_glb();
        let err = split(&src, &[("a".into(), vec![9])], false).unwrap_err();
        assert!(err.to_string().contains("out of range"));

        let (mut d, bin) = parse(&src);
        d["nodes"][0]["translation"] = json!([1.0, 0.0, 0.0]);
        let moved = write_fixture(&d, &bin);
        let err = split(&moved, &[("a".into(), vec![0])], false).unwrap_err();
        assert!(err.to_string().contains("identity"));

        d = parse(&src).0;
        let duplicate = d["meshes"][0]["primitives"][0].clone();
        d["meshes"][0]["primitives"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        let multi = write_fixture(&d, &parse(&src).1);
        let err = split(&multi, &[("a".into(), vec![0])], false).unwrap_err();
        assert!(err.to_string().contains("single primitive"));
    }
}

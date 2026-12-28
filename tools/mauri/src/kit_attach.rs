//! Attach static kit GLBs to uniquely named bones of a rigged base GLB.
//!
//! Each item is grafted under a socket node whose local TRS comes from the
//! item JSON. Base skins, meshes, and animations stay intact.

use crate::kit::{parse_glb, write_glb};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

const MAX_ITEMS: usize = 32;
const MAX_NODES: usize = 4096;
const MAX_BIN: usize = 64 * 1024 * 1024;
const MAX_ID: usize = 128;
const UNLIT: &str = "KHR_materials_unlit";

/// Attach each static GLB scene under a uniquely named bone via a socket node.
///
/// Item JSON keys: `id`, `bone`, optional `translation` `[3]`, `rotation` xyzw `[4]`,
/// `scale` `[3]`. Returns a self-contained GLB.
pub fn attach(base: &[u8], items: &[(serde_json::Value, Vec<u8>)]) -> anyhow::Result<Vec<u8>> {
    if items.len() > MAX_ITEMS {
        bail!("Too many kit items");
    }
    let mut dst = parse_embedded(base, Role::Base)?;
    gltf::Gltf::from_slice(base).map_err(|e| anyhow!("Expected GLB: {e}"))?;
    require_rigged(&dst.doc)?;

    let mut used_ids = HashSet::new();
    for (spec, bytes) in items {
        let spec = parse_spec(spec)?;
        if !used_ids.insert(spec.id.clone()) {
            bail!("Duplicate kit id {}", spec.id);
        }
        if node_name_taken(&dst.doc, &spec.id) {
            bail!("Kit id {} already names a node", spec.id);
        }
        let bone = unique_bone(&dst.doc, &spec.bone)?;
        require_joint(&dst.doc, bone)?;
        require_in_default_scene(&dst.doc, bone)?;

        let src = parse_embedded(bytes, Role::Item)?;
        gltf::Gltf::from_slice(bytes).map_err(|e| anyhow!("Expected GLB: {e}"))?;
        require_static_item(&src.doc)?;
        graft(&mut dst, src, bone, &spec)?;
        if array_len(&dst.doc, "nodes") > MAX_NODES {
            bail!("Too many nodes after attach");
        }
        if dst.bin.len() > MAX_BIN {
            bail!("GLB too large");
        }
    }

    set_buffer_length(&mut dst.doc, dst.bin.len())?;
    let out = write_glb(&dst.doc, &dst.bin)?;
    gltf::Gltf::from_slice(&out).context("Invalid attached GLB")?;
    Ok(out)
}

#[derive(Clone, Copy)]
enum Role {
    Base,
    Item,
}

struct Parsed {
    doc: Value,
    bin: Vec<u8>,
}

struct Spec {
    id: String,
    bone: String,
    translation: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
}

fn parse_spec(v: &Value) -> Result<Spec> {
    let obj = v
        .as_object()
        .ok_or_else(|| anyhow!("Expected kit item object"))?;
    let id = required_token(obj, "id")?;
    let bone = required_token(obj, "bone")?;
    let translation = optional_f32s(obj, "translation", 3, [0.0, 0.0, 0.0])?;
    let rotation = optional_f32s(obj, "rotation", 4, [0.0, 0.0, 0.0, 1.0])?;
    let scale = optional_f32s(obj, "scale", 3, [1.0, 1.0, 1.0])?;
    let translation = [translation[0], translation[1], translation[2]];
    let rotation = [rotation[0], rotation[1], rotation[2], rotation[3]];
    let scale = [scale[0], scale[1], scale[2]];
    if !translation.iter().all(|n| n.is_finite()) {
        bail!("Invalid kit translation");
    }
    let qn = rotation.iter().map(|n| n * n).sum::<f32>();
    if !rotation.iter().all(|n| n.is_finite()) || (qn - 1.0).abs() > 1e-3 {
        bail!("Invalid kit rotation");
    }
    if !scale.iter().all(|n| n.is_finite() && *n != 0.0) {
        bail!("Invalid kit scale");
    }
    Ok(Spec {
        id,
        bone,
        translation,
        rotation,
        scale,
    })
}

fn required_token(obj: &Map<String, Value>, key: &str) -> Result<String> {
    let s = obj
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= MAX_ID && !s.contains('\0'))
        .ok_or_else(|| anyhow!("Expected kit {key}"))?;
    Ok(s.to_string())
}

fn optional_f32s<const N: usize>(
    obj: &Map<String, Value>,
    key: &str,
    n: usize,
    default: [f32; N],
) -> Result<Vec<f32>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(default.to_vec()),
        Some(Value::Array(a)) if a.len() == n => {
            let mut out = Vec::with_capacity(n);
            for item in a {
                let f = item.as_f64().ok_or_else(|| anyhow!("Invalid kit {key}"))? as f32;
                out.push(f);
            }
            Ok(out)
        }
        _ => bail!("Invalid kit {key}"),
    }
}

fn parse_embedded(bytes: &[u8], role: Role) -> Result<Parsed> {
    let (doc, bin) = parse_glb(bytes)?;
    validate_embedded(&doc, &bin, role)?;
    Ok(Parsed { doc, bin })
}

fn validate_embedded(doc: &Value, bin: &[u8], role: Role) -> Result<()> {
    if doc.pointer("/asset/version").and_then(Value::as_str) != Some("2.0") {
        bail!("Expected glTF 2.0");
    }
    reject_extensions(doc)?;
    reject_uris(doc)?;
    if let Some(buffers) = doc.get("buffers").and_then(Value::as_array) {
        if buffers.len() > 1 {
            bail!("Requires a self-contained GLB without external references");
        }
        if let Some(buf) = buffers.first() {
            let declared = buf
                .get("byteLength")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("Invalid glTF buffer"))? as usize;
            if declared > bin.len() {
                bail!("Truncated GLB");
            }
        }
    } else if needs_bin(doc) {
        bail!("Requires a self-contained GLB without external references");
    }
    check_views(doc, bin)?;
    check_accessors(doc)?;
    check_graph(doc)?;
    match role {
        Role::Base => {
            if array_len(doc, "scenes") == 0 || array_len(doc, "nodes") == 0 {
                bail!("Expected a rigged base GLB");
            }
        }
        Role::Item => {
            if array_len(doc, "scenes") != 1 {
                bail!("Expected one static kit scene");
            }
        }
    }
    Ok(())
}

fn needs_bin(doc: &Value) -> bool {
    array_len(doc, "bufferViews") > 0
        || array_len(doc, "accessors") > 0
        || array_len(doc, "images") > 0
}

fn reject_extensions(doc: &Value) -> Result<()> {
    for key in ["extensionsUsed", "extensionsRequired"] {
        if let Some(list) = doc.get(key).and_then(Value::as_array) {
            for ext in list {
                if ext.as_str() != Some(UNLIT) {
                    bail!("Unsupported GLB extension");
                }
            }
        }
    }
    walk_extensions(doc)
}

fn walk_extensions(v: &Value) -> Result<()> {
    match v {
        Value::Object(map) => {
            if let Some(ext) = map.get("extensions") {
                let obj = ext
                    .as_object()
                    .ok_or_else(|| anyhow!("Unsupported GLB extension"))?;
                for key in obj.keys() {
                    if key != UNLIT {
                        bail!("Unsupported GLB extension");
                    }
                }
            }
            for child in map.values() {
                walk_extensions(child)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                walk_extensions(child)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn reject_uris(doc: &Value) -> Result<()> {
    for key in ["buffers", "images"] {
        if let Some(list) = doc.get(key).and_then(Value::as_array) {
            for item in list {
                if item.get("uri").is_some() {
                    bail!("Requires a self-contained GLB without external references");
                }
            }
        }
    }
    if let Some(images) = doc.get("images").and_then(Value::as_array) {
        for image in images {
            if image.get("bufferView").and_then(Value::as_u64).is_none() {
                bail!("Requires a self-contained GLB without external references");
            }
            let mime = image.get("mimeType").and_then(Value::as_str).unwrap_or("");
            if mime != "image/png" && mime != "image/jpeg" {
                bail!("Use embedded PNG or JPEG textures");
            }
        }
    }
    Ok(())
}

fn check_views(doc: &Value, bin: &[u8]) -> Result<()> {
    let Some(views) = doc.get("bufferViews").and_then(Value::as_array) else {
        return Ok(());
    };
    for view in views {
        if view.get("buffer").and_then(Value::as_u64).unwrap_or(0) != 0 {
            bail!("Requires a self-contained GLB without external references");
        }
        if view
            .pointer("/extensions/EXT_meshopt_compression")
            .is_some()
            || view
                .pointer("/extensions/KHR_meshopt_compression")
                .is_some()
        {
            bail!("Decode compressed mesh buffers before attach");
        }
        let offset = view.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let length = view
            .get("byteLength")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Invalid glTF bufferView"))? as usize;
        if offset
            .checked_add(length)
            .filter(|e| *e <= bin.len())
            .is_none()
        {
            bail!("Invalid glTF bufferView");
        }
    }
    Ok(())
}

fn check_accessors(doc: &Value) -> Result<()> {
    let views = array_len(doc, "bufferViews");
    let Some(accessors) = doc.get("accessors").and_then(Value::as_array) else {
        return Ok(());
    };
    for acc in accessors {
        if acc.get("sparse").is_some() {
            bail!("Sparse accessors are unsupported");
        }
        if let Some(bv) = acc.get("bufferView").and_then(Value::as_u64) {
            if bv as usize >= views {
                bail!("Invalid glTF accessor");
            }
        }
    }
    Ok(())
}

fn check_graph(doc: &Value) -> Result<()> {
    let nodes = array_len(doc, "nodes");
    if nodes > MAX_NODES {
        bail!("Too many nodes");
    }
    let meshes = array_len(doc, "meshes");
    let cameras = array_len(doc, "cameras");
    let skins = array_len(doc, "skins");
    if let Some(list) = doc.get("nodes").and_then(Value::as_array) {
        let mut child_of = vec![false; nodes];
        for node in list {
            if let Some(mesh) = node.get("mesh").and_then(Value::as_u64) {
                if mesh as usize >= meshes {
                    bail!("Invalid glTF node");
                }
            }
            if let Some(cam) = node.get("camera").and_then(Value::as_u64) {
                if cam as usize >= cameras {
                    bail!("Invalid glTF node");
                }
            }
            if let Some(skin) = node.get("skin").and_then(Value::as_u64) {
                if skin as usize >= skins {
                    bail!("Invalid glTF node");
                }
            }
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for c in children {
                    let i = c.as_u64().ok_or_else(|| anyhow!("Invalid glTF node"))? as usize;
                    if i >= nodes {
                        bail!("Invalid glTF node");
                    }
                    if child_of[i] {
                        bail!("Invalid glTF node");
                    }
                    child_of[i] = true;
                }
            }
        }
        detect_cycles(doc)?;
    }
    check_mesh_refs(doc)?;
    check_material_refs(doc)?;
    check_scene_refs(doc)?;
    check_skin_refs(doc)?;
    check_anim_refs(doc)?;
    Ok(())
}

fn detect_cycles(doc: &Value) -> Result<()> {
    let nodes = doc
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let n = nodes.len();
    let mut state = vec![0u8; n];
    fn visit(i: usize, nodes: &[Value], state: &mut [u8]) -> Result<()> {
        match state[i] {
            1 => bail!("Invalid glTF node"),
            2 => return Ok(()),
            _ => {}
        }
        state[i] = 1;
        if let Some(children) = nodes[i].get("children").and_then(Value::as_array) {
            for c in children {
                let ci = c.as_u64().unwrap_or(u64::MAX) as usize;
                if ci >= nodes.len() {
                    bail!("Invalid glTF node");
                }
                visit(ci, nodes, state)?;
            }
        }
        state[i] = 2;
        Ok(())
    }
    for i in 0..n {
        visit(i, &nodes, &mut state)?;
    }
    Ok(())
}

fn check_mesh_refs(doc: &Value) -> Result<()> {
    let accessors = array_len(doc, "accessors");
    let materials = array_len(doc, "materials");
    let Some(meshes) = doc.get("meshes").and_then(Value::as_array) else {
        return Ok(());
    };
    for mesh in meshes {
        if mesh
            .get("primitives")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|p| {
                p.get("targets")
                    .and_then(Value::as_array)
                    .is_some_and(|t| !t.is_empty())
                    || p.pointer("/extensions/KHR_draco_mesh_compression")
                        .is_some()
            })
        {
            bail!("Unsupported kit mesh");
        }
        for prim in mesh
            .get("primitives")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(attrs) = prim.get("attributes").and_then(Value::as_object) {
                for idx in attrs.values() {
                    let i = idx.as_u64().ok_or_else(|| anyhow!("Invalid glTF mesh"))? as usize;
                    if i >= accessors {
                        bail!("Invalid glTF mesh");
                    }
                }
            }
            if let Some(ix) = prim.get("indices").and_then(Value::as_u64) {
                if ix as usize >= accessors {
                    bail!("Invalid glTF mesh");
                }
            }
            if let Some(m) = prim.get("material").and_then(Value::as_u64) {
                if m as usize >= materials {
                    bail!("Invalid glTF mesh");
                }
            }
        }
    }
    Ok(())
}

fn check_material_refs(doc: &Value) -> Result<()> {
    let textures = array_len(doc, "textures");
    let images = array_len(doc, "images");
    let samplers = array_len(doc, "samplers");
    if let Some(list) = doc.get("textures").and_then(Value::as_array) {
        for tex in list {
            if let Some(src) = tex.get("source").and_then(Value::as_u64) {
                if src as usize >= images {
                    bail!("Invalid glTF texture");
                }
            }
            if let Some(s) = tex.get("sampler").and_then(Value::as_u64) {
                if s as usize >= samplers {
                    bail!("Invalid glTF texture");
                }
            }
        }
    }
    if let Some(list) = doc.get("images").and_then(Value::as_array) {
        let views = array_len(doc, "bufferViews");
        for image in list {
            let bv = image
                .get("bufferView")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("Invalid glTF image"))? as usize;
            if bv >= views {
                bail!("Invalid glTF image");
            }
        }
    }
    let Some(mats) = doc.get("materials").and_then(Value::as_array) else {
        return Ok(());
    };
    for mat in mats {
        for slot in material_texture_slots(mat) {
            if slot >= textures {
                bail!("Invalid glTF material");
            }
        }
    }
    Ok(())
}

fn material_texture_slots(mat: &Value) -> Vec<usize> {
    let mut out = Vec::new();
    let mut push = |v: Option<&Value>| {
        if let Some(i) = v.and_then(|t| t.get("index")).and_then(Value::as_u64) {
            out.push(i as usize);
        }
    };
    push(mat.pointer("/pbrMetallicRoughness/baseColorTexture"));
    push(mat.pointer("/pbrMetallicRoughness/metallicRoughnessTexture"));
    push(mat.get("normalTexture"));
    push(mat.get("occlusionTexture"));
    push(mat.get("emissiveTexture"));
    out
}

fn check_scene_refs(doc: &Value) -> Result<()> {
    let nodes = array_len(doc, "nodes");
    let scenes = array_len(doc, "scenes");
    if let Some(scene) = doc.get("scene").and_then(Value::as_u64) {
        if scene as usize >= scenes {
            bail!("Invalid glTF scene");
        }
    }
    if let Some(list) = doc.get("scenes").and_then(Value::as_array) {
        for scene in list {
            for n in scene
                .get("nodes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let i = n.as_u64().ok_or_else(|| anyhow!("Invalid glTF scene"))? as usize;
                if i >= nodes {
                    bail!("Invalid glTF scene");
                }
            }
        }
    }
    Ok(())
}

fn check_skin_refs(doc: &Value) -> Result<()> {
    let nodes = array_len(doc, "nodes");
    let accessors = array_len(doc, "accessors");
    let Some(skins) = doc.get("skins").and_then(Value::as_array) else {
        return Ok(());
    };
    for skin in skins {
        if let Some(skel) = skin.get("skeleton").and_then(Value::as_u64) {
            if skel as usize >= nodes {
                bail!("Invalid glTF skin");
            }
        }
        if let Some(ibm) = skin.get("inverseBindMatrices").and_then(Value::as_u64) {
            if ibm as usize >= accessors {
                bail!("Invalid glTF skin");
            }
        }
        let joints = skin
            .get("joints")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("Invalid glTF skin"))?;
        if joints.is_empty() {
            bail!("Invalid glTF skin");
        }
        for j in joints {
            let i = j.as_u64().ok_or_else(|| anyhow!("Invalid glTF skin"))? as usize;
            if i >= nodes {
                bail!("Invalid glTF skin");
            }
        }
    }
    Ok(())
}

fn check_anim_refs(doc: &Value) -> Result<()> {
    let nodes = array_len(doc, "nodes");
    let accessors = array_len(doc, "accessors");
    let Some(anims) = doc.get("animations").and_then(Value::as_array) else {
        return Ok(());
    };
    for anim in anims {
        let samplers = anim
            .get("samplers")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("Invalid glTF animation"))?;
        for s in samplers {
            for key in ["input", "output"] {
                let i = s
                    .get(key)
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("Invalid glTF animation"))?
                    as usize;
                if i >= accessors {
                    bail!("Invalid glTF animation");
                }
            }
        }
        for ch in anim
            .get("channels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let node = ch
                .pointer("/target/node")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("Invalid glTF animation"))? as usize;
            if node >= nodes {
                bail!("Invalid glTF animation");
            }
            let sampler =
                ch.get("sampler")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("Invalid glTF animation"))? as usize;
            if sampler >= samplers.len() {
                bail!("Invalid glTF animation");
            }
        }
    }
    Ok(())
}

fn require_rigged(doc: &Value) -> Result<()> {
    if array_len(doc, "skins") == 0 {
        bail!("Expected a rigged base GLB");
    }
    Ok(())
}

fn require_static_item(doc: &Value) -> Result<()> {
    if array_len(doc, "skins") > 0 || array_len(doc, "animations") > 0 {
        bail!("Expected a static kit GLB");
    }
    if let Some(nodes) = doc.get("nodes").and_then(Value::as_array) {
        if nodes.iter().any(|n| n.get("skin").is_some()) {
            bail!("Expected a static kit GLB");
        }
    }
    if let Some(meshes) = doc.get("meshes").and_then(Value::as_array) {
        for mesh in meshes {
            for prim in mesh
                .get("primitives")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(attrs) = prim.get("attributes").and_then(Value::as_object) {
                    if attrs
                        .keys()
                        .any(|k| k.starts_with("JOINTS_") || k.starts_with("WEIGHTS_"))
                    {
                        bail!("Expected a static kit GLB");
                    }
                }
            }
        }
    }
    Ok(())
}

fn unique_bone(doc: &Value, name: &str) -> Result<usize> {
    let nodes = doc
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected a rigged base GLB"))?;
    let mut found = None;
    for (i, node) in nodes.iter().enumerate() {
        if node.get("name").and_then(Value::as_str) == Some(name) {
            if found.is_some() {
                bail!("Bone {name} is not unique");
            }
            found = Some(i);
        }
    }
    found.ok_or_else(|| anyhow!("Missing bone {name}"))
}

fn require_joint(doc: &Value, node: usize) -> Result<()> {
    let skins = doc
        .get("skins")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected a rigged base GLB"))?;
    let joint = skins.iter().any(|skin| {
        skin.get("joints")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|j| j.as_u64() == Some(node as u64))
    });
    if !joint {
        bail!("Expected a skin joint bone");
    }
    Ok(())
}

fn require_in_default_scene(doc: &Value, node: usize) -> Result<()> {
    let reachable = default_scene_nodes(doc)?;
    if !reachable.contains(&node) {
        bail!("Bone is not in the default scene");
    }
    Ok(())
}

fn default_scene_nodes(doc: &Value) -> Result<HashSet<usize>> {
    let scenes = doc
        .get("scenes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Invalid glTF scene"))?;
    let scene_i = doc.get("scene").and_then(Value::as_u64).unwrap_or(0) as usize;
    let scene = scenes
        .get(scene_i)
        .ok_or_else(|| anyhow!("Invalid glTF scene"))?;
    let nodes = doc
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Invalid glTF node"))?;
    let mut out = HashSet::new();
    let mut stack: Vec<usize> = scene
        .get("nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .map(|n| n as usize)
        .collect();
    while let Some(i) = stack.pop() {
        if i >= nodes.len() || !out.insert(i) {
            continue;
        }
        if let Some(children) = nodes[i].get("children").and_then(Value::as_array) {
            for c in children {
                if let Some(ci) = c.as_u64() {
                    stack.push(ci as usize);
                }
            }
        }
    }
    Ok(out)
}

fn node_name_taken(doc: &Value, name: &str) -> bool {
    doc.get("nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|n| n.get("name").and_then(Value::as_str) == Some(name))
}

fn graft(dst: &mut Parsed, src: Parsed, bone: usize, spec: &Spec) -> Result<()> {
    while !dst.bin.len().is_multiple_of(4) {
        dst.bin.push(0);
    }
    let bin_off = dst.bin.len();
    dst.bin.extend_from_slice(&src.bin);

    let bv_off = array_len(&dst.doc, "bufferViews");
    let acc_off = array_len(&dst.doc, "accessors");
    let samp_off = array_len(&dst.doc, "samplers");
    let img_off = array_len(&dst.doc, "images");
    let tex_off = array_len(&dst.doc, "textures");
    let mat_off = array_len(&dst.doc, "materials");
    let mesh_off = array_len(&dst.doc, "meshes");
    let cam_off = array_len(&dst.doc, "cameras");
    let node_off = array_len(&dst.doc, "nodes");

    append_remapped_views(&mut dst.doc, &src.doc, bin_off)?;
    append_remapped_accessors(&mut dst.doc, &src.doc, bv_off)?;
    append_cloned(&mut dst.doc, &src.doc, "samplers")?;
    append_remapped_images(&mut dst.doc, &src.doc, bv_off)?;
    append_remapped_textures(&mut dst.doc, &src.doc, img_off, samp_off)?;
    append_remapped_materials(&mut dst.doc, &src.doc, tex_off)?;
    append_remapped_meshes(&mut dst.doc, &src.doc, acc_off, mat_off)?;
    append_cloned(&mut dst.doc, &src.doc, "cameras")?;
    merge_unlit(&mut dst.doc, &src.doc)?;

    let roots = item_scene_roots(&src.doc)?;
    append_remapped_nodes(&mut dst.doc, &src.doc, node_off, mesh_off, cam_off)?;

    let socket = json!({
        "name": spec.id,
        "translation": spec.translation,
        "rotation": spec.rotation,
        "scale": spec.scale,
        "children": roots.iter().map(|r| r + node_off).collect::<Vec<_>>(),
    });
    push_array(&mut dst.doc, "nodes", socket)?;
    let socket_i = array_len(&dst.doc, "nodes") - 1;
    add_child(&mut dst.doc, bone, socket_i)?;
    Ok(())
}

fn item_scene_roots(doc: &Value) -> Result<Vec<usize>> {
    let scenes = doc
        .get("scenes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Expected one static kit scene"))?;
    let scene_i = doc.get("scene").and_then(Value::as_u64).unwrap_or(0) as usize;
    let scene = scenes
        .get(scene_i)
        .ok_or_else(|| anyhow!("Expected one static kit scene"))?;
    let mut roots = Vec::new();
    for n in scene
        .get("nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        roots.push(n.as_u64().ok_or_else(|| anyhow!("Invalid glTF scene"))? as usize);
    }
    if roots.is_empty() {
        bail!("Expected one static kit scene");
    }
    let reachable = default_scene_nodes(doc)?;
    if reachable.len() != array_len(doc, "nodes") {
        bail!("Detached kit nodes are unsupported");
    }
    Ok(roots)
}

fn append_cloned(doc: &mut Value, src: &Value, key: &str) -> Result<()> {
    if let Some(list) = src.get(key).and_then(Value::as_array) {
        for item in list {
            push_array(doc, key, item.clone())?;
        }
    }
    Ok(())
}

fn append_remapped_views(doc: &mut Value, src: &Value, bin_off: usize) -> Result<()> {
    if let Some(list) = src.get("bufferViews").and_then(Value::as_array) {
        for view in list {
            let mut v = view.clone();
            let obj = v
                .as_object_mut()
                .ok_or_else(|| anyhow!("Invalid glTF bufferView"))?;
            obj.insert("buffer".into(), json!(0));
            let old = obj.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
            obj.insert("byteOffset".into(), json!(old + bin_off));
            push_array(doc, "bufferViews", v)?;
        }
    }
    Ok(())
}

fn append_remapped_accessors(doc: &mut Value, src: &Value, bv_off: usize) -> Result<()> {
    if let Some(list) = src.get("accessors").and_then(Value::as_array) {
        for acc in list {
            let mut a = acc.clone();
            if let Some(bv) = a.get("bufferView").and_then(Value::as_u64) {
                a.as_object_mut()
                    .ok_or_else(|| anyhow!("Invalid glTF accessor"))?
                    .insert("bufferView".into(), json!(bv as usize + bv_off));
            }
            push_array(doc, "accessors", a)?;
        }
    }
    Ok(())
}

fn append_remapped_images(doc: &mut Value, src: &Value, bv_off: usize) -> Result<()> {
    if let Some(list) = src.get("images").and_then(Value::as_array) {
        for image in list {
            let mut im = image.clone();
            let bv = im
                .get("bufferView")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("Invalid glTF image"))?;
            im.as_object_mut()
                .ok_or_else(|| anyhow!("Invalid glTF image"))?
                .insert("bufferView".into(), json!(bv as usize + bv_off));
            push_array(doc, "images", im)?;
        }
    }
    Ok(())
}

fn append_remapped_textures(
    doc: &mut Value,
    src: &Value,
    img_off: usize,
    samp_off: usize,
) -> Result<()> {
    if let Some(list) = src.get("textures").and_then(Value::as_array) {
        for tex in list {
            let mut t = tex.clone();
            let obj = t
                .as_object_mut()
                .ok_or_else(|| anyhow!("Invalid glTF texture"))?;
            if let Some(src_i) = obj.get("source").and_then(Value::as_u64) {
                obj.insert("source".into(), json!(src_i as usize + img_off));
            }
            if let Some(s) = obj.get("sampler").and_then(Value::as_u64) {
                obj.insert("sampler".into(), json!(s as usize + samp_off));
            }
            push_array(doc, "textures", t)?;
        }
    }
    Ok(())
}

fn append_remapped_materials(doc: &mut Value, src: &Value, tex_off: usize) -> Result<()> {
    if let Some(list) = src.get("materials").and_then(Value::as_array) {
        for mat in list {
            let mut m = mat.clone();
            remap_material_textures(&mut m, tex_off)?;
            push_array(doc, "materials", m)?;
        }
    }
    Ok(())
}

fn remap_material_textures(mat: &mut Value, tex_off: usize) -> Result<()> {
    fn bump(slot: Option<&mut Value>, tex_off: usize) -> Result<()> {
        if let Some(info) = slot {
            if let Some(i) = info.get("index").and_then(Value::as_u64) {
                info.as_object_mut()
                    .ok_or_else(|| anyhow!("Invalid glTF material"))?
                    .insert("index".into(), json!(i as usize + tex_off));
            }
        }
        Ok(())
    }
    if let Some(pbr) = mat.get_mut("pbrMetallicRoughness") {
        bump(pbr.get_mut("baseColorTexture"), tex_off)?;
        bump(pbr.get_mut("metallicRoughnessTexture"), tex_off)?;
    }
    bump(mat.get_mut("normalTexture"), tex_off)?;
    bump(mat.get_mut("occlusionTexture"), tex_off)?;
    bump(mat.get_mut("emissiveTexture"), tex_off)?;
    Ok(())
}

fn append_remapped_meshes(
    doc: &mut Value,
    src: &Value,
    acc_off: usize,
    mat_off: usize,
) -> Result<()> {
    if let Some(list) = src.get("meshes").and_then(Value::as_array) {
        for mesh in list {
            let mut m = mesh.clone();
            let prims = m
                .get_mut("primitives")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| anyhow!("Invalid glTF mesh"))?;
            for prim in prims {
                if let Some(attrs) = prim.get_mut("attributes").and_then(Value::as_object_mut) {
                    for idx in attrs.values_mut() {
                        let i = idx.as_u64().ok_or_else(|| anyhow!("Invalid glTF mesh"))?;
                        *idx = json!(i as usize + acc_off);
                    }
                }
                if let Some(ix) = prim.get("indices").and_then(Value::as_u64) {
                    prim.as_object_mut()
                        .ok_or_else(|| anyhow!("Invalid glTF mesh"))?
                        .insert("indices".into(), json!(ix as usize + acc_off));
                }
                if let Some(mat) = prim.get("material").and_then(Value::as_u64) {
                    prim.as_object_mut()
                        .ok_or_else(|| anyhow!("Invalid glTF mesh"))?
                        .insert("material".into(), json!(mat as usize + mat_off));
                }
            }
            push_array(doc, "meshes", m)?;
        }
    }
    Ok(())
}

fn append_remapped_nodes(
    doc: &mut Value,
    src: &Value,
    node_off: usize,
    mesh_off: usize,
    cam_off: usize,
) -> Result<()> {
    if let Some(list) = src.get("nodes").and_then(Value::as_array) {
        for node in list {
            let mut n = node.clone();
            let obj = n
                .as_object_mut()
                .ok_or_else(|| anyhow!("Invalid glTF node"))?;
            if let Some(mesh) = obj.get("mesh").and_then(Value::as_u64) {
                obj.insert("mesh".into(), json!(mesh as usize + mesh_off));
            }
            if let Some(cam) = obj.get("camera").and_then(Value::as_u64) {
                obj.insert("camera".into(), json!(cam as usize + cam_off));
            }
            if let Some(children) = obj.get("children").and_then(Value::as_array) {
                let remapped: Vec<Value> = children
                    .iter()
                    .map(|c| {
                        let i = c.as_u64().unwrap_or(0) as usize + node_off;
                        json!(i)
                    })
                    .collect();
                obj.insert("children".into(), Value::Array(remapped));
            }
            push_array(doc, "nodes", n)?;
        }
    }
    Ok(())
}

fn merge_unlit(dst: &mut Value, src: &Value) -> Result<()> {
    let src_uses = src
        .get("extensionsUsed")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|e| e.as_str() == Some(UNLIT));
    if !src_uses {
        return Ok(());
    }
    let obj = dst
        .as_object_mut()
        .ok_or_else(|| anyhow!("Invalid glTF document"))?;
    let used = obj
        .entry("extensionsUsed")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| anyhow!("Invalid glTF document"))?;
    if !used.iter().any(|e| e.as_str() == Some(UNLIT)) {
        used.push(json!(UNLIT));
    }
    Ok(())
}

fn add_child(doc: &mut Value, parent: usize, child: usize) -> Result<()> {
    let nodes = doc
        .get_mut("nodes")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("Invalid glTF node"))?;
    let node = nodes
        .get_mut(parent)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow!("Invalid glTF node"))?;
    let children = node.entry("children").or_insert_with(|| json!([]));
    children
        .as_array_mut()
        .ok_or_else(|| anyhow!("Invalid glTF node"))?
        .push(json!(child));
    Ok(())
}

fn push_array(doc: &mut Value, key: &str, item: Value) -> Result<()> {
    let obj = doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("Invalid glTF document"))?;
    obj.entry(key)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| anyhow!("Invalid glTF {key}"))?
        .push(item);
    Ok(())
}

fn set_buffer_length(doc: &mut Value, len: usize) -> Result<()> {
    if len == 0 {
        return Ok(());
    }
    let obj = doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("Invalid glTF document"))?;
    obj.insert("buffers".into(), json!([{ "byteLength": len }]));
    Ok(())
}

fn array_len(doc: &Value, key: &str) -> usize {
    doc.get(key)
        .and_then(Value::as_array)
        .map(|a| a.len())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0x18, 0xDD, 0x8D, 0xB4, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn pad4(bin: &mut Vec<u8>) {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
    }

    fn triangle_bin() -> Vec<u8> {
        let mut bin = Vec::new();
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0.0f32, 0.0, 1.0, 0.0, 0.0, 1.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        bin.extend_from_slice(&0u16.to_le_bytes());
        bin.extend_from_slice(&1u16.to_le_bytes());
        bin.extend_from_slice(&2u16.to_le_bytes());
        pad4(&mut bin);
        bin
    }

    fn ident_mat() -> Vec<u8> {
        let mut m = [0.0f32; 16];
        m[0] = 1.0;
        m[5] = 1.0;
        m[10] = 1.0;
        m[15] = 1.0;
        m.iter().flat_map(|f| f.to_le_bytes()).collect()
    }

    fn rigged_base() -> Vec<u8> {
        let mut bin = triangle_bin();
        let ibm_at = bin.len();
        bin.extend_from_slice(&ident_mat());
        bin.extend_from_slice(&ident_mat());
        bin.extend_from_slice(&ident_mat());
        pad4(&mut bin);
        let time_at = bin.len();
        for t in [0.0f32, 1.0] {
            bin.extend_from_slice(&t.to_le_bytes());
        }
        for v in [0.0f32, 0.0, 0.0, 0.0, 0.1, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        pad4(&mut bin);
        let joints_at = bin.len();
        bin.extend_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0]);
        pad4(&mut bin);
        let weights_at = bin.len();
        for _ in 0..3 {
            for w in [1.0f32, 0.0, 0.0, 0.0] {
                bin.extend_from_slice(&w.to_le_bytes());
            }
        }
        pad4(&mut bin);
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [
                {"name": "Root", "children": [1, 2, 3]},
                {"name": "Hand"},
                {"name": "Head"},
                {"name": "Body", "mesh": 0, "skin": 0}
            ],
            "meshes": [{
                "primitives": [{
                    "attributes": {
                        "POSITION": 0,
                        "TEXCOORD_0": 1,
                        "JOINTS_0": 5,
                        "WEIGHTS_0": 6
                    },
                    "indices": 2,
                    "mode": 4
                }]
            }],
            "skins": [{
                "joints": [0, 1, 2],
                "skeleton": 0,
                "inverseBindMatrices": 3
            }],
            "animations": [{
                "name": "wave",
                "channels": [{"sampler": 0, "target": {"node": 1, "path": "translation"}}],
                "samplers": [{"input": 4, "output": 7, "interpolation": "LINEAR"}]
            }],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0,0,0], "max": [1,1,0]},
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC2", "byteOffset": 36},
                {"bufferView": 0, "componentType": 5123, "count": 3, "type": "SCALAR", "byteOffset": 60},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "MAT4"},
                {"bufferView": 2, "componentType": 5126, "count": 2, "type": "SCALAR"},
                {"bufferView": 3, "componentType": 5121, "count": 3, "type": "VEC4"},
                {"bufferView": 4, "componentType": 5126, "count": 3, "type": "VEC4"},
                {"bufferView": 2, "componentType": 5126, "count": 2, "type": "VEC3", "byteOffset": 8}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 66},
                {"buffer": 0, "byteOffset": ibm_at, "byteLength": 192},
                {"buffer": 0, "byteOffset": time_at, "byteLength": 32},
                {"buffer": 0, "byteOffset": joints_at, "byteLength": 12},
                {"buffer": 0, "byteOffset": weights_at, "byteLength": 48}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        write_glb(&doc, &bin).expect("base glb")
    }

    fn meshy_item() -> Vec<u8> {
        let mut bin = triangle_bin();
        let img_at = bin.len();
        bin.extend_from_slice(PNG_1X1);
        pad4(&mut bin);
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"name": "prop", "mesh": 0}],
            "meshes": [{
                "primitives": [{
                    "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
                    "indices": 2,
                    "mode": 4,
                    "material": 0
                }]
            }],
            "materials": [{
                "pbrMetallicRoughness": {
                    "baseColorTexture": {"index": 0},
                    "metallicFactor": 0.0,
                    "roughnessFactor": 1.0
                }
            }],
            "textures": [{"source": 0, "sampler": 0}],
            "samplers": [{"magFilter": 9729, "minFilter": 9729}],
            "images": [{"bufferView": 1, "mimeType": "image/png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0,0,0], "max": [1,1,0]},
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC2", "byteOffset": 36},
                {"bufferView": 0, "componentType": 5123, "count": 3, "type": "SCALAR", "byteOffset": 60}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 66},
                {"buffer": 0, "byteOffset": img_at, "byteLength": PNG_1X1.len()}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        write_glb(&doc, &bin).expect("meshy glb")
    }

    fn sculta_item() -> Vec<u8> {
        let bin = triangle_bin();
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0, 2]}],
            "nodes": [
                {"name": "frame", "children": [1], "translation": [0.0, 0.2, 0.0]},
                {"name": "pane", "mesh": 0},
                {"name": "handle", "mesh": 0, "translation": [0.4, 0.0, 0.0]}
            ],
            "meshes": [{
                "primitives": [{
                    "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
                    "indices": 2,
                    "mode": 4,
                    "material": 0
                }]
            }],
            "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [0.2, 0.2, 0.2, 1.0]}}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0,0,0], "max": [1,1,0]},
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC2", "byteOffset": 36},
                {"bufferView": 0, "componentType": 5123, "count": 3, "type": "SCALAR", "byteOffset": 60}
            ],
            "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 66}],
            "buffers": [{"byteLength": bin.len()}]
        });
        write_glb(&doc, &bin).expect("sculta glb")
    }

    fn glb_doc(bytes: &[u8]) -> Value {
        parse_glb(bytes).unwrap().0
    }

    fn named<'a>(doc: &'a Value, name: &str) -> &'a Value {
        doc["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == name)
            .unwrap()
    }

    #[test]
    fn attaches_meshy_item_and_keeps_animation() {
        let out = attach(
            &rigged_base(),
            &[(
                json!({
                    "id": "hat",
                    "bone": "Head",
                    "translation": [0.0, 0.12, 0.0],
                    "rotation": [0.0, 0.0, 0.0, 1.0],
                    "scale": [1.0, 1.0, 1.0]
                }),
                meshy_item(),
            )],
        )
        .unwrap();
        let doc = glb_doc(&out);
        let gltf = gltf::Gltf::from_slice(&out).unwrap();
        assert_eq!(gltf.animations().count(), 1);
        assert_eq!(doc["animations"][0]["name"], "wave");
        assert_eq!(doc["animations"][0]["channels"][0]["target"]["node"], 1);
        let hat = named(&doc, "hat");
        assert_eq!(
            serde_json::from_value::<[f32; 3]>(hat["translation"].clone()).unwrap(),
            [0., 0.12, 0.]
        );
        assert_eq!(hat["rotation"], json!([0.0, 0.0, 0.0, 1.0]));
        let head = named(&doc, "Head");
        let hat_i = doc["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .position(|n| n["name"] == "hat")
            .unwrap();
        assert!(head["children"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_u64() == Some(hat_i as u64)));
        assert_eq!(doc["images"].as_array().unwrap().len(), 1);
        assert_eq!(
            doc["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["index"],
            0
        );
        let prop = named(&doc, "prop");
        assert_eq!(prop["mesh"], 1);
        assert_eq!(
            hat["children"][0],
            json!(doc["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .position(|n| n["name"] == "prop")
                .unwrap())
        );
        let img_bv = doc["images"][0]["bufferView"].as_u64().unwrap() as usize;
        assert!(img_bv > 0);
        let (_, bin) = parse_glb(&out).unwrap();
        let view = &doc["bufferViews"][img_bv];
        let off = view["byteOffset"].as_u64().unwrap() as usize;
        let len = view["byteLength"].as_u64().unwrap() as usize;
        assert_eq!(&bin[off..off + 8], &PNG_1X1[..8]);
        assert_eq!(len, PNG_1X1.len());
    }

    #[test]
    fn attaches_sculta_multi_node_scene() {
        let out = attach(
            &rigged_base(),
            &[(
                json!({"id": "lantern", "bone": "Hand", "translation": [0.05, 0.0, 0.0]}),
                sculta_item(),
            )],
        )
        .unwrap();
        let doc = glb_doc(&out);
        let socket = named(&doc, "lantern");
        assert_eq!(socket["children"].as_array().unwrap().len(), 2);
        assert_eq!(named(&doc, "frame")["translation"], json!([0.0, 0.2, 0.0]));
        assert_eq!(named(&doc, "handle")["mesh"], 1);
        assert_eq!(doc["animations"][0]["samplers"][0]["input"], 4);
    }

    #[test]
    fn attaches_two_items() {
        let out = attach(
            &rigged_base(),
            &[
                (json!({"id": "hat", "bone": "Head"}), meshy_item()),
                (json!({"id": "lantern", "bone": "Hand"}), sculta_item()),
            ],
        )
        .unwrap();
        let doc = glb_doc(&out);
        assert_eq!(doc["images"].as_array().unwrap().len(), 1);
        assert_eq!(doc["materials"].as_array().unwrap().len(), 2);
        assert_eq!(
            doc["materials"][1]["pbrMetallicRoughness"]["baseColorFactor"][0],
            0.2
        );
        assert_eq!(named(&doc, "hat")["scale"], json!([1.0, 1.0, 1.0]));
        gltf::Gltf::from_slice(&out).unwrap();
    }

    #[test]
    fn rejects_bad_transforms() {
        let base = rigged_base();
        let item = meshy_item();
        let err = attach(
            &base,
            &[(
                json!({"id": "hat", "bone": "Head", "rotation": [0.0, 0.0, 1.0]}),
                item.clone(),
            )],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("rotation"), "{err}");
        let err = attach(
            &base,
            &[(
                json!({"id": "hat", "bone": "Head", "scale": [1.0, 0.0, 1.0]}),
                item.clone(),
            )],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("scale"), "{err}");
        let err = attach(
            &base,
            &[(
                json!({"id": "hat", "bone": "Head", "translation": [0.0, "bad", 0.0]}),
                item,
            )],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("translation"), "{err}");
    }

    #[test]
    fn rejects_missing_or_duplicate_bone() {
        let mut doc = glb_doc(&rigged_base());
        doc["nodes"][2]["name"] = json!("Hand");
        let (_, bin) = parse_glb(&rigged_base()).unwrap();
        let dup = write_glb(&doc, &bin).unwrap();
        let err = attach(
            &dup,
            &[(json!({"id": "hat", "bone": "Hand"}), meshy_item())],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("unique"), "{err}");
        let err = attach(
            &rigged_base(),
            &[(json!({"id": "hat", "bone": "Tail"}), meshy_item())],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Missing bone"), "{err}");
    }

    #[test]
    fn rejects_external_and_skinned_item() {
        let doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "buffers": [{"uri": "x.bin", "byteLength": 3}],
            "bufferViews": [{"buffer": 0, "byteLength": 3}]
        });
        let bytes = write_glb(&doc, &[1, 2, 3]).unwrap();
        let err = attach(
            &rigged_base(),
            &[(json!({"id": "hat", "bone": "Head"}), bytes)],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("self-contained"), "{err}");
        let err = attach(
            &rigged_base(),
            &[(json!({"id": "copy", "bone": "Head"}), rigged_base())],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("static"), "{err}");
    }
}

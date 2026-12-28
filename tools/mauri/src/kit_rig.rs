//! GLB skeleton inspector and clip combiner for Meshy/Mixamo single-skin files.

use crate::kit::write_glb;
fn parse_glb(bytes: &[u8]) -> Result<Glb> {
    let (doc, bin) = crate::kit::parse_glb(bytes)?;
    Ok(Glb { doc, bin })
}
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

const REST_EPS: f32 = 1e-4;
const SEAM_EPS: f32 = 1e-5;
const WEIGHT_EPS: f32 = 1e-3;
const MAX_COUNT: usize = 8_000_000;

/// Report joint names, clip durations, weight issues, invalid indices, and loop seams.
pub fn inspect(bytes: &[u8]) -> Result<Value> {
    let glb = parse_glb(bytes)?;
    reject_external_uris(&glb.doc)?;
    let nodes = nodes(&glb.doc)?;
    let skins = skins(&glb.doc);
    let joints = joint_names(&glb.doc, nodes);
    let clips = clip_summaries(&glb)?;
    let weight_issues = weight_issues(&glb)?;
    let invalid_indices = invalid_indices(&glb, nodes, skins)?;
    let loop_seams = loop_seams(&glb, nodes)?;
    Ok(json!({
        "joints": joints,
        "clips": clips,
        "weightIssues": weight_issues,
        "invalidIndices": invalid_indices,
        "loopSeams": loop_seams,
    }))
}

/// Merge one animation from each clip file into `base`, renaming by the given names.
///
/// Channels remap through unique node names. Existing base animations stay in place.
/// Only animation accessor bytes are appended; textures and meshes are left untouched.
pub fn combine(base: &[u8], clips: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut dst = parse_glb(base)?;
    reject_external_uris(&dst.doc)?;
    require_single_skin(&dst.doc)?;
    let dst_nodes = named_nodes(&dst.doc)?;
    if clips.is_empty() {
        return write_glb(&dst.doc, &dst.bin);
    }

    let mut used_names = existing_clip_names(&dst.doc);
    for (name, bytes) in clips {
        if name.trim().is_empty() {
            bail!("Clip rename must be non-empty");
        }
        if !used_names.insert(name.clone()) {
            bail!("Duplicate clip name {name}");
        }
        let src = parse_glb(bytes)?;
        reject_external_uris(&src.doc)?;
        require_single_skin(&src.doc)?;
        let anims = animations(&src.doc);
        if anims.len() != 1 {
            bail!("Each clip file must contain a single animation");
        }
        let src_nodes = named_nodes(&src.doc)?;
        require_compatible(&dst_nodes, &src_nodes)?;
        require_joint_names(&dst.doc, &src.doc, &dst_nodes, &src_nodes)?;
        append_animation(&mut dst, &src, &src_nodes, &dst_nodes, name)?;
    }
    if let Some(buf) = dst
        .doc
        .get_mut("buffers")
        .and_then(Value::as_array_mut)
        .and_then(|b| b.first_mut())
        .and_then(Value::as_object_mut)
    {
        buf.insert("byteLength".into(), json!(dst.bin.len()));
        buf.remove("uri");
    } else {
        dst.doc
            .as_object_mut()
            .ok_or_else(|| anyhow!("Invalid glTF document"))?
            .insert("buffers".into(), json!([{ "byteLength": dst.bin.len() }]));
    }
    write_glb(&dst.doc, &dst.bin)
}

struct Glb {
    doc: Value,
    bin: Vec<u8>,
}

#[derive(Clone)]
struct NodeInfo {
    index: usize,
    parent: Option<String>,
    translation: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
    matrix: Option<[f32; 16]>,
}

fn reject_external_uris(doc: &Value) -> Result<()> {
    for key in ["buffers", "images"] {
        if let Some(items) = doc.get(key).and_then(Value::as_array) {
            for item in items {
                if let Some(uri) = item.get("uri").and_then(Value::as_str) {
                    if !uri.starts_with("data:") {
                        bail!("External URIs are not supported");
                    }
                }
            }
        }
    }
    Ok(())
}

fn require_single_skin(doc: &Value) -> Result<()> {
    match doc.get("skins").and_then(Value::as_array) {
        Some(s) if s.len() == 1 => Ok(()),
        _ => bail!("Expected a single-skin GLB"),
    }
}

fn nodes(doc: &Value) -> Result<&[Value]> {
    Ok(doc
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]))
}

fn skins(doc: &Value) -> &[Value] {
    doc.get("skins")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn animations(doc: &Value) -> &[Value] {
    doc.get("animations")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn accessors(doc: &Value) -> &[Value] {
    doc.get("accessors")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn node_name(node: &Value) -> String {
    node.get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn parent_map(nodes: &[Value]) -> Result<Vec<Option<usize>>> {
    let mut parents = vec![None; nodes.len()];
    for (i, node) in nodes.iter().enumerate() {
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children {
                let c = child
                    .as_u64()
                    .ok_or_else(|| anyhow!("Invalid node child"))? as usize;
                if c >= nodes.len() {
                    bail!("Invalid node child");
                }
                if parents[c].is_some() {
                    bail!("Node has multiple parents");
                }
                parents[c] = Some(i);
            }
        }
    }
    Ok(parents)
}

type Rest = ([f32; 3], [f32; 4], [f32; 3], Option<[f32; 16]>);
fn rest_of(node: &Value) -> Result<Rest> {
    if let Some(m) = node.get("matrix").and_then(Value::as_array) {
        if m.len() != 16 {
            bail!("Invalid node matrix");
        }
        let mut mat = [0f32; 16];
        for (i, v) in m.iter().enumerate() {
            mat[i] = v.as_f64().ok_or_else(|| anyhow!("Invalid node matrix"))? as f32;
        }
        return Ok(([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0; 3], Some(mat)));
    }
    let translation = vec3(node.get("translation"), [0.0, 0.0, 0.0])?;
    let rotation = vec4(node.get("rotation"), [0.0, 0.0, 0.0, 1.0])?;
    let scale = vec3(node.get("scale"), [1.0, 1.0, 1.0])?;
    Ok((translation, rotation, scale, None))
}

fn vec3(v: Option<&Value>, default: [f32; 3]) -> Result<[f32; 3]> {
    match v {
        None => Ok(default),
        Some(Value::Array(a)) if a.len() == 3 => Ok([
            a[0].as_f64().ok_or_else(|| anyhow!("Invalid vec3"))? as f32,
            a[1].as_f64().ok_or_else(|| anyhow!("Invalid vec3"))? as f32,
            a[2].as_f64().ok_or_else(|| anyhow!("Invalid vec3"))? as f32,
        ]),
        _ => bail!("Invalid vec3"),
    }
}

fn vec4(v: Option<&Value>, default: [f32; 4]) -> Result<[f32; 4]> {
    match v {
        None => Ok(default),
        Some(Value::Array(a)) if a.len() == 4 => Ok([
            a[0].as_f64().ok_or_else(|| anyhow!("Invalid vec4"))? as f32,
            a[1].as_f64().ok_or_else(|| anyhow!("Invalid vec4"))? as f32,
            a[2].as_f64().ok_or_else(|| anyhow!("Invalid vec4"))? as f32,
            a[3].as_f64().ok_or_else(|| anyhow!("Invalid vec4"))? as f32,
        ]),
        _ => bail!("Invalid vec4"),
    }
}

fn named_nodes(doc: &Value) -> Result<HashMap<String, NodeInfo>> {
    let nodes = nodes(doc)?;
    let parents = parent_map(nodes)?;
    let mut map = HashMap::new();
    for (i, node) in nodes.iter().enumerate() {
        let name = node_name(node);
        if name.is_empty() {
            continue;
        }
        if map.contains_key(&name) {
            bail!("Node names must be unique");
        }
        let (translation, rotation, scale, matrix) = rest_of(node)?;
        let parent = parents[i].map(|p| node_name(&nodes[p]));
        map.insert(
            name.clone(),
            NodeInfo {
                index: i,
                parent,
                translation,
                rotation,
                scale,
                matrix,
            },
        );
    }
    Ok(map)
}

fn joint_names(doc: &Value, nodes: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for skin in skins(doc) {
        if let Some(joints) = skin.get("joints").and_then(Value::as_array) {
            for j in joints {
                if let Some(i) = j.as_u64().map(|n| n as usize) {
                    if i < nodes.len() {
                        let name = node_name(&nodes[i]);
                        if seen.insert(name.clone()) {
                            out.push(name);
                        }
                    }
                }
            }
        }
    }
    out
}

fn clip_summaries(glb: &Glb) -> Result<Vec<Value>> {
    let mut clips = Vec::new();
    for anim in animations(&glb.doc) {
        let name = anim
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut duration = 0f32;
        if let Some(samplers) = anim.get("samplers").and_then(Value::as_array) {
            for sampler in samplers {
                if let Some(input) = sampler.get("input").and_then(Value::as_u64) {
                    if let Ok(times) = read_f32s(glb, input as usize) {
                        if let Some(last) = times.last() {
                            duration = duration.max(*last);
                        }
                    }
                }
            }
        }
        clips.push(json!({ "name": name, "duration": duration }));
    }
    Ok(clips)
}

fn mesh_skin_map(doc: &Value) -> HashMap<usize, usize> {
    let mut map = HashMap::new();
    if let Ok(nodes) = nodes(doc) {
        for node in nodes {
            if let (Some(mesh), Some(skin)) = (
                node.get("mesh").and_then(Value::as_u64),
                node.get("skin").and_then(Value::as_u64),
            ) {
                map.entry(mesh as usize).or_insert(skin as usize);
            }
        }
    }
    map
}

#[derive(Default)]
struct Issues(Vec<Value>);
impl Issues {
    fn push(&mut self, v: Value) -> Result<()> {
        if self.0.len() >= 256 {
            bail!("more than 256 rig issues")
        }
        self.0.push(v);
        Ok(())
    }
}

fn weight_issues(glb: &Glb) -> Result<Vec<Value>> {
    let mut issues = Issues::default();
    let mesh_skins = mesh_skin_map(&glb.doc);
    let meshes = glb
        .doc
        .get("meshes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    for (mesh_i, mesh) in meshes.iter().enumerate() {
        if !mesh_skins.contains_key(&mesh_i) {
            continue;
        }
        let prims = mesh
            .get("primitives")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for (prim_i, prim) in prims.iter().enumerate() {
            let attrs = prim.get("attributes").and_then(Value::as_object);
            let joints_acc = attrs
                .and_then(|a| a.get("JOINTS_0"))
                .and_then(Value::as_u64);
            let weights_acc = attrs
                .and_then(|a| a.get("WEIGHTS_0"))
                .and_then(Value::as_u64);
            if joints_acc.is_none() || weights_acc.is_none() {
                issues.push(json!({
                    "mesh": mesh_i,
                    "primitive": prim_i,
                    "reason": "missingSkinAttributes",
                }))?;
                continue;
            }
            let weights = match read_weights(glb, weights_acc.unwrap() as usize) {
                Ok(w) => w,
                Err(_) => {
                    issues.push(json!({
                        "mesh": mesh_i,
                        "primitive": prim_i,
                        "reason": "unreadableWeights",
                    }))?;
                    continue;
                }
            };
            let joints = match read_joints(glb, joints_acc.unwrap() as usize) {
                Ok(j) => j,
                Err(_) => {
                    issues.push(json!({
                        "mesh": mesh_i,
                        "primitive": prim_i,
                        "reason": "unreadableJoints",
                    }))?;
                    continue;
                }
            };
            if joints.len() != weights.len() {
                issues.push(json!({
                    "mesh": mesh_i,
                    "primitive": prim_i,
                    "reason": "countMismatch",
                }))?;
            }
            let n = joints.len().min(weights.len());
            for (v, w) in weights.iter().take(n).enumerate() {
                if w.iter().any(|x| !x.is_finite() || *x < 0.0) {
                    issues.push(json!({
                        "mesh": mesh_i,
                        "primitive": prim_i,
                        "vertex": v,
                        "reason": "invalidWeight",
                    }))?;
                    continue;
                }
                let sum: f32 = w.iter().sum();
                if (sum - 1.0).abs() > WEIGHT_EPS {
                    issues.push(json!({
                        "mesh": mesh_i,
                        "primitive": prim_i,
                        "vertex": v,
                        "reason": "sum",
                        "sum": sum,
                    }))?;
                }
            }
        }
    }
    Ok(issues.0)
}

fn invalid_indices(glb: &Glb, nodes: &[Value], skins: &[Value]) -> Result<Vec<Value>> {
    let mut issues = Issues::default();
    for (skin_i, skin) in skins.iter().enumerate() {
        if let Some(joints) = skin.get("joints").and_then(Value::as_array) {
            for (slot, j) in joints.iter().enumerate() {
                match j.as_u64() {
                    Some(i) if (i as usize) < nodes.len() => {}
                    Some(i) => issues.push(json!({
                        "kind": "skinJoint",
                        "skin": skin_i,
                        "slot": slot,
                        "index": i,
                    }))?,
                    None => issues.push(json!({
                        "kind": "skinJoint",
                        "skin": skin_i,
                        "slot": slot,
                    }))?,
                }
            }
        }
        if let Some(skel) = skin.get("skeleton").and_then(Value::as_u64) {
            if skel as usize >= nodes.len() {
                issues.push(json!({
                    "kind": "skeleton",
                    "skin": skin_i,
                    "index": skel,
                }))?;
            }
        }
    }

    let mesh_skins = mesh_skin_map(&glb.doc);
    let meshes = glb
        .doc
        .get("meshes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    for (mesh_i, mesh) in meshes.iter().enumerate() {
        let Some(&skin_i) = mesh_skins.get(&mesh_i) else {
            continue;
        };
        let joint_count = skins
            .get(skin_i)
            .and_then(|s| s.get("joints"))
            .and_then(Value::as_array)
            .map(|j| j.len())
            .unwrap_or(0);
        let prims = mesh
            .get("primitives")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for (prim_i, prim) in prims.iter().enumerate() {
            let Some(acc) = prim.pointer("/attributes/JOINTS_0").and_then(Value::as_u64) else {
                continue;
            };
            if let Ok(joints) = read_joints(glb, acc as usize) {
                for (v, js) in joints.iter().enumerate() {
                    for j in js {
                        if *j as usize >= joint_count {
                            issues.push(json!({
                                "kind": "joint",
                                "mesh": mesh_i,
                                "primitive": prim_i,
                                "vertex": v,
                                "index": j,
                                "jointCount": joint_count,
                            }))?;
                        }
                    }
                }
            }
        }
    }

    for (clip_i, anim) in animations(&glb.doc).iter().enumerate() {
        let clip = anim
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let samplers = anim
            .get("samplers")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if let Some(channels) = anim.get("channels").and_then(Value::as_array) {
            for (ch_i, ch) in channels.iter().enumerate() {
                let sampler = ch.get("sampler").and_then(Value::as_u64);
                if sampler
                    .map(|s| s as usize >= samplers.len())
                    .unwrap_or(true)
                {
                    issues.push(json!({
                        "kind": "animationSampler",
                        "clip": clip,
                        "clipIndex": clip_i,
                        "channel": ch_i,
                    }))?;
                }
                let node = ch.pointer("/target/node").and_then(Value::as_u64);
                if node.map(|n| n as usize >= nodes.len()).unwrap_or(true) {
                    issues.push(json!({
                        "kind": "animationTarget",
                        "clip": clip,
                        "clipIndex": clip_i,
                        "channel": ch_i,
                        "node": node,
                    }))?;
                }
            }
        }
        for (s_i, sampler) in samplers.iter().enumerate() {
            for key in ["input", "output"] {
                let idx = sampler.get(key).and_then(Value::as_u64);
                if idx
                    .map(|i| i as usize >= accessors(&glb.doc).len())
                    .unwrap_or(true)
                {
                    issues.push(json!({
                        "kind": "animationAccessor",
                        "clip": clip,
                        "clipIndex": clip_i,
                        "sampler": s_i,
                        "field": key,
                    }))?;
                }
            }
        }
    }
    Ok(issues.0)
}

fn loop_seams(glb: &Glb, nodes: &[Value]) -> Result<Vec<Value>> {
    let mut seams = Vec::new();
    for anim in animations(&glb.doc) {
        let clip = anim
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let samplers = anim
            .get("samplers")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let Some(channels) = anim.get("channels").and_then(Value::as_array) else {
            continue;
        };
        for ch in channels {
            let Some(s_i) = ch
                .get("sampler")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
            else {
                continue;
            };
            let Some(sampler) = samplers.get(s_i) else {
                continue;
            };
            let Some(node_i) = ch
                .pointer("/target/node")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
            else {
                continue;
            };
            let path = ch
                .pointer("/target/path")
                .and_then(Value::as_str)
                .unwrap_or("");
            let Some(input) = sampler.get("input").and_then(Value::as_u64) else {
                continue;
            };
            let Some(output) = sampler.get("output").and_then(Value::as_u64) else {
                continue;
            };
            let times = match read_f32s(glb, input as usize) {
                Ok(t) => t,
                Err(_) => continue,
            };
            if times.len() < 2 {
                continue;
            }
            let interp = sampler
                .get("interpolation")
                .and_then(Value::as_str)
                .unwrap_or("LINEAR");
            let values = match read_f32s(glb, output as usize) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let width = match path {
                "translation" | "scale" => 3,
                "rotation" => 4,
                "weights" => {
                    if times.is_empty() {
                        continue;
                    }
                    values.len() / (times.len() * if interp == "CUBICSPLINE" { 3 } else { 1 })
                }
                _ => continue,
            };
            if width == 0 {
                continue;
            }
            let stride = width * if interp == "CUBICSPLINE" { 3 } else { 1 };
            if values.len() < stride * times.len() {
                continue;
            }
            let first_off = if interp == "CUBICSPLINE" { width } else { 0 };
            let last_base = (times.len() - 1) * stride;
            let last_off = last_base + if interp == "CUBICSPLINE" { width } else { 0 };
            let first = &values[first_off..first_off + width];
            let last = &values[last_off..last_off + width];
            let deviation = if path == "rotation" && width == 4 {
                quat_angle(first, last)
            } else {
                l2(first, last)
            };
            if deviation > SEAM_EPS {
                let node = if node_i < nodes.len() {
                    node_name(&nodes[node_i])
                } else {
                    String::new()
                };
                seams.push(json!({
                    "clip": clip,
                    "node": node,
                    "path": path,
                    "deviation": deviation,
                }));
            }
        }
    }
    Ok(seams)
}

fn require_compatible(
    dst: &HashMap<String, NodeInfo>,
    src: &HashMap<String, NodeInfo>,
) -> Result<()> {
    for (name, s) in src {
        let Some(d) = dst.get(name) else {
            continue;
        };
        if d.parent.as_deref().unwrap_or("") != s.parent.as_deref().unwrap_or("") {
            bail!("Incompatible hierarchy for node {name}");
        }
        if !rest_compatible(d, s) {
            bail!("Incompatible rest transform for node {name}");
        }
    }
    Ok(())
}

fn rest_compatible(a: &NodeInfo, b: &NodeInfo) -> bool {
    match (a.matrix, b.matrix) {
        (Some(ma), Some(mb)) => ma.iter().zip(mb).all(|(x, y)| (x - y).abs() <= REST_EPS),
        (None, None) => {
            a.translation
                .iter()
                .zip(b.translation)
                .all(|(x, y)| (x - y).abs() <= REST_EPS)
                && a.scale
                    .iter()
                    .zip(b.scale)
                    .all(|(x, y)| (x - y).abs() <= REST_EPS)
                && quat_dot_abs(a.rotation, b.rotation) >= 1.0 - REST_EPS
        }
        _ => false,
    }
}

fn require_joint_names(
    dst_doc: &Value,
    src_doc: &Value,
    dst_nodes: &HashMap<String, NodeInfo>,
    src_nodes: &HashMap<String, NodeInfo>,
) -> Result<()> {
    let dst_list = nodes(dst_doc)?;
    let src_list = nodes(src_doc)?;
    for skin in skins(src_doc) {
        if let Some(joints) = skin.get("joints").and_then(Value::as_array) {
            for j in joints {
                let i = j.as_u64().ok_or_else(|| anyhow!("Invalid skin joint"))? as usize;
                if i >= src_list.len() {
                    bail!("Invalid skin joint");
                }
                let name = node_name(&src_list[i]);
                if name.is_empty()
                    || !dst_nodes.contains_key(&name)
                    || !src_nodes.contains_key(&name)
                {
                    bail!("Incompatible skeleton joint names");
                }
            }
        }
    }
    for skin in skins(dst_doc) {
        if let Some(joints) = skin.get("joints").and_then(Value::as_array) {
            for j in joints {
                let i = j.as_u64().ok_or_else(|| anyhow!("Invalid skin joint"))? as usize;
                if i >= dst_list.len() {
                    bail!("Invalid skin joint");
                }
            }
        }
    }
    Ok(())
}

fn existing_clip_names(doc: &Value) -> HashSet<String> {
    animations(doc)
        .iter()
        .map(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

fn append_animation(
    dst: &mut Glb,
    src: &Glb,
    src_nodes: &HashMap<String, NodeInfo>,
    dst_nodes: &HashMap<String, NodeInfo>,
    name: &str,
) -> Result<()> {
    let anim = animations(&src.doc)[0].clone();
    let samplers = anim
        .get("samplers")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Animation missing samplers"))?;
    let channels = anim
        .get("channels")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Animation missing channels"))?;

    let mut accessor_map: HashMap<usize, usize> = HashMap::new();
    let mut new_samplers = Vec::new();
    for sampler in samplers {
        let input = sampler
            .get("input")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Invalid animation sampler"))? as usize;
        let output = sampler
            .get("output")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Invalid animation sampler"))? as usize;
        let input_dst = copy_accessor(dst, src, input, &mut accessor_map)?;
        let output_dst = copy_accessor(dst, src, output, &mut accessor_map)?;
        let mut s = Map::new();
        s.insert("input".into(), json!(input_dst));
        s.insert("output".into(), json!(output_dst));
        if let Some(interp) = sampler.get("interpolation") {
            s.insert("interpolation".into(), interp.clone());
        }
        new_samplers.push(Value::Object(s));
    }

    let src_list = nodes(&src.doc)?;
    let mut new_channels = Vec::new();
    for ch in channels {
        let sampler = ch
            .get("sampler")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Invalid animation channel"))? as usize;
        if sampler >= new_samplers.len() {
            bail!("Invalid animation channel");
        }
        let node_i = ch
            .pointer("/target/node")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Invalid animation target"))? as usize;
        if node_i >= src_list.len() {
            bail!("Invalid animation target");
        }
        let src_name = node_name(&src_list[node_i]);
        if src_name.is_empty() {
            bail!("Animation target node must be named");
        }
        let Some(dst_info) = dst_nodes.get(&src_name) else {
            bail!("Animation target {src_name} is missing from base");
        };
        let Some(src_info) = src_nodes.get(&src_name) else {
            bail!("Animation target {src_name} is missing from clip");
        };
        if dst_info.parent.as_deref().unwrap_or("") != src_info.parent.as_deref().unwrap_or("") {
            bail!("Incompatible hierarchy for node {src_name}");
        }
        if !rest_compatible(dst_info, src_info) {
            bail!("Incompatible rest transform for node {src_name}");
        }
        let path = ch
            .pointer("/target/path")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Invalid animation path"))?;
        if !matches!(path, "translation" | "rotation" | "scale" | "weights") {
            bail!("Unsupported animation path {path}");
        }
        new_channels.push(json!({
            "sampler": sampler,
            "target": { "node": dst_info.index, "path": path },
        }));
    }

    let mut new_anim = Map::new();
    new_anim.insert("name".into(), json!(name));
    new_anim.insert("samplers".into(), Value::Array(new_samplers));
    new_anim.insert("channels".into(), Value::Array(new_channels));

    let obj = dst
        .doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("Invalid glTF document"))?;
    match obj.get_mut("animations") {
        Some(Value::Array(list)) => list.push(Value::Object(new_anim)),
        _ => {
            obj.insert(
                "animations".into(),
                Value::Array(vec![Value::Object(new_anim)]),
            );
        }
    }
    Ok(())
}

fn copy_accessor(
    dst: &mut Glb,
    src: &Glb,
    index: usize,
    map: &mut HashMap<usize, usize>,
) -> Result<usize> {
    if let Some(&existing) = map.get(&index) {
        return Ok(existing);
    }
    let acc = accessors(&src.doc)
        .get(index)
        .ok_or_else(|| anyhow!("Invalid animation accessor"))?
        .clone();
    if acc.get("sparse").is_some() {
        bail!("Sparse animation accessors are unsupported");
    }
    let packed = read_accessor_bytes(src, index)?;
    while !dst.bin.len().is_multiple_of(4) {
        dst.bin.push(0);
    }
    let offset = dst.bin.len();
    dst.bin.extend_from_slice(&packed);

    let views = dst
        .doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("Invalid glTF document"))?
        .entry("bufferViews")
        .or_insert_with(|| json!([]));
    let views = views
        .as_array_mut()
        .ok_or_else(|| anyhow!("Invalid bufferViews"))?;
    let view_index = views.len();
    views.push(json!({
        "buffer": 0,
        "byteOffset": offset,
        "byteLength": packed.len(),
    }));

    let mut out = Map::new();
    for key in ["componentType", "count", "type", "normalized", "min", "max"] {
        if let Some(v) = acc.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    out.insert("bufferView".into(), json!(view_index));
    out.insert("byteOffset".into(), json!(0));

    let accessors = dst
        .doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("Invalid glTF document"))?
        .entry("accessors")
        .or_insert_with(|| json!([]));
    let accessors = accessors
        .as_array_mut()
        .ok_or_else(|| anyhow!("Invalid accessors"))?;
    let new_index = accessors.len();
    accessors.push(Value::Object(out));
    map.insert(index, new_index);
    Ok(new_index)
}

fn read_f32s(glb: &Glb, index: usize) -> Result<Vec<f32>> {
    let acc = accessors(&glb.doc)
        .get(index)
        .ok_or_else(|| anyhow!("Invalid accessor"))?;
    if acc.get("componentType").and_then(Value::as_u64) != Some(5126) {
        bail!("Expected float accessor");
    }
    let bytes = read_accessor_bytes(glb, index)?;
    if bytes.len() % 4 != 0 {
        bail!("Invalid float accessor");
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

fn read_weights(glb: &Glb, index: usize) -> Result<Vec<[f32; 4]>> {
    let acc = accessors(&glb.doc)
        .get(index)
        .ok_or_else(|| anyhow!("Invalid WEIGHTS_0"))?;
    if acc.get("type").and_then(Value::as_str) != Some("VEC4") {
        bail!("WEIGHTS_0 must be VEC4");
    }
    let component = acc
        .get("componentType")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Invalid WEIGHTS_0"))?;
    let normalized = acc
        .get("normalized")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let count = acc.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let bytes = read_accessor_bytes(glb, index)?;
    let width = component_size(component)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut w = [0f32; 4];
        for (c, slot) in w.iter_mut().enumerate() {
            let at = (i * 4 + c) * width;
            *slot = decode_component(&bytes[at..at + width], component, normalized)?;
        }
        out.push(w);
    }
    Ok(out)
}

fn read_joints(glb: &Glb, index: usize) -> Result<Vec<[u16; 4]>> {
    let acc = accessors(&glb.doc)
        .get(index)
        .ok_or_else(|| anyhow!("Invalid JOINTS_0"))?;
    if acc.get("type").and_then(Value::as_str) != Some("VEC4") {
        bail!("JOINTS_0 must be VEC4");
    }
    let component = acc
        .get("componentType")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Invalid JOINTS_0"))?;
    if !matches!(component, 5121 | 5123) {
        bail!("JOINTS_0 must be unsigned bytes or shorts");
    }
    let count = acc.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let bytes = read_accessor_bytes(glb, index)?;
    let width = component_size(component)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut js = [0u16; 4];
        for (c, slot) in js.iter_mut().enumerate() {
            let at = (i * 4 + c) * width;
            *slot = if component == 5121 {
                bytes[at] as u16
            } else {
                u16::from_le_bytes([bytes[at], bytes[at + 1]])
            };
        }
        out.push(js);
    }
    Ok(out)
}

fn read_accessor_bytes(glb: &Glb, index: usize) -> Result<Vec<u8>> {
    let acc = accessors(&glb.doc)
        .get(index)
        .ok_or_else(|| anyhow!("Invalid accessor"))?;
    if acc.get("sparse").is_some() {
        bail!("Sparse accessors are unsupported");
    }
    let count = acc.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    if count > MAX_COUNT {
        bail!("Accessor count is too large");
    }
    let component = acc
        .get("componentType")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Invalid accessor"))?;
    let ty = acc
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Invalid accessor"))?;
    let elems = type_count(ty)?;
    let width = component_size(component)?;
    let packed_stride = elems
        .checked_mul(width)
        .ok_or_else(|| anyhow!("Invalid accessor"))?;
    let bv_index = acc
        .get("bufferView")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Accessor missing bufferView"))? as usize;
    let views = glb
        .doc
        .get("bufferViews")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Missing bufferViews"))?;
    let bv = views
        .get(bv_index)
        .ok_or_else(|| anyhow!("Invalid bufferView"))?;
    if bv.get("buffer").and_then(Value::as_u64).unwrap_or(0) != 0 {
        bail!("Only buffer 0 is supported");
    }
    let view_off = bv.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let view_len = bv
        .get("byteLength")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Invalid bufferView"))? as usize;
    let stride = bv
        .get("byteStride")
        .and_then(Value::as_u64)
        .map(|s| s as usize)
        .unwrap_or(packed_stride);
    if stride < packed_stride {
        bail!("Invalid byteStride");
    }
    let acc_off = acc.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let start = view_off
        .checked_add(acc_off)
        .ok_or_else(|| anyhow!("Invalid accessor offset"))?;
    let mut out = vec![0u8; count.saturating_mul(packed_stride)];
    for i in 0..count {
        let src = start
            .checked_add(i.saturating_mul(stride))
            .ok_or_else(|| anyhow!("Invalid accessor offset"))?;
        let end = src
            .checked_add(packed_stride)
            .ok_or_else(|| anyhow!("Invalid accessor offset"))?;
        if end > view_off + view_len || end > glb.bin.len() {
            bail!("Accessor overruns buffer");
        }
        let dst = i * packed_stride;
        out[dst..dst + packed_stride].copy_from_slice(&glb.bin[src..end]);
    }
    Ok(out)
}

fn decode_component(bytes: &[u8], component: u64, normalized: bool) -> Result<f32> {
    Ok(match component {
        5126 => f32::from_le_bytes(bytes.try_into().unwrap()),
        5121 => {
            let v = bytes[0] as f32;
            if normalized {
                v / 255.0
            } else {
                v
            }
        }
        5123 => {
            let v = u16::from_le_bytes(bytes.try_into().unwrap()) as f32;
            if normalized {
                v / 65535.0
            } else {
                v
            }
        }
        5120 => {
            let v = bytes[0] as i8 as f32;
            if normalized {
                (v / 127.0).max(-1.0)
            } else {
                v
            }
        }
        5122 => {
            let v = i16::from_le_bytes(bytes.try_into().unwrap()) as f32;
            if normalized {
                (v / 32767.0).max(-1.0)
            } else {
                v
            }
        }
        _ => bail!("Unsupported component type"),
    })
}

fn component_size(component: u64) -> Result<usize> {
    Ok(match component {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => bail!("Unsupported component type"),
    })
}

fn type_count(ty: &str) -> Result<usize> {
    Ok(match ty {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" | "MAT2" => 4,
        "MAT3" => 9,
        "MAT4" => 16,
        _ => bail!("Unsupported accessor type"),
    })
}

fn l2(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| {
            let d = x - y;
            d * d
        })
        .sum::<f32>()
        .sqrt()
}

fn quat_dot_abs(a: [f32; 4], b: [f32; 4]) -> f32 {
    (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]).abs()
}

fn quat_angle(a: &[f32], b: &[f32]) -> f32 {
    if a.len() < 4 || b.len() < 4 {
        return l2(a, b);
    }
    let dot = |x: &[f32], y: &[f32]| {
        x.iter()
            .zip(y)
            .map(|(&p, &q)| f64::from(p) * f64::from(q))
            .sum::<f64>()
    };
    let denom = (dot(a, a) * dot(b, b)).sqrt();
    if denom < 1e-16 {
        return l2(a, b);
    }
    (2.0 * (dot(a, b).abs() / denom).clamp(0., 1.).acos()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct RigOpts {
        clip: &'static str,
        duration: f32,
        hips_t: [f32; 3],
        spine_parent_mesh: bool,
        joint_index: u16,
        weights: [f32; 4],
        loop_end: [f32; 3],
        image: Option<u8>,
        extra_clip: bool,
        node_order_mesh_first: bool,
        uri: Option<&'static str>,
    }

    impl Default for RigOpts {
        fn default() -> Self {
            Self {
                clip: "Idle",
                duration: 1.0,
                hips_t: [0.0, 1.0, 0.0],
                spine_parent_mesh: false,
                joint_index: 0,
                weights: [1.0, 0.0, 0.0, 0.0],
                loop_end: [0.0, 1.0, 0.0],
                image: None,
                extra_clip: false,
                node_order_mesh_first: false,
                uri: None,
            }
        }
    }

    fn push_f32(bin: &mut Vec<u8>, values: &[f32]) -> (usize, usize) {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let off = bin.len();
        for v in values {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        (off, values.len() * 4)
    }

    fn push_u16(bin: &mut Vec<u8>, values: &[u16]) -> (usize, usize) {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let off = bin.len();
        for v in values {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        (off, values.len() * 2)
    }

    fn rig_glb(opts: RigOpts) -> Vec<u8> {
        let mut bin = Vec::new();
        let mut views = Vec::new();
        let mut accessors = Vec::new();
        let add_view = |bin_off: usize, len: usize, views: &mut Vec<Value>| {
            let i = views.len();
            views.push(json!({"buffer": 0, "byteOffset": bin_off, "byteLength": len}));
            i
        };

        let (off, len) = push_f32(&mut bin, &[0.0, 0.0, 0.0, 0.1, 0.0, 0.0, 0.0, 0.1, 0.0]);
        let pos_v = add_view(off, len, &mut views);
        accessors
            .push(json!({"bufferView": pos_v, "componentType": 5126, "count": 3, "type": "VEC3"}));
        let joints = [
            opts.joint_index,
            0,
            0,
            0,
            opts.joint_index,
            0,
            0,
            0,
            opts.joint_index,
            0,
            0,
            0,
        ];
        let (off, len) = push_u16(&mut bin, &joints);
        let j_v = add_view(off, len, &mut views);
        accessors
            .push(json!({"bufferView": j_v, "componentType": 5123, "count": 3, "type": "VEC4"}));
        let mut w = Vec::new();
        for _ in 0..3 {
            w.extend_from_slice(&opts.weights);
        }
        let (off, len) = push_f32(&mut bin, &w);
        let w_v = add_view(off, len, &mut views);
        accessors
            .push(json!({"bufferView": w_v, "componentType": 5126, "count": 3, "type": "VEC4"}));
        let ibm = {
            let mut m = Vec::new();
            for t in [opts.hips_t, [0.0, 0.2, 0.0]] {
                m.extend_from_slice(&[
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -t[0], -t[1],
                    -t[2], 1.0,
                ]);
            }
            m
        };
        let (off, len) = push_f32(&mut bin, &ibm);
        let ibm_v = add_view(off, len, &mut views);
        accessors
            .push(json!({"bufferView": ibm_v, "componentType": 5126, "count": 2, "type": "MAT4"}));
        let (off, len) = push_f32(&mut bin, &[0.0, opts.duration]);
        let t_v = add_view(off, len, &mut views);
        accessors
            .push(json!({"bufferView": t_v, "componentType": 5126, "count": 2, "type": "SCALAR"}));
        let times_acc = accessors.len() - 1;
        let (off, len) = push_f32(
            &mut bin,
            &[
                opts.hips_t[0],
                opts.hips_t[1],
                opts.hips_t[2],
                opts.loop_end[0],
                opts.loop_end[1],
                opts.loop_end[2],
            ],
        );
        let o_v = add_view(off, len, &mut views);
        accessors
            .push(json!({"bufferView": o_v, "componentType": 5126, "count": 2, "type": "VEC3"}));
        let out_acc = accessors.len() - 1;

        let mut images = Vec::new();
        let mut textures = Vec::new();
        if let Some(fill) = opts.image {
            while bin.len() % 4 != 0 {
                bin.push(0);
            }
            let off = bin.len();
            bin.extend(std::iter::repeat_n(fill, 64));
            let v = add_view(off, 64, &mut views);
            images.push(json!({"bufferView": v, "mimeType": "image/png"}));
            textures.push(json!({"source": 0}));
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }

        let (hips, spine, mesh) = if opts.node_order_mesh_first {
            (2usize, 1usize, 0usize)
        } else {
            (0usize, 1usize, 2usize)
        };
        let mut nodes = vec![Value::Null; 3];
        if opts.node_order_mesh_first {
            nodes[mesh] = json!({"name": "Body", "mesh": 0, "skin": 0});
            nodes[spine] = json!({"name": "mixamorig:Spine", "translation": [0.0, 0.2, 0.0]});
            nodes[hips] = json!({
                "name": "mixamorig:Hips",
                "translation": opts.hips_t,
                "children": [spine]
            });
        } else {
            nodes[hips] = json!({
                "name": "mixamorig:Hips",
                "translation": opts.hips_t,
                "children": [spine]
            });
            nodes[spine] = json!({"name": "mixamorig:Spine", "translation": [0.0, 0.2, 0.0]});
            nodes[mesh] = json!({"name": "Body", "mesh": 0, "skin": 0});
        }
        if opts.spine_parent_mesh {
            nodes[hips] = json!({
                "name": "mixamorig:Hips",
                "translation": opts.hips_t
            });
            nodes[mesh] = json!({"name": "Body", "mesh": 0, "skin": 0, "children": [spine]});
        }

        let mut animations = vec![json!({
            "name": opts.clip,
            "samplers": [{"input": times_acc, "output": out_acc, "interpolation": "LINEAR"}],
            "channels": [{"sampler": 0, "target": {"node": hips, "path": "translation"}}]
        })];
        if opts.extra_clip {
            animations.push(json!({
                "name": "Extra",
                "samplers": [{"input": times_acc, "output": out_acc, "interpolation": "LINEAR"}],
                "channels": [{"sampler": 0, "target": {"node": hips, "path": "translation"}}]
            }));
        }

        let mut buffer = json!({"byteLength": bin.len()});
        if let Some(uri) = opts.uri {
            buffer = json!({"byteLength": bin.len(), "uri": uri});
        }
        let mut doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": if opts.node_order_mesh_first { json!([mesh, hips]) } else { json!([hips, mesh]) }}],
            "nodes": nodes,
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "JOINTS_0": 1, "WEIGHTS_0": 2}}]}],
            "skins": [{"joints": [hips, spine], "inverseBindMatrices": 3, "skeleton": hips}],
            "animations": animations,
            "accessors": accessors,
            "bufferViews": views,
            "buffers": [buffer]
        });
        if !images.is_empty() {
            doc.as_object_mut()
                .unwrap()
                .insert("images".into(), json!(images));
            doc.as_object_mut()
                .unwrap()
                .insert("textures".into(), json!(textures));
        }
        write_glb(&doc, &bin).unwrap()
    }

    #[test]
    fn inspect_reports_joints_clips_and_clean_weights() {
        let bytes = rig_glb(RigOpts::default());
        let report = inspect(&bytes).unwrap();
        assert_eq!(
            report["joints"],
            json!(["mixamorig:Hips", "mixamorig:Spine"])
        );
        assert_eq!(report["clips"][0]["name"], json!("Idle"));
        assert!((report["clips"][0]["duration"].as_f64().unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(report["weightIssues"], json!([]));
        assert_eq!(report["invalidIndices"], json!([]));
        assert_eq!(report["loopSeams"], json!([]));
    }

    #[test]
    fn inspect_reports_weight_joint_and_seam_issues() {
        let bytes = rig_glb(RigOpts {
            weights: [0.25, 0.0, 0.0, 0.0],
            joint_index: 9,
            loop_end: [0.0, 1.4, 0.0],
            ..RigOpts::default()
        });
        let report = inspect(&bytes).unwrap();
        assert!(report["weightIssues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["reason"] == json!("sum")));
        assert!(report["invalidIndices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == json!("joint") && i["index"] == json!(9)));
        assert!(report["loopSeams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["path"] == json!("translation") && s["deviation"].as_f64().unwrap() > 0.3));
    }

    #[test]
    fn combine_preserves_existing_and_renames_by_node_name() {
        let base = rig_glb(RigOpts {
            image: Some(0xAB),
            ..RigOpts::default()
        });
        let walk = rig_glb(RigOpts {
            clip: "mixamo.com",
            duration: 0.5,
            image: Some(0xCD),
            node_order_mesh_first: true,
            loop_end: [0.0, 1.0, 0.0],
            ..RigOpts::default()
        });
        let out = combine(&base, &[("Walk".into(), walk)]).unwrap();
        let report = inspect(&out).unwrap();
        assert_eq!(report["clips"].as_array().unwrap().len(), 2);
        assert_eq!(report["clips"][0]["name"], json!("Idle"));
        assert_eq!(report["clips"][1]["name"], json!("Walk"));
        assert!((report["clips"][1]["duration"].as_f64().unwrap() - 0.5).abs() < 1e-6);

        let parsed = parse_glb(&out).unwrap();
        assert_eq!(
            parsed.doc["images"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0),
            1
        );
        assert!(parsed.bin.contains(&0xAB));
        assert!(!parsed.bin.windows(64).any(|w| w.iter().all(|b| *b == 0xCD)));
        let anim = &parsed.doc["animations"][1];
        let node = anim["channels"][0]["target"]["node"].as_u64().unwrap() as usize;
        assert_eq!(parsed.doc["nodes"][node]["name"], json!("mixamorig:Hips"));
    }

    #[test]
    fn combine_rejects_rest_hierarchy_uri_and_invalid() {
        let base = rig_glb(RigOpts::default());
        let rest = rig_glb(RigOpts {
            hips_t: [0.0, 2.0, 0.0],
            loop_end: [0.0, 2.0, 0.0],
            ..RigOpts::default()
        });
        let err = combine(&base, &[("Walk".into(), rest)])
            .unwrap_err()
            .to_string();
        assert!(err.contains("rest"), "{err}");

        let hier = rig_glb(RigOpts {
            spine_parent_mesh: true,
            ..RigOpts::default()
        });
        let err = combine(&base, &[("Walk".into(), hier)])
            .unwrap_err()
            .to_string();
        assert!(err.contains("hierarchy"), "{err}");

        let uri = rig_glb(RigOpts {
            uri: Some("clip.bin"),
            ..RigOpts::default()
        });
        let err = combine(&base, &[("Walk".into(), uri)])
            .unwrap_err()
            .to_string();
        assert!(err.contains("URI"), "{err}");

        assert!(combine(&base, &[("Walk".into(), b"nope".to_vec())]).is_err());
        let two = rig_glb(RigOpts {
            extra_clip: true,
            ..RigOpts::default()
        });
        let err = combine(&base, &[("Walk".into(), two)])
            .unwrap_err()
            .to_string();
        assert!(err.contains("single animation"), "{err}");
    }
}

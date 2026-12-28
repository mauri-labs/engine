//! GLB / self-contained glTF asset import (M7 port of `tools/assets.mjs` pack + import).
//!
//! Packs project-relative `.glb` / `.gltf` sources (external buffers and images under the
//! source directory) into one portable GLB, writes `assets/*.glb` plus `.engine-imports`
//! receipt fingerprints via [`crate::transaction::commit`]. Sculta and Blender are opt-in external converters.
//!
//! Caller holds [`Project::lock`] and clears any pending journal.

use crate::common::{pretty, sha, source_path};
use crate::project::Project;
use crate::transaction::{self, Change};
use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;

const JSON_CHUNK: u32 = 0x4e4f534a;
const BIN_CHUNK: u32 = 0x004e4942;
const NAME_CHARS: &str = "Asset name must use letters, digits, - or _";
const ID_CHARS: &str = "Import id must use letters, digits, - or _";

/// Import a project-relative `.glb` / `.gltf`. Args: `{path, name?, asset?, importId?}`.
pub fn run(p: &Project, args: &Value) -> Result<Value> {
    let obj = args
        .as_object()
        .ok_or_else(|| anyhow!("Expected arguments object"))?;

    let preview = obj
        .get("preview")
        .map(|v| v.as_bool().context("Expected boolean preview"))
        .transpose()?
        .unwrap_or(false);
    let lod = obj
        .get("lod")
        .map(|v| {
            v.as_f64()
                .filter(|n| *n > 0. && *n < 1.)
                .context("Expected LOD ratio between zero and one")
        })
        .transpose()?;
    let path = obj
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Expected path"))?;
    source_path(path)?;
    let _ = p.resolve(path)?;

    let ext = extension_of(path);
    if preview && ext != "sculta" {
        bail!("Model preview requires a .sculta recipe");
    }
    if !matches!(ext.as_str(), "glb" | "gltf" | "sculta" | "blend") {
        bail!("Supported asset sources: .glb .gltf .sculta .blend");
    }

    let name = match obj.get("name").and_then(Value::as_str) {
        Some(n) => {
            require_token(n, NAME_CHARS)?;
            n.to_string()
        }
        None => {
            let stem = file_stem(path)?;
            require_token(&stem, NAME_CHARS)?;
            stem
        }
    };
    let id = match obj.get("importId").and_then(Value::as_str) {
        Some(v) => {
            require_token(v, ID_CHARS)?;
            v.to_string()
        }
        None => name.clone(),
    };
    require_token(&id, ID_CHARS)?;

    let receipt_rel = format!(".engine-imports/{id}.json");
    let previous = load_import_receipt(p, &receipt_rel)?;

    let asset_rel = if let Some(asset) = obj.get("asset").and_then(Value::as_str) {
        require_receipt_asset(asset)?
    } else if let Some(prev) = previous.as_ref() {
        require_receipt_asset(
            prev.get("asset")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Malformed import receipt"))?,
        )?
    } else {
        let dest = format!("assets/{name}.glb");
        source_path(&dest)?;
        dest
    };
    source_path(&asset_rel)?;
    assert_asset_unclaimed(p, &asset_rel, &id)?;

    if asset_rel == path {
        bail!("Import from a source file outside the generated destination");
    }

    let mut generator = None;
    let mut preview_png = None;
    let (packed, dependencies) = if matches!(ext.as_str(), "sculta" | "blend") {
        let conversion = crate::converter::convert(p, path, ext == "sculta", preview)?;
        generator = conversion.generator;
        preview_png = conversion.preview;
        (conversion.model, conversion.dependencies)
    } else {
        pack_model(p, path)?
    };
    gltf::Gltf::from_slice(&packed).map_err(|e| anyhow!("Invalid packed GLB: {e}"))?;
    let metrics_after = info(&packed)?;
    check_bindings(p, &asset_rel, &metrics_after["clipNames"])?;
    let asset_sha = sha(&packed);
    let bytes_len = packed.len() as u64;

    let settings = match obj.get("settings") {
        Some(v) if !v.is_null() => Some(v.clone()),
        _ => previous
            .as_ref()
            .and_then(|prev| prev.get("settings").cloned())
            .filter(|v| !v.is_null()),
    };

    let mut result = json!({
        "asset": asset_rel,
        "bytes": bytes_len,
        "sha256": asset_sha,
        "metrics": {
            "before": metrics_after.clone(),
            "after": metrics_after,
        },
    });
    if let Some(g) = generator {
        result["generator"] = g;
    }
    if let Some(settings) = &settings {
        result
            .as_object_mut()
            .unwrap()
            .insert("settings".into(), settings.clone());
    }

    let mut changes = vec![];
    if let Some(ratio) = lod {
        let low_path = match previous.as_ref().and_then(|v| v["lodAsset"].as_str()) {
            Some(path) => require_receipt_asset(path)?,
            None => format!("{}.lod1.glb", &asset_rel[..asset_rel.len() - 4]),
        };
        if low_path == asset_rel || low_path == path {
            bail!("Overlapping source and LOD paths");
        }
        assert_asset_unclaimed(p, &low_path, &id)?;
        let before = snap(p, &low_path)?;
        if let Some(existing) = &before {
            if previous.as_ref().and_then(|v| v["lodSha256"].as_str())
                != Some(sha(existing).as_str())
            {
                bail!("LOD file exists or changed externally: {low_path}");
            }
        }
        let low = crate::lod::simplify(&packed, ratio)?;
        gltf::Gltf::from_slice(&low).context("Invalid simplified GLB")?;
        result["metrics"]["lod"] = info(&low)?;
        result["metrics"]["lod"]["targetRatio"] = json!(ratio);
        result["lod"] = json!(ratio);
        result["lodAsset"] = json!(low_path);
        result["lodSha256"] = json!(sha(&low));
        if before.as_ref() != Some(&low) {
            changes.push(Change {
                path: low_path,
                before,
                after: Some(low),
            });
        }
    }
    let mut receipt = Map::new();
    receipt.insert("version".into(), json!(1));
    receipt.insert("id".into(), json!(id));
    if let Some(settings) = settings {
        receipt.insert("settings".into(), settings);
    }
    for (k, v) in result.as_object().unwrap() {
        if k == "settings" {
            continue;
        }
        receipt.insert(k.clone(), v.clone());
    }
    receipt.insert("source".into(), json!(path));
    receipt.insert(
        "dependencies".into(),
        Value::Array(
            dependencies
                .iter()
                .map(|(dep_path, dep_sha)| {
                    json!({
                        "path": dep_path,
                        "sha256": dep_sha,
                    })
                })
                .collect(),
        ),
    );
    let receipt_value = Value::Object(receipt);
    let receipt_after = pretty(&receipt_value)?;

    let main_before = snap(p, &asset_rel)?;
    if main_before
        .as_ref()
        .map(|b| sha(b) != asset_sha)
        .unwrap_or(true)
    {
        changes.push(Change {
            path: asset_rel.clone(),
            before: main_before.clone(),
            after: Some(packed),
        });
    }

    if let Some(prev) = previous.as_ref().filter(|_| lod.is_none()) {
        if let Some(old_lod) = prev.get("lodAsset").and_then(Value::as_str) {
            let old_lod = require_receipt_asset(old_lod)?;
            let lod_before = snap(p, &old_lod)?;
            if let Some(ref before) = lod_before {
                let matches = prev
                    .get("lodSha256")
                    .and_then(Value::as_str)
                    .map(|h| sha(before) == h)
                    .unwrap_or(false);
                if matches && old_lod != path && old_lod != asset_rel {
                    changes.push(Change {
                        path: old_lod,
                        before: lod_before,
                        after: None,
                    });
                }
            }
        }
    }

    let receipt_before = snap(p, &receipt_rel)?;
    if receipt_before
        .as_ref()
        .map(|b| b.as_slice() != receipt_after.as_slice())
        .unwrap_or(true)
    {
        changes.push(Change {
            path: receipt_rel,
            before: receipt_before,
            after: Some(receipt_after),
        });
    }

    if !changes.is_empty() {
        transaction::commit(p, &changes)?;
    }

    if let Some(data) = preview_png {
        return Ok(
            json!({"content":[{"type":"text","text":result.to_string()},{"type":"image","mimeType":"image/png","data":B64.encode(data)}]}),
        );
    }
    Ok(result)
}

/// Validate the actual composed scene, including clips overridden by prefab instances.
fn check_bindings(p: &Project, asset: &str, clips: &Value) -> Result<()> {
    let available = clips.as_array().context("Expected clip names")?;
    for path in crate::author3::list_documents(p, std::iter::empty())? {
        let scene = crate::scene3::compile(p, &path)?;
        for e in scene["entities"].as_array().into_iter().flatten() {
            let mut used = false;
            for rel in [e["asset"].as_str(), e["lod"]["asset"].as_str()]
                .into_iter()
                .flatten()
            {
                if crate::scene3::source_from(&path, rel)? == asset {
                    used = true;
                    break;
                }
            }
            if !used {
                continue;
            }
            let states = e["animator"]["states"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
                .filter_map(|s| s["clip"].as_str());
            for clip in e["animation"]
                .as_str()
                .into_iter()
                .chain(states)
                .filter(|s| !s.trim().is_empty())
            {
                if !available.iter().any(|v| v == clip) {
                    bail!("{path} {}: missing clip {clip} in {asset}", e["id"]);
                }
            }
        }
    }
    Ok(())
}

/// Cost / name metadata for an embedded GLB (port of `modelInfo` in `cook.mjs`).
pub fn info(bytes: &[u8]) -> Result<Value> {
    let json = glb_json_chunk(bytes)?;
    if json
        .get("extensionsRequired")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|ext| ext.as_str() != Some("KHR_materials_unlit"))
    {
        let joined = json
            .get("extensionsRequired")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        bail!("Unsupported required GLB extension: {joined}");
    }

    let mut warnings = HashSet::new();
    if let Some(used) = json.get("extensionsUsed").and_then(Value::as_array) {
        for ext in used {
            if let Some(name) = ext.as_str() {
                if name != "KHR_materials_unlit" {
                    warnings.insert(format!("Renderer uses core fallback for {name}"));
                }
            }
        }
    }

    let accessors = json.get("accessors").and_then(Value::as_array);
    let mut geometry_bytes: u64 = 0;
    let mut vertices: u64 = 0;
    let mut indices_total: u64 = 0;
    let mut primitives: u64 = 0;

    if let Some(meshes) = json.get("meshes").and_then(Value::as_array) {
        for mesh in meshes {
            let prims = mesh
                .get("primitives")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("Expected mesh primitives"))?;
            for p in prims {
                let mode = p.get("mode").and_then(Value::as_u64).unwrap_or(4);
                if mode != 4 {
                    bail!("Only triangle primitives are supported");
                }
                if p.pointer("/extensions/KHR_draco_mesh_compression")
                    .is_some()
                {
                    bail!("Decode Draco meshes before import");
                }
                if p.get("targets")
                    .and_then(Value::as_array)
                    .map(|t| !t.is_empty())
                    .unwrap_or(false)
                {
                    bail!("Morph targets are not supported");
                }
                let attrs = p
                    .get("attributes")
                    .and_then(Value::as_object)
                    .ok_or_else(|| anyhow!("Expected primitive attributes"))?;
                if attrs.contains_key("JOINTS_1") || attrs.contains_key("WEIGHTS_1") {
                    bail!("Only four skin weights are supported");
                }
                let position_index = attrs
                    .get("POSITION")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("A mesh requires float POSITION/VEC3"))?
                    as usize;
                let position = accessors
                    .and_then(|a| a.get(position_index))
                    .ok_or_else(|| anyhow!("A mesh requires float POSITION/VEC3"))?;
                if position.get("type").and_then(Value::as_str) != Some("VEC3")
                    || position.get("componentType").and_then(Value::as_u64) != Some(5126)
                {
                    bail!("A mesh requires float POSITION/VEC3");
                }
                let position_count = position
                    .get("count")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("A mesh requires float POSITION/VEC3"))?;
                for attr in attrs.values() {
                    let idx = attr
                        .as_u64()
                        .ok_or_else(|| anyhow!("Vertex attribute length mismatch"))?
                        as usize;
                    let count = accessors
                        .and_then(|a| a.get(idx))
                        .and_then(|a| a.get("count"))
                        .and_then(Value::as_u64)
                        .ok_or_else(|| anyhow!("Vertex attribute length mismatch"))?;
                    if count != position_count {
                        bail!("Vertex attribute length mismatch");
                    }
                }
                let idx_acc = if let Some(i) = p.get("indices").and_then(Value::as_u64) {
                    accessors
                        .and_then(|a| a.get(i as usize))
                        .ok_or_else(|| anyhow!("Invalid triangle index count"))?
                } else {
                    position
                };
                let idx_count = idx_acc
                    .get("count")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("Invalid triangle index count"))?;
                if idx_count % 3 != 0 {
                    bail!("Invalid triangle index count");
                }
                let max_index = idx_acc
                    .get("max")
                    .and_then(Value::as_array)
                    .and_then(|m| m.first())
                    .and_then(Value::as_f64)
                    .map(|n| n as u64)
                    .unwrap_or(position_count.saturating_sub(1));
                let index_stride: u64 = if max_index <= 65535 { 2 } else { 4 };
                geometry_bytes = geometry_bytes
                    .saturating_add(position_count.saturating_mul(72))
                    .saturating_add(idx_count.saturating_mul(index_stride));
                vertices = vertices.saturating_add(position_count);
                indices_total = indices_total.saturating_add(idx_count);
                primitives += 1;
            }
        }
    }

    if json
        .get("bufferViews")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|v| {
            v.pointer("/extensions/EXT_meshopt_compression").is_some()
                || v.pointer("/extensions/KHR_meshopt_compression").is_some()
        })
    {
        bail!("Decode compressed mesh buffers before import");
    }

    if let Some(skins) = json.get("skins").and_then(Value::as_array) {
        for skin in skins {
            let joints = skin
                .get("joints")
                .and_then(Value::as_array)
                .map(|j| j.len())
                .unwrap_or(0);
            if joints > 64 {
                bail!("Skin exceeds 64 joints");
            }
        }
    }

    if let Some(images) = json.get("images").and_then(Value::as_array) {
        for image in images {
            let mime = image.get("mimeType").and_then(Value::as_str).unwrap_or("");
            if mime != "image/png" && mime != "image/jpeg" {
                bail!("Use embedded PNG or JPEG textures");
            }
        }
    }

    if let Some(materials) = json.get("materials").and_then(Value::as_array) {
        for mat in materials {
            for key in ["normalTexture", "emissiveTexture", "occlusionTexture"] {
                if (key == "emissiveTexture" || key == "occlusionTexture") && mat.get(key).is_some()
                {
                    warnings.insert("Emissive and occlusion maps are unused".into());
                }
            }
            let maps = [
                mat.get("normalTexture"),
                mat.pointer("/pbrMetallicRoughness/baseColorTexture"),
                mat.pointer("/pbrMetallicRoughness/metallicRoughnessTexture"),
            ];
            for m in maps.into_iter().flatten() {
                let tex_coord = m.get("texCoord").and_then(Value::as_u64).unwrap_or(0);
                if tex_coord != 0 {
                    bail!("Only TEXCOORD_0 is supported for material maps");
                }
            }
        }
    }

    if json
        .get("samplers")
        .and_then(Value::as_array)
        .map(|s| !s.is_empty())
        .unwrap_or(false)
    {
        warnings.insert("Renderer uses its built-in texture sampler".into());
    }

    let clip_names: Vec<Value> = json
        .get("animations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|clip| json!(clip.get("name").and_then(Value::as_str).unwrap_or("")))
        .collect();
    let clips = clip_names.len();
    let skins = json
        .get("skins")
        .and_then(Value::as_array)
        .map(|s| s.len())
        .unwrap_or(0);
    let textures = json
        .get("textures")
        .and_then(Value::as_array)
        .map(|t| t.len())
        .unwrap_or(0);
    let has_blend = json
        .get("materials")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|m| m.get("alphaMode").and_then(Value::as_str) == Some("BLEND"));

    let mut warning_list: Vec<String> = warnings.into_iter().collect();
    warning_list.sort();

    Ok(json!({
        "fileBytes": bytes.len(),
        "vertices": vertices,
        "indices": indices_total,
        "triangles": indices_total / 3,
        "primitives": primitives,
        "geometryUploadEstimateBytes": geometry_bytes,
        "skins": skins,
        "clips": clips,
        "clipNames": clip_names,
        "textures": textures,
        "warnings": warning_list,
        "hasBlend": has_blend,
    }))
}

type PackedModel = (Vec<u8>, Vec<(String, String)>);
fn pack_model(p: &Project, source_rel: &str) -> Result<PackedModel> {
    let source = p.read(source_rel)?;
    let mut deps = Vec::new();
    dep_add(&mut deps, source_rel, &source);

    let base_dir = parent_rel(source_rel);
    let ext = extension_of(source_rel);

    let (mut doc, embedded_bin) = if ext == "glb" {
        parse_glb(&source)?
    } else {
        let doc: Value = serde_json::from_slice(&source).context("Expected glTF JSON")?;
        (doc, None)
    };

    if doc.pointer("/asset/version").and_then(Value::as_str) != Some("2.0") {
        bail!("Expected glTF 2.0");
    }

    let mut blob = Vec::new();
    let mut offsets = Vec::new();

    let buffers = doc.get("buffers").cloned().unwrap_or(Value::Array(vec![]));
    let buffer_list = buffers
        .as_array()
        .ok_or_else(|| anyhow!("Invalid glTF buffer"))?;

    for (i, b) in buffer_list.iter().enumerate() {
        let byte_length = b
            .get("byteLength")
            .and_then(Value::as_u64)
            .filter(|&n| n <= usize::MAX as u64)
            .ok_or_else(|| anyhow!("Invalid glTF buffer"))? as usize;
        let bytes = match b.get("uri").and_then(Value::as_str) {
            None if i == 0 => embedded_bin
                .as_ref()
                .cloned()
                .ok_or_else(|| anyhow!("Invalid glTF buffer"))?,
            Some(uri) => fetch_resource(p, &base_dir, uri, &mut deps)?,
            None => bail!("Invalid glTF buffer"),
        };
        if bytes.len() < byte_length {
            bail!("Invalid glTF buffer");
        }
        offsets.push(append(&mut blob, &bytes[..byte_length]));
    }

    if let Some(views) = doc.get_mut("bufferViews").and_then(Value::as_array_mut) {
        let buffer_lens: Vec<usize> = buffer_list
            .iter()
            .map(|b| {
                b.get("byteLength")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(0)
            })
            .collect();
        for v in views {
            let buffer_index =
                v.get("buffer")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("Invalid glTF bufferView"))? as usize;
            if buffer_index >= buffer_lens.len() {
                bail!("Invalid glTF bufferView");
            }
            let off = v.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let len = v
                .get("byteLength")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("Invalid glTF bufferView"))? as usize;
            if off
                .checked_add(len)
                .map(|end| end > buffer_lens[buffer_index])
                .unwrap_or(true)
            {
                bail!("Invalid glTF bufferView");
            }
            let new_off = offsets[buffer_index]
                .checked_add(off)
                .ok_or_else(|| anyhow!("Invalid glTF bufferView"))?;
            if let Some(obj) = v.as_object_mut() {
                obj.insert("byteOffset".into(), json!(new_off));
                obj.insert("buffer".into(), json!(0));
            }
        }
    }

    let image_count = doc
        .get("images")
        .and_then(Value::as_array)
        .map(|a| a.len())
        .unwrap_or(0);
    for i in 0..image_count {
        let uri = match doc["images"][i].get("uri").and_then(Value::as_str) {
            Some(u) => u.to_string(),
            None => continue,
        };
        let existing_mime = doc["images"][i]
            .get("mimeType")
            .and_then(Value::as_str)
            .map(|s| s.to_string());
        let bytes = fetch_resource(p, &base_dir, &uri, &mut deps)?;
        let mime = existing_mime
            .or_else(|| data_uri_mime(&uri))
            .or_else(|| image_mime_from_uri(&uri))
            .ok_or_else(|| anyhow!("Unknown image format: {uri}"))?;
        let byte_offset = append(&mut blob, &bytes);
        let views = doc
            .as_object_mut()
            .unwrap()
            .entry("bufferViews")
            .or_insert_with(|| Value::Array(vec![]));
        let views_arr = views
            .as_array_mut()
            .ok_or_else(|| anyhow!("Invalid glTF bufferView"))?;
        let view_index = views_arr.len();
        views_arr.push(json!({
            "buffer": 0,
            "byteOffset": byte_offset,
            "byteLength": bytes.len(),
        }));
        let img = doc
            .get_mut("images")
            .and_then(Value::as_array_mut)
            .and_then(|a| a.get_mut(i))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| anyhow!("Invalid glTF image"))?;
        img.insert("bufferView".into(), json!(view_index));
        img.insert("mimeType".into(), json!(mime));
        img.remove("uri");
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
        bail!("Meshopt-compressed GLB import is not supported");
    }

    let size = blob.len();
    if size > 0 {
        if let Some(obj) = doc.as_object_mut() {
            obj.insert("buffers".into(), json!([{ "byteLength": size }]));
        }
    } else if let Some(obj) = doc.as_object_mut() {
        obj.remove("buffers");
    }

    let out = write_glb(&doc, &blob)?;
    Ok((out, deps))
}

pub(crate) fn write_glb(doc: &Value, bin: &[u8]) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(doc).context("serialize glTF JSON")?;
    let json_size = padded(json.len());
    let size = padded(bin.len());
    let total = 20 + json_size + if size > 0 { 8 + size } else { 0 };
    if total > u32::MAX as usize {
        bail!("GLB too large");
    }
    let mut out = vec![0u8; total];
    out[0..4].copy_from_slice(b"glTF");
    out[4..8].copy_from_slice(&2u32.to_le_bytes());
    out[8..12].copy_from_slice(&(total as u32).to_le_bytes());
    out[12..16].copy_from_slice(&(json_size as u32).to_le_bytes());
    out[16..20].copy_from_slice(&JSON_CHUNK.to_le_bytes());
    for b in &mut out[20..20 + json_size] {
        *b = 0x20;
    }
    out[20..20 + json.len()].copy_from_slice(&json);
    if size > 0 {
        let at = 20 + json_size;
        out[at..at + 4].copy_from_slice(&(size as u32).to_le_bytes());
        out[at + 4..at + 8].copy_from_slice(&BIN_CHUNK.to_le_bytes());
        out[at + 8..at + 8 + bin.len()].copy_from_slice(bin);
    }
    Ok(out)
}

pub(crate) fn parse_glb(source: &[u8]) -> Result<(Value, Option<Vec<u8>>)> {
    if source.len() < 20
        || &source[0..4] != b"glTF"
        || u32_le(source, 4)? != 2
        || u32_le(source, 8)? as usize != source.len()
    {
        bail!("Invalid GLB header");
    }
    let mut doc = None;
    let mut binary = None;
    let mut at = 12usize;
    while at < source.len() {
        if at + 8 > source.len() {
            bail!("Truncated GLB");
        }
        let chunk_len = u32_le(source, at)? as usize;
        let chunk_type = u32_le(source, at + 4)?;
        let end = at
            .checked_add(8)
            .and_then(|n| n.checked_add(chunk_len))
            .ok_or_else(|| anyhow!("Invalid GLB chunk"))?;
        if end > source.len() || end % 4 != 0 {
            bail!("Invalid GLB chunk");
        }
        let data = &source[at + 8..end];
        if chunk_type == JSON_CHUNK {
            doc = Some(serde_json::from_slice(data).context("Invalid GLB JSON chunk")?);
        } else if chunk_type == BIN_CHUNK {
            binary = Some(data.to_vec());
        }
        at = end;
    }
    let doc = doc.ok_or_else(|| anyhow!("Invalid GLB header"))?;
    Ok((doc, binary))
}

fn glb_json_chunk(bytes: &[u8]) -> Result<Value> {
    if bytes.len() < 20
        || &bytes[0..4] != b"glTF"
        || u32_le(bytes, 4)? != 2
        || u32_le(bytes, 8)? as usize != bytes.len()
    {
        bail!("Invalid GLB");
    }
    let json_len = u32_le(bytes, 12)? as usize;
    let end = 20usize
        .checked_add(json_len)
        .ok_or_else(|| anyhow!("Invalid GLB"))?;
    if end > bytes.len() {
        bail!("Invalid GLB");
    }
    serde_json::from_slice(&bytes[20..end]).map_err(|_| anyhow!("Invalid GLB"))
}

fn fetch_resource(
    p: &Project,
    base_dir: &str,
    uri: &str,
    deps: &mut Vec<(String, String)>,
) -> Result<Vec<u8>> {
    if let Some(data) = parse_data_uri(uri)? {
        return Ok(data);
    }
    if looks_like_scheme_or_absolute(uri) {
        bail!("Only relative model dependencies are supported");
    }
    let rel = join_under_base(base_dir, uri)?;
    source_path(&rel)?;
    let bytes = p
        .read(&rel)
        .with_context(|| format!("read model dependency {rel}"))?;
    dep_add(deps, &rel, &bytes);
    Ok(bytes)
}

fn parse_data_uri(uri: &str) -> Result<Option<Vec<u8>>> {
    let Some(rest) = uri.strip_prefix("data:") else {
        return Ok(None);
    };
    let (meta, data) = rest
        .split_once(',')
        .ok_or_else(|| anyhow!("Invalid data URI"))?;
    if meta.ends_with(";base64") {
        let bytes = B64
            .decode(data.as_bytes())
            .map_err(|_| anyhow!("Invalid data URI"))?;
        Ok(Some(bytes))
    } else {
        Ok(Some(percent_decode_bytes(data)?))
    }
}

fn data_uri_mime(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, _) = rest.split_once(',')?;
    let mime = meta.split(';').next()?.trim();
    if mime.is_empty() {
        None
    } else {
        Some(mime.to_string())
    }
}

fn image_mime_from_uri(uri: &str) -> Option<String> {
    let path = uri.split(',').next().unwrap_or(uri);
    let ext = extension_of(path);
    match ext.as_str() {
        "png" => Some("image/png".into()),
        "jpg" | "jpeg" => Some("image/jpeg".into()),
        "webp" => Some("image/webp".into()),
        "ktx2" => Some("image/ktx2".into()),
        _ => None,
    }
}

fn looks_like_scheme_or_absolute(uri: &str) -> bool {
    if uri.starts_with('/') || uri.starts_with('\\') {
        return true;
    }
    let bytes = uri.as_bytes();
    if let Some(i) = bytes.iter().position(|&b| b == b':') {
        return bytes[..i].iter().all(|b| b.is_ascii_alphabetic());
    }
    false
}

fn join_under_base(base_dir: &str, uri: &str) -> Result<String> {
    let decoded = percent_decode(uri)?;
    if decoded.contains('\\') || decoded.contains('\0') || decoded.contains(':') {
        bail!("Only relative model dependencies are supported");
    }
    if decoded.starts_with('/') {
        bail!("Only relative model dependencies are supported");
    }
    let mut parts: Vec<String> = Vec::new();
    if !base_dir.is_empty() {
        for seg in base_dir.split('/') {
            if !seg.is_empty() {
                parts.push(seg.to_string());
            }
        }
    }
    let base_len = parts.len();
    for seg in decoded.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if parts.len() <= base_len {
                bail!("Model dependency leaves source directory");
            }
            parts.pop();
            continue;
        }
        parts.push(seg.to_string());
    }
    if parts.is_empty() {
        bail!("Missing resource path");
    }
    Ok(parts.join("/"))
}

fn percent_decode(s: &str) -> Result<String> {
    let bytes = percent_decode_bytes(s)?;
    String::from_utf8(bytes).map_err(|_| anyhow!("Invalid resource path"))
}

fn percent_decode_bytes(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let h = hex_nibble(bytes[i + 1])?;
                let l = hex_nibble(bytes[i + 2])?;
                out.push((h << 4) | l);
                i += 3;
            }
            b'+' => {
                out.push(b'+');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => bail!("Invalid data URI"),
    }
}

fn append(blob: &mut Vec<u8>, data: &[u8]) -> usize {
    let start = blob.len();
    blob.extend_from_slice(data);
    let pad = padded(data.len()) - data.len();
    blob.extend(std::iter::repeat_n(0u8, pad));
    start
}

fn padded(n: usize) -> usize {
    n.wrapping_add(3) & !3
}

fn u32_le(bytes: &[u8], at: usize) -> Result<u32> {
    let slice = bytes
        .get(at..at + 4)
        .ok_or_else(|| anyhow!("Truncated GLB"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn dep_add(deps: &mut Vec<(String, String)>, path: &str, bytes: &[u8]) {
    let digest = sha(bytes);
    if let Some((_, existing)) = deps.iter_mut().find(|(p, _)| p == path) {
        *existing = digest;
    } else {
        deps.push((path.to_string(), digest));
    }
}

fn snap(p: &Project, rel: &str) -> Result<Option<Vec<u8>>> {
    let abs = p.resolve(rel)?;
    if !abs.try_exists()? {
        return Ok(None);
    }
    Ok(Some(p.read(rel)?))
}

fn load_import_receipt(p: &Project, receipt_rel: &str) -> Result<Option<Value>> {
    let abs = p.resolve(receipt_rel)?;
    if !abs.try_exists()? {
        return Ok(None);
    }
    let bytes = p.read(receipt_rel)?;
    let doc: Value =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("Malformed import receipt"))?;
    if !doc.is_object() {
        bail!("Malformed import receipt");
    }
    Ok(Some(doc))
}

fn require_receipt_asset(asset: &str) -> Result<String> {
    if asset.is_empty() || asset.contains('\0') {
        bail!("Malformed import receipt asset path");
    }
    let path = asset.replace('\\', "/");
    if path.contains('\\')
        || path.contains(':')
        || path.contains('?')
        || path.contains('#')
        || path.contains('%')
        || path.starts_with('/')
        || std::path::Path::new(&path).is_absolute()
        || !path.to_ascii_lowercase().ends_with(".glb")
        || path == ".."
        || path.starts_with("../")
    {
        bail!("Unsafe import receipt asset path");
    }
    source_path(&path)?;
    Ok(path)
}

fn assert_asset_unclaimed(p: &Project, asset_rel: &str, id: &str) -> Result<()> {
    let folder = ".engine-imports";
    let abs = match p.resolve(folder) {
        Ok(a) if a.try_exists()? => a,
        _ => return Ok(()),
    };
    if !abs.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(&abs)
        .with_context(|| format!("read {folder}"))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("read {folder}"))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json") || name.starts_with('.') {
            continue;
        }
        let other_id = name.trim_end_matches(".json");
        if other_id == id {
            continue;
        }
        let rel = format!("{folder}/{name}");
        let bytes = match p.read(&rel) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let doc: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if !doc.is_object() {
            continue;
        }
        let Some(asset) = doc.get("asset").and_then(Value::as_str) else {
            continue;
        };
        let claimed = match require_receipt_asset(asset) {
            Ok(c) => c,
            Err(_) => continue,
        };
        if claimed.eq_ignore_ascii_case(asset_rel)
            || doc["lodAsset"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(asset_rel))
        {
            let owner = doc
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(other_id);
            bail!("Asset path claimed by import id {owner}");
        }
    }
    Ok(())
}

fn require_token(s: &str, err: &str) -> Result<()> {
    if s.is_empty()
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("{err}");
    }
    Ok(())
}

fn extension_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((_, ext)) => ext.to_ascii_lowercase(),
        None => String::new(),
    }
}

fn file_stem(path: &str) -> Result<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => bail!("{NAME_CHARS}"),
    };
    Ok(stem.to_string())
}

fn parent_rel(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((parent, _)) => parent.to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = Project::open(dir.path()).expect("open");
        (dir, project)
    }

    fn make_triangle_glb(anim_name: Option<&str>) -> Vec<u8> {
        // 3 vertices (VEC3 f32) + 3 indices (u16) + pad
        let mut bin = Vec::new();
        for v in [
            0.0f32, 0.0, 0.0, //
            1.0, 0.0, 0.0, //
            0.0, 1.0, 0.0,
        ] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        bin.extend_from_slice(&0u16.to_le_bytes());
        bin.extend_from_slice(&1u16.to_le_bytes());
        bin.extend_from_slice(&2u16.to_le_bytes());
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let mut doc = json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{
                "primitives": [{
                    "attributes": {"POSITION": 0},
                    "indices": 1,
                    "mode": 4
                }]
            }],
            "accessors": [
                {
                    "bufferView": 0,
                    "componentType": 5126,
                    "count": 3,
                    "type": "VEC3",
                    "max": [1.0, 1.0, 0.0],
                    "min": [0.0, 0.0, 0.0]
                },
                {
                    "bufferView": 1,
                    "componentType": 5123,
                    "count": 3,
                    "type": "SCALAR",
                    "max": [2],
                    "min": [0]
                }
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 6}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        if let Some(name) = anim_name {
            // Empty clip list is schema-valid and preserves the name through pack.
            doc.as_object_mut().unwrap().insert(
                "animations".into(),
                json!([{ "name": name, "channels": [], "samplers": [] }]),
            );
        }
        write_glb(&doc, &bin).expect("glb")
    }

    #[test]
    fn imports_gltf_with_external_buffer_and_image() {
        let (_dir, p) = temp_project();
        let _lock = p.lock().unwrap();
        let doc = json!({
            "asset": {"version": "2.0"},
            "buffers": [{"uri": "p.bin", "byteLength": 3}],
            "bufferViews": [{"buffer": 0, "byteLength": 3}],
            "images": [{"uri": "texture.png"}],
            "animations": [{"name": "Walk", "channels": [], "samplers": []}]
        });
        p.write("sources/model.gltf", &serde_json::to_vec(&doc).unwrap())
            .unwrap();
        p.write("sources/p.bin", &[1, 2, 3]).unwrap();
        p.write("sources/texture.png", &[137, 80, 78, 71]).unwrap();

        let out = run(
            &p,
            &json!({
                "path": "sources/model.gltf",
                "name": "model"
            }),
        )
        .unwrap();
        assert_eq!(out["asset"], json!("assets/model.glb"));
        let packed = p.read("assets/model.glb").unwrap();
        assert_eq!(out["sha256"], json!(sha(&packed)));
        let header = glb_json_chunk(&packed).unwrap();
        assert_eq!(header["images"][0]["bufferView"], json!(1));
        assert_eq!(header["images"][0]["mimeType"], json!("image/png"));
        assert_eq!(header["buffers"], json!([{ "byteLength": 8 }]));
        assert_eq!(header["animations"][0]["name"], json!("Walk"));
        let receipt: Value =
            serde_json::from_slice(&p.read(".engine-imports/model.json").unwrap()).unwrap();
        let deps = receipt["dependencies"].as_array().unwrap();
        assert!(deps.iter().any(|d| d["path"] == "sources/model.gltf"));
        assert!(deps.iter().any(|d| d["path"] == "sources/p.bin"));
        assert!(deps.iter().any(|d| d["path"] == "sources/texture.png"));
        let meta = info(&packed).unwrap();
        assert_eq!(meta["clips"], json!(1));
        assert_eq!(meta["clipNames"], json!(["Walk"]));
    }

    #[test]
    fn reimport_preserves_prefab_clips_and_receipt() -> Result<()> {
        let (_dir, p) = temp_project();
        let _guard = p.lock()?;
        let args = json!({"path":"sources/hero.glb"});
        p.write("sources/hero.glb", &make_triangle_glb(Some("Idle")))?;
        run(&p, &args)?;
        let before = p.read("assets/hero.glb")?;
        let receipt = p.read(".engine-imports/hero.json")?;
        p.write("prefabs/guard.json",br#"{"version":1,"fragment":true,"entities":[{"id":"guard","asset":"../assets/hero.glb","animator":{"states":{"waiting":{"clip":"Idle"}}}}]}"#)?;
        p.write("sources/hero.glb", &make_triangle_glb(Some("Walk")))?;
        let err = run(&p, &args).unwrap_err().to_string();
        assert!(err.contains("missing clip Idle"), "{err}");
        assert_eq!(p.read("assets/hero.glb")?, before);
        assert_eq!(p.read(".engine-imports/hero.json")?, receipt);
        Ok(())
    }

    #[test]
    fn imports_minimal_glb_and_reports_info() {
        let (_dir, p) = temp_project();
        let _lock = p.lock().unwrap();
        let glb = make_triangle_glb(Some("Idle"));
        p.write("sources/tri.glb", &glb).unwrap();
        let out = run(&p, &json!({ "path": "sources/tri.glb" })).unwrap();
        assert_eq!(out["asset"], json!("assets/tri.glb"));
        let packed = p.read("assets/tri.glb").unwrap();
        let meta = info(&packed).unwrap();
        assert_eq!(meta["triangles"], json!(1));
        assert_eq!(meta["primitives"], json!(1));
        assert_eq!(meta["clipNames"], json!(["Idle"]));
        assert_eq!(out["metrics"]["after"]["clipNames"], json!(["Idle"]));
    }

    #[test]
    fn rejects_bad_paths_and_reserved_sources() {
        let (_dir, p) = temp_project();
        let _lock = p.lock().unwrap();
        let glb = make_triangle_glb(None);
        p.write("sources/ok.glb", &glb).unwrap();

        let err = run(&p, &json!({ "path": ".engine-cache/x.glb" }))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("reserved") || err.contains("unsafe") || err.contains("Expected"),
            "{err}"
        );

        let err = run(
            &p,
            &json!({
                "path": "sources/ok.glb",
                "asset": "../escape.glb"
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("Unsafe") || err.contains("reserved") || err.contains("unsafe"),
            "{err}"
        );

        let err = run(&p, &json!({ "path": "sources/missing.fbx" }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("Supported asset sources"), "{err}");
    }

    #[test]
    fn info_rejects_invalid_glb() {
        let err = info(b"not-a-glb").unwrap_err().to_string();
        assert_eq!(err, "Invalid GLB");
    }
}

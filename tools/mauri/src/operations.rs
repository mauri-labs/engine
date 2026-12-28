//! The CLI translates flags to these same calls. Only registered operations run.
use crate::{build, edit, manifest::Manifest, project::Project, scaffold};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;

fn catalog() -> &'static [Value] {
    static CATALOG: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../catalog.json")).expect("validated catalog")
    })
}

pub fn tools() -> Value {
    Value::Array(catalog().iter().map(|entry|{
        let props=&entry[2];
        json!({"name":entry[0],"description":entry[1],"inputSchema":{"type":"object","properties":props,"required":entry.get(3).cloned().unwrap_or(json!([])),"additionalProperties":false}})
    }).collect())
}

fn check_call(name: &str, args: &Value) -> Result<()> {
    static TOOLS: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    let list = TOOLS.get_or_init(tools);
    let spec = &list
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .with_context(|| format!("unknown tool {name}"))?["inputSchema"];
    let obj = args.as_object().context("expected object arguments")?;
    if spec["properties"] == json!({}) {
        ensure!(obj.is_empty(), "{name} takes no arguments");
    }
    for key in spec["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        ensure!(obj.contains_key(key), "Missing argument {key} for {name}");
    }
    for (key, value) in obj {
        let schema = spec["properties"]
            .get(key)
            .with_context(|| format!("Unsupported argument {key} for {name}"))?;
        if let Some(choices) = schema["enum"].as_array() {
            ensure!(choices.contains(value), "Invalid {key} for {name}");
        }
        let valid = match schema["type"].as_str() {
            Some("string") => value.is_string(),
            Some("boolean") => value.is_boolean(),
            Some("array") => value.is_array(),
            Some("object") => value.is_object(),
            Some("integer") => value.is_i64() || value.is_u64(),
            Some("number") => value.is_number(),
            _ => true,
        };
        ensure!(valid, "Invalid type for {name}.{key}");
    }
    Ok(())
}

fn check_source(rel: &str) -> Result<()> {
    crate::common::source_path(rel)?;
    let suffix = rel.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    ensure!(
        matches!(
            rel,
            "Cargo.toml"
                | "scene.json"
                | "game.json"
                | "ui.json"
                | "districts.json"
                | "components.schema.json"
                | "resources.schema.json"
                | "project.2d.json"
        ) || rel.ends_with(".scene.json")
            || (rel.split_once('/').is_some_and(|(dir, _)| matches!(
                dir,
                "src" | "tests" | "sources" | "assets" | "scenes" | "prefabs"
            )) && matches!(
                suffix,
                "rs" | "json" | "wgsl" | "gltf" | "sculta" | "txt" | "md" | "ts" | "mjs" | "js"
            ))
            || matches!(rel, "main.ts" | "main.mjs"),
        "unsupported source path"
    );
    Ok(())
}

fn source_files(p: &Project, dir: &str, out: &mut Vec<String>) -> Result<()> {
    ensure!(dir.matches('/').count() < 64, "Source tree too deep");
    let folder = if dir.is_empty() {
        p.root().to_owned()
    } else {
        p.resolve(dir)?
    };
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let Some(file) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let rel = if dir.is_empty() {
            file.clone()
        } else {
            format!("{dir}/{file}")
        };
        if crate::common::source_path(&rel).is_err() {
            continue;
        }
        if kind.is_dir()
            && (!dir.is_empty()
                || matches!(
                    file.as_str(),
                    "src" | "tests" | "sources" | "assets" | "scenes" | "prefabs"
                ))
        {
            source_files(p, &rel, out)?;
        } else if kind.is_file() && check_source(&rel).is_ok() {
            ensure!(out.len() < 50_000, "Too many project files");
            out.push(rel);
        }
    }
    Ok(())
}

fn file(p: &Project, name: &str, args: &Value) -> Result<Value> {
    let rel = args["path"].as_str().context("missing path")?;
    check_source(rel)?;
    let suffix = rel.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    if name == "read_file" {
        return Ok(Value::String(String::from_utf8(p.read(rel)?)?));
    }
    let text = args["content"].as_str().context("expected text")?;
    if matches!(suffix, "json" | "gltf") {
        let doc: Value = serde_json::from_str(text)?;
        if rel.ends_with(".scene.json") {
            crate::scene::expand(&doc)?;
        }
        if rel == "project.2d.json" {
            serde_json::from_value::<Manifest>(doc)?.validate()?;
        }
    }
    let before = if p.resolve(rel)?.try_exists()? {
        Some(p.read(rel)?)
    } else {
        None
    };
    crate::transaction::commit(
        p,
        &[crate::transaction::Change {
            path: rel.into(),
            before,
            after: Some(text.as_bytes().to_vec()),
        }],
    )?;
    Ok(json!({"saved":rel,"revision":crate::common::sha(text.as_bytes())}))
}

#[derive(Default)]
pub struct Session {
    jobs: crate::jobs::Jobs,
    preview: Option<crate::preview::Preview>,
    browser: Option<crate::browser::Browser>,
}

pub fn build_game(p: &Project) -> Result<Value> {
    if p.resolve("project.2d.json")?.is_file() {
        dispatch(p, "project_2d", json!({"op":"build"}))
    } else {
        dispatch(p, "game_build", json!({}))
    }
}

/// Preview lifecycle is scoped to one MCP connection. Reuse the port after edits.
pub fn session(p: &Project, state: &mut Session, name: &str, args: Value) -> Result<Value> {
    check_call(name, &args)?;
    if name == "game_revision" {
        if let Some(browser) = &state.browser {
            return browser.revision(p);
        }
    }
    if matches!(name, "job_start" | "job_status" | "job_cancel") {
        return crate::jobs::call(p, &mut state.jobs, name, &args);
    }
    if matches!(
        name,
        "game_input"
            | "game_run"
            | "game_stop"
            | "game_step"
            | "game_scene"
            | "game_camera"
            | "game_district"
            | "game_inspect"
            | "game_capture"
    ) {
        return crate::browser::call(p, &mut state.browser, name, &args);
    }
    if name == "project_2d" && matches!(args["op"].as_str(), Some("run" | "snapshot")) {
        dispatch(p, "project_2d", json!({"op":"build"}))?;
        let initial = crate::browser::call(p, &mut state.browser, "game_run", &json!({}))?;
        let browser = state.browser.as_mut().context("Missing preview")?;
        return browser.project_2d(p, &args, initial);
    }
    let preview = &mut state.preview;
    if name == "project_2d" && matches!(args["op"].as_str(), Some("preview" | "stop_preview")) {
        ensure!(
            args.as_object().is_some_and(|o| o.len() == 1),
            "preview operation only takes op"
        );
        if args["op"] == "stop_preview" {
            return Ok(json!({"stopped":preview.take().is_some()}));
        }
        dispatch(p, name, json!({"op":"build"}))?;
        if preview.is_none() {
            *preview = Some(crate::preview::Preview::start(p, 0)?);
        }
        return Ok(json!({"url":preview.as_ref().unwrap().url}));
    }
    dispatch(p, name, args)
}

pub fn dispatch(p: &Project, name: &str, args: Value) -> Result<Value> {
    let object = args.as_object().context("expected object arguments")?;
    if name == "project_recover" {
        ensure!(object.is_empty(), "project_recover takes no arguments");
        let _lock = p.lock()?;
        return crate::transaction::recover(p);
    }
    if name == "game_route" {
        return crate::route::run(p, &args);
    }
    if name == "game_compare" {
        return crate::compare::run(p, &args);
    }
    if name == "asset_landmarks" {
        return crate::landmarks::run(&args);
    }
    if name == "frame_report" {
        return crate::reports::frame(p, &args);
    }
    if name == "lifetime_report" {
        return crate::reports::lifetime(p, &args);
    }
    if name == "game_revision" {
        return crate::rust_export::status(p);
    }
    if name == "game_test" {
        return crate::rust_wasm::test(p);
    }
    if name == "gameplay" {
        return crate::trusted::gameplay(&args);
    }
    if matches!(
        name,
        "game_2d"
            | "asset_kit"
            | "asset_pack_skinned"
            | "asset_pack_rigid"
            | "starter"
            | "ui_snapshot"
            | "building_layout"
            | "room_layout"
            | "scene_schema"
            | "scene_inspect"
            | "scene_apply"
            | "scene_batch"
            | "scene_undo"
            | "asset_import"
            | "sprite_atlas"
            | "tile_map"
            | "project_new"
            | "game_build"
            | "game_native_capture"
            | "asset_links"
            | "asset_links2d"
    ) {
        let _lock = p.lock()?;
        ensure!(
            !p.resolve(".engine-cache/file-transaction.journal")?
                .try_exists()?,
            "Pending file transaction. Run project_recover."
        );
        return match name {
            "scene_schema" | "scene_inspect" | "scene_apply" | "scene_batch" | "scene_undo" => {
                crate::author3::call(p, name, &args)
            }
            "game_2d" => crate::raw2::run(p, &args),
            "asset_kit" => crate::kit::run(p, &args),
            "asset_pack_skinned" | "asset_pack_rigid" => {
                crate::outfit::pack(p, &args, name == "asset_pack_skinned")
            }
            "starter" => crate::starter::run(p, &args),
            "ui_snapshot" => crate::ui_snapshot::run(p, &args),
            "building_layout" => crate::layout::building(&args),
            "room_layout" => crate::layout::room(&args),
            "asset_import" => crate::import::run(p, &args),
            "sprite_atlas" => crate::atlas::run(p, &args),
            "tile_map" => crate::tilemap::run(p, &args),
            "project_new" => crate::rust_new::run(p, &args),
            "game_build" => crate::rust_export::build(p, args["hybrid"].as_bool().unwrap_or(false)),
            "game_native_capture" => {
                use base64::{engine::general_purpose::STANDARD, Engine};
                let nonce = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos();
                let path = format!("captures/native-{nonce}.png");
                let report = crate::native::run(p, &json!({"capture":true,"out":path}))?;
                Ok(
                    json!({"content":[{"type":"text","text":report.to_string()},{"type":"image","mimeType":"image/png","data":STANDARD.encode(p.read(&path)?)}]}),
                )
            }
            _ => crate::links::links(p, &args, name == "asset_links2d"),
        };
    }
    if matches!(name, "read_file" | "write_file") {
        let _lock = (name == "write_file").then(|| p.lock()).transpose()?;
        return file(p, name, &args);
    }
    if name == "project_info" {
        ensure!(object.is_empty(), "project_info takes no arguments");
        let mut entries = Vec::new();
        for entry in fs::read_dir(p.root())? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid UTF-8 filename"))?;
            if !name.starts_with('.')
                && !matches!(name.as_str(), "target" | "node_modules" | "dist")
                && !entry.file_type()?.is_symlink()
            {
                entries.push(name);
            }
        }
        entries.sort();
        let mut files = Vec::new();
        source_files(p, "", &mut files)?;
        files.sort();
        let manifest = if entries.iter().any(|x| x == "project.2d.json") {
            Some(Manifest::load(p)?)
        } else {
            None
        };
        return Ok(
            json!({"root":p.root(),"entries":entries,"files":files,"project":manifest,"export":p.resolve("dist/index.html")?.is_file()}),
        );
    }
    ensure!(name == "project_2d", "unknown tool {name}");
    let op = args["op"].as_str().context("missing op")?;
    let fields: &[&str] = match op {
        "create" => &["id", "title", "language", "renderer", "width", "height"],
        "inspect" => &["scene", "node"],
        "registry" => &["action", "packages"],
        "batch" => &["edits", "dryRun"],
        "import" => &["textureFormat"],
        "apply" => &["scene", "changes", "expectedRevision", "dryRun"],
        "undo" => &["scene", "source", "expectedRevision"],
        "build" | "validate" => &[],
        _ => bail!("unsupported project_2d operation {op}"),
    };
    for key in object.keys() {
        ensure!(
            key == "op" || fields.contains(&key.as_str()),
            "unsupported argument {key} for {op}"
        );
    }
    if op == "create" {
        return scaffold::create(p, &args);
    }
    let _lock = matches!(
        op,
        "apply" | "undo" | "build" | "batch" | "import" | "registry"
    )
    .then(|| p.lock())
    .transpose()?;
    ensure!(
        !p.resolve(".engine-cache/file-transaction.journal")?
            .try_exists()?,
        "Pending file transaction. Recover the project with project_recover before continuing"
    );
    let manifest = Manifest::load(p)?;
    match op {
        "registry" => {
            crate::registry::run(p, &json!({"op":args["action"],"packages":args["packages"]}))
        }
        "batch" => crate::batch::run(p, &args),
        "import" => crate::content::run(p, &args),
        "inspect" | "apply" | "undo" => edit::edit(p, &manifest, &args),
        _ => build::prepare(p, &manifest, op == "build"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pending_batch_prevents_export_or_overwrite() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let p = Project::open(temp.path())?;
        dispatch(&p, "project_2d", json!({"op":"create"}))?;
        let file = ".engine-cache/file-transaction.journal";
        p.write(file, b"pending")?;
        for op in ["apply", "undo", "build"] {
            let err = dispatch(&p, "project_2d", json!({"op":op})).unwrap_err();
            assert!(err.to_string().contains("project_recover"));
        }
        assert_eq!(p.read(file)?, b"pending");
        assert!(!p.resolve("dist")?.exists());
        Ok(())
    }
}

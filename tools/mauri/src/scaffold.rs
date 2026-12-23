//! 2D project scaffolding (port of `create` in `tools/author2d.mjs`).

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::manifest::Manifest;
use crate::project::Project;

const MAIN_TEMPLATE: &str = include_str!("../templates/main.mjs.in");

struct SdkModule {
    name: &'static str,
    mjs: &'static str,
    dts: &'static str,
}

macro_rules! sdk_module {
    ($name:literal) => {
        SdkModule {
            name: $name,
            mjs: include_str!(concat!("../../../web/2d/", $name, ".mjs")),
            dts: include_str!(concat!("../../../web/2d/", $name, ".d.mts")),
        }
    };
}

const CORE_SDK: &[SdkModule] = &[
    sdk_module!("frame"),
    sdk_module!("scene"),
    sdk_module!("instance"),
];

const PAINT_SDK: SdkModule = sdk_module!("paint");
const GL_FRAME_SDK: SdkModule = sdk_module!("gl-frame");
const GPU_FRAME_SDK: SdkModule = sdk_module!("gpu-frame");

struct BackendSpec {
    backend: &'static str,
    sdk: &'static SdkModule,
}

/// Scaffold a new 2D project in an existing empty project directory.
pub fn create(project: &Project, args: &Value) -> Result<Value> {
    let empty_map = Map::new();
    let map = match args {
        Value::Null => &empty_map,
        Value::Object(map) => map,
        _ => bail!("create arguments must be a JSON object"),
    };

    let id = optional_str(map, "id", "harbor")?;
    let title = optional_str(map, "title", "Harbor")?;
    let width = optional_u32(map, "width", 320)?;
    let height = optional_u32(map, "height", 180)?;
    let renderer = optional_str(map, "renderer", "canvas")?;
    let language = optional_str(map, "language", "js")?;

    let is_ts = match language {
        "js" => false,
        "ts" => true,
        _ => bail!("Expected js or ts"),
    };
    let entry = if is_ts { "main.ts" } else { "main.mjs" };

    let manifest = Manifest {
        version: 1,
        id: id.to_owned(),
        title: title.to_owned(),
        width,
        height,
        renderer: renderer.to_owned(),
        entry: entry.to_owned(),
        start: "level".to_owned(),
        scenes: BTreeMap::from([("level".to_owned(), "level.scene.json".to_owned())]),
        assets: BTreeMap::new(),
    };
    let doc_value = serde_json::to_value(&manifest).context("serialize project.2d.json")?;
    manifest.validate()?;

    let spec = backend_spec(&manifest.renderer)?;
    ensure_empty_root(project.root(), false)?;
    let _lock = project.lock()?;
    ensure_empty_root(project.root(), true)?;

    let project_json = pretty_json_line(&manifest).context("format project.2d.json")?;
    let scene_json = pretty_json_line(&default_scene()).context("format level.scene.json")?;
    let entry_src = render_entry(spec.backend, spec.sdk.name, is_ts);

    project.write("project.2d.json", project_json.as_bytes())?;
    project.write("level.scene.json", scene_json.as_bytes())?;
    for module in CORE_SDK.iter().chain(std::iter::once(spec.sdk)) {
        write_sdk_module(project, module, is_ts)?;
    }
    project.write(&manifest.entry, entry_src.as_bytes())?;

    Ok(doc_value)
}

fn backend_spec(renderer: &str) -> Result<BackendSpec> {
    match renderer {
        "canvas" => Ok(BackendSpec {
            backend: "createPaint",
            sdk: &PAINT_SDK,
        }),
        "webgl2" => Ok(BackendSpec {
            backend: "createGLFrame",
            sdk: &GL_FRAME_SDK,
        }),
        "webgpu" => Ok(BackendSpec {
            backend: "createGPUFrame",
            sdk: &GPU_FRAME_SDK,
        }),
        _ => bail!("project.2d.json renderer must be canvas, webgl2, or webgpu"),
    }
}

fn default_scene() -> Value {
    serde_json::json!({
        "version":1,
        "prefabs":{"marker":{"width":16,"height":16,"components":{"sprite":{}}}},
        "nodes":[{"id":"beacon","prefab":"marker","x":32,"y":32,"tags":["goal"]}]
    })
}

fn render_entry(backend: &str, file: &str, is_ts: bool) -> String {
    render_entry_from(MAIN_TEMPLATE, backend, file, is_ts)
}

fn render_entry_from(template: &str, backend: &str, file: &str, is_ts: bool) -> String {
    let pages = if is_ts {
        "[atlas] as (HTMLCanvasElement|HTMLImageElement)[]"
    } else {
        "[atlas]"
    };
    // include_str! preserves the checkout's line endings on Windows.
    template
        .replace("\r\n", "\n")
        .replace("__BACKEND__", backend)
        .replace("__FILE__", file)
        .replace("__PAGES__", pages)
}

fn write_sdk_module(project: &Project, module: &SdkModule, include_types: bool) -> Result<()> {
    project.write(
        &format!("sdk/2d/{}.mjs", module.name),
        module.mjs.as_bytes(),
    )?;
    if include_types {
        project.write(
            &format!("sdk/2d/{}.d.mts", module.name),
            module.dts.as_bytes(),
        )?;
    }
    Ok(())
}

fn ensure_empty_root(root: &Path, locked: bool) -> Result<()> {
    for entry in fs::read_dir(root)? {
        if !locked || entry?.file_name() != ".engine-cache" {
            bail!("Create requires an empty project directory");
        }
    }
    Ok(())
}

fn pretty_json_line<T: Serialize>(value: &T) -> Result<String> {
    let mut out = serde_json::to_string_pretty(value)?;
    out.push('\n');
    Ok(out)
}

fn optional_str<'a>(map: &'a Map<String, Value>, key: &str, default: &'a str) -> Result<&'a str> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(s)) => Ok(s.as_str()),
        Some(_) => bail!("project.2d.json {key}: expected a string"),
    }
}

fn optional_u32(map: &Map<String, Value>, key: &str, default: u32) -> Result<u32> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| anyhow!("project.2d.json {key}: expected integer from 1 to 16384")),
        Some(_) => bail!("project.2d.json {key}: expected integer from 1 to 16384"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn open_empty() -> (tempfile::TempDir, Project) {
        let dir = tempdir().expect("tempdir");
        let project = Project::open(dir.path()).expect("open project");
        (dir, project)
    }

    #[test]
    fn create_defaults_js_canvas() {
        let (dir, project) = open_empty();
        let doc = create(&project, &json!({})).expect("create default project");

        assert_eq!(
            doc,
            json!({
                "version": 1,
                "id": "harbor",
                "title": "Harbor",
                "width": 320,
                "height": 180,
                "renderer": "canvas",
                "entry": "main.mjs",
                "start": "level",
                "scenes": { "level": "level.scene.json" },
                "assets": {}
            })
        );

        let loaded = Manifest::load(&project).expect("manifest loads");
        assert_eq!(loaded.id, "harbor");
        assert_eq!(loaded.entry, "main.mjs");
        assert_eq!(loaded.renderer, "canvas");

        let manifest_text = String::from_utf8(project.read("project.2d.json").unwrap()).unwrap();
        assert!(manifest_text.ends_with('\n'));
        assert_eq!(serde_json::from_str::<Value>(&manifest_text).unwrap(), doc);

        let scene_text = String::from_utf8(project.read("level.scene.json").unwrap()).unwrap();
        assert!(scene_text.ends_with('\n'));
        assert_eq!(
            serde_json::from_str::<Value>(&scene_text).unwrap(),
            json!({
                "version": 1,
                "prefabs": {
                    "marker": {
                        "width": 16,
                        "height": 16,
                        "components": { "sprite": {} }
                    }
                },
                "nodes": [
                    {
                        "id": "beacon",
                        "prefab": "marker",
                        "x": 32,
                        "y": 32,
                        "tags": ["goal"]
                    }
                ]
            })
        );

        for name in ["frame", "scene", "instance", "paint"] {
            assert!(dir.path().join(format!("sdk/2d/{name}.mjs")).is_file());
            assert!(!dir.path().join(format!("sdk/2d/{name}.d.mts")).exists());
        }
        assert!(!dir.path().join("sdk/2d/gl-frame.mjs").exists());
        assert!(!dir.path().join("sdk/2d/gpu-frame.mjs").exists());
        assert_eq!(
            project.read("sdk/2d/paint.mjs").unwrap(),
            PAINT_SDK.mjs.as_bytes()
        );

        let entry = String::from_utf8(project.read("main.mjs").unwrap()).unwrap();
        assert!(entry.contains("import {createPaint as createRenderer} from './sdk/2d/paint.mjs'"));
        assert!(entry.contains("const pages=[atlas]\n"));
        assert!(!entry.contains("__BACKEND__"));
        assert!(!entry.contains("__FILE__"));
        assert!(!entry.contains("__PAGES__"));
    }

    #[test]
    fn create_ts_webgl2_and_webgpu() {
        let (dir_gl, project_gl) = open_empty();
        let doc_gl = create(
            &project_gl,
            &json!({
                "id": "port_gl",
                "title": "Port GL",
                "width": 640,
                "height": 360,
                "renderer": "webgl2",
                "language": "ts"
            }),
        )
        .expect("create ts webgl2");

        assert_eq!(doc_gl["entry"], "main.ts");
        assert_eq!(doc_gl["renderer"], "webgl2");
        Manifest::load(&project_gl).expect("webgl2 manifest loads");
        assert!(!dir_gl.path().join("main.mjs").exists());

        for name in ["frame", "scene", "instance", "gl-frame"] {
            assert!(dir_gl.path().join(format!("sdk/2d/{name}.mjs")).is_file());
            assert!(dir_gl.path().join(format!("sdk/2d/{name}.d.mts")).is_file());
        }
        assert!(!dir_gl.path().join("sdk/2d/paint.mjs").exists());
        assert!(!dir_gl.path().join("sdk/2d/gpu-frame.mjs").exists());
        assert_eq!(
            project_gl.read("sdk/2d/gl-frame.d.mts").unwrap(),
            GL_FRAME_SDK.dts.as_bytes()
        );

        let entry_gl = String::from_utf8(project_gl.read("main.ts").unwrap()).unwrap();
        assert!(entry_gl
            .contains("import {createGLFrame as createRenderer} from './sdk/2d/gl-frame.mjs'"));
        assert!(
            entry_gl.contains("const pages=[atlas] as (HTMLCanvasElement|HTMLImageElement)[]\n")
        );

        let (dir_gpu, project_gpu) = open_empty();
        let doc_gpu = create(
            &project_gpu,
            &json!({
                "renderer": "webgpu",
                "language": "ts"
            }),
        )
        .expect("create ts webgpu");
        assert_eq!(doc_gpu["entry"], "main.ts");
        assert_eq!(doc_gpu["renderer"], "webgpu");
        Manifest::load(&project_gpu).expect("webgpu manifest loads");
        assert!(dir_gpu.path().join("sdk/2d/gpu-frame.mjs").is_file());
        assert!(dir_gpu.path().join("sdk/2d/gpu-frame.d.mts").is_file());
        let entry_gpu = String::from_utf8(project_gpu.read("main.ts").unwrap()).unwrap();
        assert!(entry_gpu
            .contains("import {createGPUFrame as createRenderer} from './sdk/2d/gpu-frame.mjs'"));
    }

    #[test]
    fn render_entry_normalizes_crlf_template_to_lf() {
        let template = "const pages=__PAGES__\r\n";
        for is_ts in [false, true] {
            let entry = render_entry_from(template, "createPaint", "paint", is_ts);
            assert_eq!(
                entry,
                render_entry_from("const pages=__PAGES__\n", "createPaint", "paint", is_ts)
            );
            assert!(!entry.contains('\r'));
        }
    }

    #[test]
    fn create_refuses_non_empty_directory() {
        let (dir, project) = open_empty();
        fs::write(dir.path().join("existing.txt"), b"keep").unwrap();

        let err = create(&project, &json!({})).unwrap_err().to_string();
        assert!(err.contains("empty"), "{err}");
        assert_eq!(fs::read(dir.path().join("existing.txt")).unwrap(), b"keep");
        assert!(!dir.path().join("project.2d.json").exists());

        let (_dir2, project2) = open_empty();
        create(&project2, &json!({})).unwrap();
        let err2 = create(&project2, &json!({})).unwrap_err().to_string();
        assert!(err2.contains("empty"), "{err2}");
    }

    #[test]
    fn create_rejects_invalid_args_without_writing() {
        let (dir, project) = open_empty();

        assert!(create(&project, &json!(42)).is_err());
        assert!(create(&project, &json!({ "language": "py" })).is_err());
        assert!(create(&project, &json!({ "renderer": "vulkan" })).is_err());
        assert!(create(&project, &json!({ "id": "BadId" })).is_err());
        assert!(create(&project, &json!({ "width": 0 })).is_err());
        assert!(create(&project, &json!({ "height": 20000 })).is_err());
        assert!(create(&project, &json!({ "width": -1 })).is_err());
        assert!(create(&project, &json!({ "title": "" })).is_err());

        assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    }
}

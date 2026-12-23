//! Scaffold a Rust cdylib game from the embedded `examples/blank` template (`project_new`).
//!
//! The lead owns CLI/MCP registration, holds [`Project::lock`], and rejects a pending
//! journal before calling [`run`]. This module does not spawn processes.

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

#[cfg(unix)]
use std::io::Read;

use crate::common::{pretty, sdk, source_path};
use crate::project::Project;

const TEMPLATE_CARGO_TOML: &str = include_str!("../../../examples/blank/Cargo.toml");
const TEMPLATE_CARGO_LOCK: &str = include_str!("../../../examples/blank/Cargo.lock");
const TEMPLATE_SCENE: &str = include_str!("../../../examples/blank/scene.json");
const TEMPLATE_LIB_RS: &str = include_str!("../../../examples/blank/src/lib.rs");
const TEMPLATE_LOGIC_RS: &str = include_str!("../../../examples/blank/src/logic.rs");

const CACHE_DIR: &str = ".engine-cache";
const LOCK_FILE: &str = "mauri.lock";
const TARGET_DIR: &str = "target";

/// Write the blank Rust project into an empty project directory.
///
/// `args` must be null or an empty object. Returns `{ "project": "<root>" }`.
pub fn run(p: &Project, args: &Value) -> Result<Value> {
    parse_args(args)?;
    ensure_scaffoldable(p)?;

    let core = sdk(p)?.join("crates/core");
    ensure!(
        core.join("Cargo.toml").is_file(),
        "SDK crates/core is missing"
    );

    let template_package =
        package_field(TEMPLATE_CARGO_TOML, "name").context("blank Cargo.toml package name")?;
    ensure!(
        lock_has_package(TEMPLATE_CARGO_LOCK, &template_package),
        "Template Cargo.lock missing package {template_package}"
    );

    let cargo_toml = rewrite_engine_core_path(TEMPLATE_CARGO_TOML, &core)?;
    let output_package =
        package_field(&cargo_toml, "name").context("generated Cargo.toml package name")?;

    let game = json!({ "id": random_uuid()? });
    let game_bytes = pretty(&game).context("format game.json")?;

    write_new(p, "Cargo.toml", cargo_toml.as_bytes())?;
    write_new(p, "scene.json", TEMPLATE_SCENE.as_bytes())?;
    write_new(p, "src/lib.rs", TEMPLATE_LIB_RS.as_bytes())?;
    write_new(p, "src/logic.rs", TEMPLATE_LOGIC_RS.as_bytes())?;
    write_new(p, "game.json", &game_bytes)?;

    if output_package == template_package {
        write_new(p, "Cargo.lock", TEMPLATE_CARGO_LOCK.as_bytes())?;
    }

    let root = p
        .root()
        .to_str()
        .ok_or_else(|| anyhow!("project root is not UTF-8"))?;
    Ok(json!({ "project": root }))
}

fn parse_args(args: &Value) -> Result<()> {
    match args {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Object(_) => bail!("project_new takes no arguments"),
        _ => bail!("project_new arguments must be a JSON object"),
    }
}

/// Allow only an empty root, an empty `target/`, or `.engine-cache` that holds just the lock.
fn ensure_scaffoldable(p: &Project) -> Result<()> {
    for entry in fs::read_dir(p.root())
        .with_context(|| format!("read project root {}", p.root().display()))?
    {
        let entry = entry.with_context(|| format!("read entry in {}", p.root().display()))?;
        let name = entry.file_name();
        if name == CACHE_DIR {
            ensure_lock_only_cache(&entry.path())?;
            continue;
        }
        if name == TARGET_DIR {
            ensure_empty_directory(&entry.path(), TARGET_DIR)?;
            continue;
        }
        bail!("Project directory must be empty");
    }
    Ok(())
}

fn ensure_lock_only_cache(cache: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(cache).with_context(|| format!("stat {}", cache.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        bail!("Project directory must be empty");
    }
    for entry in fs::read_dir(cache).with_context(|| format!("read {}", cache.display()))? {
        let entry = entry?;
        if entry.file_name() != LOCK_FILE {
            bail!("Project directory must be empty");
        }
        let lock_meta = fs::symlink_metadata(entry.path())
            .with_context(|| format!("stat {}", entry.path().display()))?;
        if lock_meta.file_type().is_symlink() || !lock_meta.is_file() {
            bail!("Project directory must be empty");
        }
    }
    Ok(())
}

fn ensure_empty_directory(path: &Path, label: &str) -> Result<()> {
    let meta = fs::symlink_metadata(path).with_context(|| format!("stat {label}"))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        bail!("Project directory must be empty");
    }
    if fs::read_dir(path)
        .with_context(|| format!("read {label}"))?
        .next()
        .is_some()
    {
        bail!("Project directory must be empty");
    }
    Ok(())
}

fn write_new(p: &Project, rel: &str, bytes: &[u8]) -> Result<()> {
    source_path(rel)?;
    let abs = p.resolve(rel)?;
    if abs.exists() {
        bail!("Project directory must be empty");
    }
    p.write(rel, bytes).with_context(|| format!("write {rel}"))
}

fn rewrite_engine_core_path(manifest: &str, core: &Path) -> Result<String> {
    let core_utf8 = core
        .to_str()
        .ok_or_else(|| anyhow!("engine-core path is not UTF-8"))?;
    let eng = manifest
        .find("engine-core")
        .ok_or_else(|| anyhow!("Template missing engine-core path dependency"))?;
    let path_key = manifest[eng..]
        .find("path")
        .map(|offset| eng + offset)
        .ok_or_else(|| anyhow!("Template missing engine-core path dependency"))?;
    let after_key = &manifest[path_key + 4..];
    let eq = after_key
        .find('=')
        .ok_or_else(|| anyhow!("Template missing engine-core path dependency"))?;
    let between = &after_key[eq + 1..];
    let trimmed = between.trim_start();
    if !trimmed.starts_with('"') {
        bail!("Template missing engine-core path dependency");
    }
    let quote_start = path_key + 4 + eq + 1 + (between.len() - trimmed.len());
    let close = find_closing_basic_string(&manifest[quote_start + 1..])
        .ok_or_else(|| anyhow!("Template missing engine-core path dependency"))?;
    let quote_end = quote_start + 1 + close;

    let escaped_path = escape_toml_string(core_utf8);
    let mut out = String::with_capacity(manifest.len() + escaped_path.len() + 8);
    out.push_str(&manifest[..path_key]);
    out.push_str("path = ");
    out.push_str(&escaped_path);
    out.push_str(&manifest[quote_end + 1..]);

    Ok(out)
}

fn escape_toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn find_closing_basic_string(s: &str) -> Option<usize> {
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => return Some(i),
            _ => {}
        }
    }
    None
}

fn package_field(cargo_toml: &str, field: &str) -> Result<String> {
    let mut in_package = false;
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        if let Some(value) = toml_basic_assignment(trimmed, field) {
            return Ok(value);
        }
    }
    bail!("Cargo.toml missing [package].{field}");
}

fn toml_basic_assignment(line: &str, field: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with(field) {
        return None;
    }
    let after = trimmed[field.len()..].trim_start();
    if !after.starts_with('=') {
        return None;
    }
    let value = after[1..].trim_start();
    if !value.starts_with('"') {
        return None;
    }
    let close = find_closing_basic_string(&value[1..])?;
    Some(
        value[1..1 + close]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\"),
    )
}

fn lock_has_package(lock: &str, package_name: &str) -> bool {
    for block in lock.split("[[package]]").skip(1) {
        let mut name: Option<String> = None;
        for line in block.lines() {
            if let Some(value) = toml_basic_assignment(line, "name") {
                name = Some(value);
                break;
            }
        }
        if name.as_deref() == Some(package_name) {
            return true;
        }
    }
    false
}

fn random_uuid() -> Result<String> {
    let mut bytes = [0u8; 16];
    fill_entropy(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    ))
}

fn fill_entropy(buf: &mut [u8]) -> Result<()> {
    #[cfg(unix)]
    {
        fs::File::open("/dev/urandom")
            .context("open /dev/urandom")?
            .read_exact(buf)
            .context("read /dev/urandom")?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        for chunk in buf.chunks_mut(8) {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(0x6d61757269);
            let mixed = hasher.finish().to_le_bytes();
            chunk.copy_from_slice(&mixed[..chunk.len()]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use serde_json::Map;
    use std::path::PathBuf;

    fn open_empty() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = Project::open(dir.path()).expect("open project");
        (dir, project)
    }

    fn core_path(project: &Project) -> PathBuf {
        sdk(project).expect("sdk").join("crates/core")
    }

    #[test]
    fn scaffolds_blank_with_absolute_engine_core() {
        let (dir, project) = open_empty();
        let _lock = project.lock().expect("lock");
        let out = run(&project, &json!({})).expect("project_new");

        assert_eq!(
            out["project"].as_str().unwrap(),
            dir.path().canonicalize().unwrap().to_str().unwrap()
        );

        let cargo = String::from_utf8(project.read("Cargo.toml").unwrap()).unwrap();
        let core = core_path(&project);
        let core_str = core.to_str().unwrap();
        assert!(core.is_absolute(), "{core_str}");
        assert!(
            cargo.contains(&escape_toml_string(core_str)),
            "Cargo.toml should embed absolute crates/core: {cargo}"
        );
        assert!(
            !cargo.contains("../../crates/core"),
            "relative template path must be replaced"
        );
        assert_eq!(package_field(&cargo, "name").unwrap(), "blank-game");

        let lock = String::from_utf8(project.read("Cargo.lock").unwrap()).unwrap();
        assert!(lock_has_package(&lock, "blank-game"));
        assert_eq!(lock, TEMPLATE_CARGO_LOCK);

        assert_eq!(
            project.read("scene.json").unwrap(),
            TEMPLATE_SCENE.as_bytes()
        );
        assert_eq!(
            project.read("src/lib.rs").unwrap(),
            TEMPLATE_LIB_RS.as_bytes()
        );
        assert_eq!(
            project.read("src/logic.rs").unwrap(),
            TEMPLATE_LOGIC_RS.as_bytes()
        );

        let game: Value = serde_json::from_slice(&project.read("game.json").unwrap()).unwrap();
        let id = game["id"].as_str().expect("game id");
        assert_eq!(id.len(), 36, "{id}");
        assert_eq!(id.as_bytes()[14], b'4', "UUID version nibble");
        let game_text = String::from_utf8(project.read("game.json").unwrap()).unwrap();
        assert!(game_text.ends_with('\n'));
    }

    #[test]
    fn allows_empty_target_and_lock_cache_only() {
        let (dir, project) = open_empty();
        fs::create_dir(dir.path().join(TARGET_DIR)).unwrap();
        let _lock = project.lock().expect("lock");
        run(&project, &json!({})).expect("scaffold beside empty target + lock");
        assert!(dir.path().join("Cargo.toml").is_file());
    }

    #[test]
    fn rejects_non_empty_root_and_dirty_cache() {
        let (dir, project) = open_empty();
        fs::write(dir.path().join("keep.txt"), b"x").unwrap();
        let err = run(&project, &json!({})).unwrap_err().to_string();
        assert!(err.contains("empty"), "{err}");
        assert_eq!(fs::read(dir.path().join("keep.txt")).unwrap(), b"x");
        assert!(!dir.path().join("Cargo.toml").exists());

        let (dir2, project2) = open_empty();
        let _lock = project2.lock().unwrap();
        fs::write(dir2.path().join(".engine-cache/extra.bin"), b"no").unwrap();
        let err2 = run(&project2, &json!({})).unwrap_err().to_string();
        assert!(err2.contains("empty"), "{err2}");

        let (dir3, project3) = open_empty();
        fs::create_dir(dir3.path().join(TARGET_DIR)).unwrap();
        fs::write(dir3.path().join("target/leftover"), b"1").unwrap();
        let err3 = run(&project3, &json!({})).unwrap_err().to_string();
        assert!(err3.contains("empty"), "{err3}");
    }

    #[test]
    fn refuses_second_scaffold() {
        let (_dir, project) = open_empty();
        let _lock = project.lock().unwrap();
        run(&project, &json!({})).unwrap();
        let err = run(&project, &json!({})).unwrap_err().to_string();
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn rejects_unexpected_args() {
        let (_dir, project) = open_empty();
        assert!(run(&project, &json!(1)).is_err());
        assert!(run(&project, &json!({ "id": "x" })).is_err());
        let map = Map::new();
        run(&project, &Value::Object(map)).expect("empty object ok");
    }

    #[test]
    fn omits_lock_when_package_name_would_change() {
        assert!(lock_has_package(TEMPLATE_CARGO_LOCK, "blank-game"));
        assert!(!lock_has_package(TEMPLATE_CARGO_LOCK, "renamed-game"));
        let rewritten =
            rewrite_engine_core_path(TEMPLATE_CARGO_TOML, Path::new("/tmp/engine/crates/core"))
                .unwrap();
        assert_eq!(package_field(&rewritten, "name").unwrap(), "blank-game");
        assert!(rewritten.contains("/tmp/engine/crates/core"));
    }

    #[test]
    fn escape_toml_handles_quotes_and_slashes() {
        assert_eq!(escape_toml_string(r#"a\b"c"#), r#""a\\b\"c""#);
        assert_eq!(escape_toml_string(r"C:\games\core"), r#""C:\\games\\core""#);
    }

    #[test]
    fn rewrite_escapes_windows_backslashes_and_preserves_other_fields() {
        let core = Path::new(r"C:\games\engine\crates\core");
        let rewritten = rewrite_engine_core_path(TEMPLATE_CARGO_TOML, core)
            .expect("windows core path should rewrite");
        assert_eq!(
            rewritten,
            TEMPLATE_CARGO_TOML.replace("../../crates/core", r"C:\\games\\engine\\crates\\core")
        );
        assert!(rewrite_engine_core_path("[dependencies]", core).is_err());
    }
}

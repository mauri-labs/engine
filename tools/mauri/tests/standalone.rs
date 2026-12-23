//! Real cargo integration tests for the standalone `mauri` binary.
//!
//! The binary is copied into a tempdir outside the checkout and run with an
//! empty `PATH`. Coverage: CLI `new` (JS + TS) → validate → build twice
//! (deterministic), and MCP stdio `tools/list` plus `project_2d`
//! inspect / apply / stale / undo / build with response + on-disk checks.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};

mod support;

mod host {
    use super::*;

    pub use super::support::Host;

    impl Host {
        pub fn project_dir(&self, name: &str) -> PathBuf {
            self.root.path().join(name)
        }

        pub fn run_json(&self, args: &[&str]) -> Result<Value> {
            let output = self.command(args).output().context("spawn mauri")?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !output.status.success() {
                bail!(
                    "mauri {:?} failed ({}): stdout={stdout} stderr={stderr}",
                    args,
                    output.status
                );
            }
            let line = stdout
                .lines()
                .find(|l| !l.trim().is_empty())
                .ok_or_else(|| anyhow!("mauri {:?} produced no stdout JSON", args))?;
            serde_json::from_str(line)
                .with_context(|| format!("parse mauri {:?} stdout: {line}", args))
        }
    }
}

mod digest {
    use super::*;

    pub fn hex(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    pub fn file(path: &Path) -> Result<String> {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        Ok(hex(&bytes))
    }

    /// Stable fingerprint of a directory tree (relative paths, sorted).
    pub fn tree(root: &Path) -> Result<BTreeMap<String, String>> {
        let mut map = BTreeMap::new();
        walk(root, root, &mut map)?;
        Ok(map)
    }

    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) -> Result<()> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .with_context(|| format!("read_dir {}", dir.display()))?
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let meta = entry.metadata()?;
            if meta.is_dir() {
                walk(root, &path, out)?;
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .with_context(|| format!("strip {}", path.display()))?
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, file(&path)?);
            }
        }
        Ok(())
    }
}

mod mcp {
    use super::*;

    pub struct Session {
        child: Option<Child>,
        stdin: Option<ChildStdin>,
        stdout: BufReader<std::process::ChildStdout>,
        next_id: u64,
    }

    impl Session {
        pub fn open(host: &host::Host, project: &Path) -> Result<Self> {
            let mut child = host
                .command(&["mcp", &project.display().to_string()])
                .stdin(Stdio::piped())
                .spawn()
                .context("spawn mauri mcp")?;
            let stdin = child.stdin.take().context("mcp stdin")?;
            let stdout = BufReader::new(child.stdout.take().context("mcp stdout")?);
            let mut session = Self {
                child: Some(child),
                stdin: Some(stdin),
                stdout,
                next_id: 1,
            };
            let init = session.request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "standalone-test", "version": "0" }
                }),
            )?;
            assert_eq!(init["protocolVersion"], "2024-11-05");
            assert_eq!(init["serverInfo"]["name"], "mauri-mcp-transport");
            Ok(session)
        }

        fn stdin(&mut self) -> Result<&mut ChildStdin> {
            self.stdin.as_mut().context("mcp stdin closed")
        }

        pub fn request(&mut self, method: &str, params: Value) -> Result<Value> {
            let id = self.next_id;
            self.next_id += 1;
            let msg = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            });
            {
                let stdin = self.stdin()?;
                writeln!(stdin, "{}", serde_json::to_string(&msg)?).context("write mcp request")?;
                stdin.flush().context("flush mcp request")?;
            }

            let mut line = String::new();
            self.stdout.read_line(&mut line).context("read mcp reply")?;
            let reply: Value = serde_json::from_str(line.trim())
                .with_context(|| format!("parse mcp reply: {line}"))?;
            if reply.get("error").is_some() {
                bail!("mcp error for {method}: {reply}");
            }
            match reply.get("id") {
                Some(Value::Number(n)) if n.as_u64() == Some(id) => {}
                other => bail!("mcp id mismatch: expected {id}, got {other:?}"),
            }
            reply
                .get("result")
                .cloned()
                .ok_or_else(|| anyhow!("mcp reply missing result: {reply}"))
        }

        pub fn tools_list(&mut self) -> Result<Value> {
            self.request("tools/list", json!({}))
        }

        pub fn call(&mut self, name: &str, arguments: Value) -> Result<Value> {
            self.request(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
        }

        pub fn call_ok(&mut self, name: &str, arguments: Value) -> Result<Value> {
            let result = self.call(name, arguments)?;
            if result.get("isError") == Some(&Value::Bool(true)) {
                bail!("tool {name} returned isError: {result}");
            }
            parse_tool_json(&result)
        }

        pub fn call_err(&mut self, name: &str, arguments: Value) -> Result<String> {
            let result = self.call(name, arguments)?;
            if result.get("isError") != Some(&Value::Bool(true)) {
                bail!("expected isError for {name}, got {result}");
            }
            result["content"][0]["text"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| anyhow!("error tool result missing text"))
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            self.stdin.take();
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    pub fn parse_tool_json(result: &Value) -> Result<Value> {
        let text = result["content"][0]["text"]
            .as_str()
            .ok_or_else(|| anyhow!("tool result missing text content: {result}"))?;
        serde_json::from_str(text).with_context(|| format!("tool JSON: {text}"))
    }
}

fn expected_manifest(id: &str, title: &str, entry: &str) -> Value {
    json!({
        "version": 1,
        "id": id,
        "title": title,
        "width": 320,
        "height": 180,
        "renderer": "canvas",
        "entry": entry,
        "start": "level",
        "scenes": { "level": "level.scene.json" },
        "assets": {}
    })
}

fn assert_validate_shape(result: &Value, entry: &str, expect_dist: bool) {
    assert_eq!(result["project"]["entry"], entry);
    assert_eq!(result["nodes"], 1);
    assert_eq!(result["assets"], json!([]));
    let modules = result["modules"]
        .as_array()
        .expect("modules array")
        .iter()
        .map(|v| v.as_str().expect("module path"))
        .collect::<Vec<_>>();
    let compiled = if entry.ends_with(".ts") {
        format!("{entry}.js")
    } else {
        entry.to_string()
    };
    assert!(
        modules.contains(&compiled.as_str()),
        "missing {compiled} in {modules:?}"
    );
    assert!(
        modules.iter().any(|m| m.contains("sdk/2d/frame")),
        "{modules:?}"
    );
    assert!(
        modules.iter().any(|m| m.contains("sdk/2d/paint")),
        "{modules:?}"
    );
    if expect_dist {
        assert!(result["dist"].as_str().is_some(), "{result}");
    } else {
        assert!(result.get("dist").is_none(), "{result}");
    }
}

fn scene_bytes(project: &Path) -> Result<Vec<u8>> {
    Ok(fs::read(project.join("level.scene.json"))?)
}

fn scene_revision(project: &Path) -> Result<String> {
    Ok(digest::hex(&scene_bytes(project)?))
}

#[test]
fn cli_js_and_ts_validate_build_twice_deterministic() {
    let host = host::Host::create().expect("host");

    for (lang, entry, id, title) in [
        ("js", "main.mjs", "harbor_js", "Harbor JS"),
        ("ts", "main.ts", "harbor_ts", "Harbor TS"),
    ] {
        let dir = host.project_dir(id);
        let created = host
            .run_json(&[
                "new",
                dir.to_str().unwrap(),
                "--lang",
                lang,
                "--id",
                id,
                "--title",
                title,
            ])
            .unwrap_or_else(|e| panic!("new {lang}: {e}"));
        assert_eq!(created, expected_manifest(id, title, entry));
        assert!(dir.join("project.2d.json").is_file());
        assert!(dir.join(entry).is_file());
        assert!(dir.join("level.scene.json").is_file());
        if lang == "ts" {
            assert!(dir.join("sdk/2d/frame.d.mts").is_file());
        } else {
            assert!(!dir.join("sdk/2d/frame.d.mts").exists());
        }

        let validated = host
            .run_json(&["validate", dir.to_str().unwrap()])
            .unwrap_or_else(|e| panic!("validate {lang}: {e}"));
        assert_validate_shape(&validated, entry, false);

        let first = host
            .run_json(&["build", dir.to_str().unwrap()])
            .unwrap_or_else(|e| panic!("build {lang} #1: {e}"));
        assert_validate_shape(&first, entry, true);
        let dist = dir.join("dist");
        assert!(dist.join("index.html").is_file());
        assert!(dist.join("mauri-start.mjs").is_file());
        let compiled_entry = if entry.ends_with(".ts") {
            format!("{entry}.js")
        } else {
            entry.to_string()
        };
        assert!(dist.join(&compiled_entry).is_file());
        let fingerprint = digest::tree(&dist).expect("dist tree #1");
        assert!(!fingerprint.is_empty());

        let second = host
            .run_json(&["build", dir.to_str().unwrap()])
            .unwrap_or_else(|e| panic!("build {lang} #2: {e}"));
        assert_validate_shape(&second, entry, true);
        let again = digest::tree(&dist).expect("dist tree #2");
        assert_eq!(
            fingerprint, again,
            "build twice must be byte-identical for {lang}"
        );
    }
}

#[test]
fn mcp_tools_list_and_project_2d_inspect_apply_stale_undo_build() {
    let host = host::Host::create().expect("host");
    let dir = host.project_dir("mcp_harbor");
    let created = host
        .run_json(&[
            "new",
            dir.to_str().unwrap(),
            "--lang",
            "js",
            "--id",
            "mcp_harbor",
            "--title",
            "MCP Harbor",
        ])
        .expect("scaffold for mcp");
    assert_eq!(
        created,
        expected_manifest("mcp_harbor", "MCP Harbor", "main.mjs")
    );
    let original_scene = scene_bytes(&dir).expect("original scene");
    let original_rev = digest::hex(&original_scene);

    let mut session = mcp::Session::open(&host, &dir).expect("mcp open");

    let listed = session.tools_list().expect("tools/list");
    let tools = listed["tools"].as_array().expect("tools array");
    assert!(tools.iter().any(|t| t["name"] == "project_recover"));
    let legacy: Vec<Value> = serde_json::from_str(include_str!("../catalog.json")).unwrap();
    assert_eq!(tools.len(), legacy.len());
    for row in legacy {
        assert!(
            tools.iter().any(|t| t["name"] == row[0]),
            "missing {}",
            row[0]
        );
    }
    let two = tools.iter().find(|t| t["name"] == "project_2d").unwrap();
    assert!(two["inputSchema"]["properties"]["op"].is_object());

    let inspected = session
        .call_ok("project_2d", json!({ "op": "inspect" }))
        .expect("inspect");
    assert_eq!(inspected["revision"], original_rev);
    let nodes = inspected["nodes"].as_array().expect("nodes");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["path"], "beacon");
    assert_eq!(nodes[0]["x"], 32.0);
    assert_eq!(nodes[0]["y"], 32.0);

    let applied = session
        .call_ok(
            "project_2d",
            json!({
                "op": "apply",
                "expectedRevision": original_rev,
                "changes": [{ "node": "beacon", "set": { "x": 99 } }],
            }),
        )
        .expect("apply");
    let new_rev = applied["revision"].as_str().expect("revision").to_string();
    assert_ne!(new_rev, original_rev);
    assert_eq!(applied["undo"]["op"], "undo");
    assert_eq!(applied["undo"]["scene"], "level");
    assert_eq!(applied["undo"]["expectedRevision"], new_rev);
    assert_eq!(
        applied["undo"]["source"].as_str().unwrap().as_bytes(),
        original_scene.as_slice()
    );

    let on_disk = scene_bytes(&dir).expect("scene after apply");
    assert_eq!(digest::hex(&on_disk), new_rev);
    let scene_doc: Value = serde_json::from_slice(&on_disk).expect("scene json");
    assert_eq!(scene_doc["nodes"][0]["x"], 99);

    let stale = session
        .call_err(
            "project_2d",
            json!({
                "op": "apply",
                "expectedRevision": original_rev,
                "changes": [{ "node": "beacon", "set": { "x": 1 } }],
            }),
        )
        .expect("stale apply");
    assert!(
        stale.contains("Revision conflict"),
        "stale message: {stale}"
    );
    assert_eq!(scene_bytes(&dir).unwrap(), on_disk);

    let undone = session
        .call_ok("project_2d", applied["undo"].clone())
        .expect("undo");
    assert_eq!(undone["revision"], original_rev);
    assert_eq!(scene_bytes(&dir).unwrap(), original_scene);
    assert_eq!(scene_revision(&dir).unwrap(), original_rev);

    let built = session
        .call_ok("project_2d", json!({ "op": "build" }))
        .expect("mcp build");
    assert_validate_shape(&built, "main.mjs", true);
    assert!(dir.join("dist/index.html").is_file());
    assert!(dir.join("dist/mauri-start.mjs").is_file());
    assert!(dir.join("dist/main.mjs").is_file());

    let url = session
        .call_ok("project_2d", json!({"op":"preview"}))
        .unwrap();
    let addr = url["url"]
        .as_str()
        .unwrap()
        .strip_prefix("http://")
        .unwrap();
    assert!(addr.starts_with("127.0.0.1:"));
    assert_eq!(
        session
            .call_ok("project_2d", json!({"op":"preview"}))
            .unwrap(),
        url
    );
    assert!(std::net::TcpStream::connect(addr).is_ok());
    assert_eq!(
        session
            .call_ok("project_2d", json!({"op":"stop_preview"}))
            .unwrap()["stopped"],
        true
    );
    assert!(std::net::TcpStream::connect(addr).is_err());
}

//! Live `mauri project2d … batch` interrupt: kill the child mid file-transaction,
//! then `recover-project` must restore exact pre-batch bytes and stay idempotent.
//!
//! Mid-write is detected from journal presence plus at least one scene whose
//! on-disk bytes differ from the baseline — no wall-clock assumptions about
//! how long a commit takes, and only the spawned child is signalled.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Output};
use std::time::Duration;

const JOURNAL_REL: &str = ".engine-cache/file-transaction.journal";
const SCENE_COUNT: usize = 40;
const PAD_LEN: usize = 96 * 1024;
/// Poll budget only — success is defined by journal + changed files, not elapsed time.
const OBSERVE_ROUNDS: usize = 60_000;

mod support;

mod host {
    use super::*;

    pub use super::support::Host;

    impl Host {
        pub fn project_dir(&self, name: &str) -> Result<PathBuf> {
            let dir = self.root.path().join(name);
            fs::create_dir_all(&dir)
                .with_context(|| format!("create project {}", dir.display()))?;
            Ok(dir)
        }

        pub fn run(&self, args: &[&str]) -> Result<Output> {
            self.command(args).output().context("spawn mauri")
        }

        pub fn run_json(&self, args: &[&str]) -> Result<Value> {
            let output = self.run(args)?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !output.status.success() {
                bail!(
                    "mauri {:?} failed ({}): stdout={stdout} stderr={stderr}",
                    args,
                    output.status
                );
            }
            parse_stdout_json(args, &stdout)
        }
    }
}

mod digest {
    use super::*;

    pub fn hex(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(digest.len() * 2);
        for byte in digest {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }
}

mod pretty {
    use super::*;

    pub fn json_bytes(value: &Value) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(value).context("pretty JSON")?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

/// Build a multi-scene 2D project and a matching `project2d` batch payload.
mod fixture {
    use super::*;

    pub struct Project {
        pub dir: PathBuf,
        pub scenes: Vec<String>,
        pub baseline: BTreeMap<String, Vec<u8>>,
        pub batch_args: String,
    }

    pub fn build(dir: &Path, scene_count: usize, pad_len: usize) -> Result<Project> {
        let pad: String = std::iter::repeat_n('a', pad_len).collect();
        let scenes_dir = dir.join("scenes");
        fs::create_dir_all(&scenes_dir).context("create scenes/")?;

        let mut scene_map = Map::new();
        let mut scenes = Vec::with_capacity(scene_count);
        let mut edits = Vec::with_capacity(scene_count);
        let mut baseline = BTreeMap::new();

        for index in 0..scene_count {
            let id = format!("s{index:02}");
            let rel = format!("scenes/{id}.scene.json");
            let doc = scene_doc(&pad, 0);
            let bytes = pretty::json_bytes(&doc)?;
            let revision = digest::hex(&bytes);
            fs::write(dir.join(&rel), &bytes)
                .with_context(|| format!("write {}", dir.join(&rel).display()))?;
            baseline.insert(rel.clone(), bytes);
            scene_map.insert(id.clone(), json!(rel));
            edits.push(json!({
                "scene": rel,
                "expectedRevision": revision,
                "changes": [{ "node": "root", "set": { "x": 1 } }]
            }));
            scenes.push(rel);
        }

        let start = format!("s{:02}", 0);
        let manifest = json!({
            "version": 1,
            "id": "interrupt",
            "title": "Interrupt",
            "width": 320,
            "height": 180,
            "entry": "main.mjs",
            "renderer": "canvas",
            "scenes": Value::Object(scene_map),
            "start": start,
            "assets": {}
        });
        let manifest_bytes = pretty::json_bytes(&manifest)?;
        fs::write(dir.join("project.2d.json"), &manifest_bytes).context("write project.2d.json")?;
        baseline.insert("project.2d.json".into(), manifest_bytes);

        let main = b"export {};\n".to_vec();
        fs::write(dir.join("main.mjs"), &main).context("write main.mjs")?;
        baseline.insert("main.mjs".into(), main);

        let batch_args = serde_json::to_string(&json!({
            "op": "batch",
            "edits": edits,
        }))
        .context("serialize batch args")?;

        Ok(Project {
            dir: dir.to_path_buf(),
            scenes,
            baseline,
            batch_args,
        })
    }

    fn scene_doc(pad: &str, x: i64) -> Value {
        json!({
            "version": 1,
            "prefabs": {},
            "nodes": [{
                "id": "root",
                "x": x,
                "y": 0,
                "components": {
                    "marker": { "pad": pad }
                }
            }]
        })
    }

    pub fn read_tracked(
        project: &Path,
        baseline: &BTreeMap<String, Vec<u8>>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut out = BTreeMap::new();
        for rel in baseline.keys() {
            let abs = project.join(rel);
            let bytes = fs::read(&abs).with_context(|| format!("read {}", abs.display()))?;
            out.insert(rel.clone(), bytes);
        }
        Ok(out)
    }

    pub fn assert_exact(project: &Path, baseline: &BTreeMap<String, Vec<u8>>) -> Result<()> {
        let now = read_tracked(project, baseline)?;
        assert_eq!(
            now, *baseline,
            "project files must match pre-batch baseline exactly"
        );
        Ok(())
    }
}

mod journal {
    use super::*;

    pub fn exists(project: &Path) -> bool {
        project.join(JOURNAL_REL).is_file()
    }

    pub fn parse(project: &Path) -> Result<Option<Value>> {
        let path = project.join(JOURNAL_REL);
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read(&path).with_context(|| format!("read journal {}", path.display()))?;
        let doc: Value = serde_json::from_slice(&raw).context("parse journal JSON")?;
        Ok(Some(doc))
    }
}

/// Observe journal + scene mutations on the project, then stop only the child.
mod interrupt {
    use super::*;

    pub struct MidWrite {
        pub changed: Vec<String>,
        pub journal: Value,
    }

    pub fn launch_batch(host: &host::Host, project: &fixture::Project) -> Result<Child> {
        let dir = project.dir.display().to_string();
        host.command(&["project2d", &dir, &project.batch_args])
            .spawn()
            .context("spawn mauri project2d batch")
    }

    /// Poll until journal exists and at least one scene differs, then kill only this child.
    pub fn kill_at_mid_write(child: &mut Child, project: &fixture::Project) -> Result<MidWrite> {
        for _ in 0..OBSERVE_ROUNDS {
            if let Some(status) = child.try_wait().context("try_wait batch child")? {
                bail!(
                    "batch child exited before mid-write (status={status}); journal={} changed={}",
                    journal::exists(&project.dir),
                    changed_scenes(project)?.len()
                );
            }

            if journal::exists(&project.dir) {
                let changed = changed_scenes(project)?;
                if !changed.is_empty() {
                    let doc = journal::parse(&project.dir)?
                        .ok_or_else(|| anyhow!("journal vanished while observing"))?;
                    if doc.get("complete") == Some(&Value::Bool(true)) {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    stop_child(child)?;
                    let changed = changed_scenes(project)?;
                    let doc = journal::parse(&project.dir)?.ok_or_else(|| {
                        anyhow!("journal cleared before kill settled; commit finished")
                    })?;
                    if doc.get("complete") == Some(&Value::Bool(true)) {
                        bail!("journal marked complete before kill settled");
                    }
                    if changed.is_empty() {
                        bail!("changed scenes disappeared after kill");
                    }
                    return Ok(MidWrite {
                        changed,
                        journal: doc,
                    });
                }
            }

            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = stop_child(child);
        bail!("timed out waiting for mid-write (journal + changed scene)")
    }

    pub fn stop_child(child: &mut Child) -> Result<()> {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(err) => return Err(err).context("try_wait before kill"),
        }
        child.kill().context("kill batch child")?;
        let _ = child.wait().context("wait batch child after kill")?;
        Ok(())
    }

    fn changed_scenes(project: &fixture::Project) -> Result<Vec<String>> {
        let mut changed = Vec::new();
        for rel in &project.scenes {
            let abs = project.dir.join(rel);
            let Some(before) = project.baseline.get(rel) else {
                continue;
            };
            let Ok(now) = fs::read(&abs) else {
                continue;
            };
            if &now != before {
                changed.push(rel.clone());
            }
        }
        Ok(changed)
    }
}

mod recover {
    use super::*;

    pub fn run(host: &host::Host, project: &Path) -> Result<Value> {
        let path = project.display().to_string();
        host.run_json(&["recover-project", &path])
    }

    pub fn assert_shape(result: &Value, status: &str) {
        assert!(result.is_object(), "result must be object: {result}");
        assert_eq!(result["status"], status);
        assert!(result["paths"].is_array(), "paths must be array: {result}");
        assert_eq!(
            result.as_object().map(|o| o.len()),
            Some(2),
            "only status+paths: {result}"
        );
    }
}

fn parse_stdout_json(args: &[&str], stdout: &str) -> Result<Value> {
    let line = stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| anyhow!("mauri {:?} produced no stdout JSON", args))?;
    serde_json::from_str(line).with_context(|| format!("parse mauri {:?} stdout: {line}", args))
}

fn run_mid_write_case(
    host: &host::Host,
    name: &str,
    scene_count: usize,
    pad_len: usize,
) -> Result<()> {
    let dir = host.project_dir(name)?;
    let project = fixture::build(&dir, scene_count, pad_len)?;

    let mut child = interrupt::launch_batch(host, &project)?;
    let mid = interrupt::kill_at_mid_write(&mut child, &project)?;

    if mid.changed.is_empty() {
        bail!("expected changed scenes after kill");
    }
    if mid.journal["complete"] != false {
        bail!("expected incomplete journal, got {}", mid.journal);
    }
    if !journal::exists(&project.dir) {
        bail!("journal must remain after mid-write kill");
    }
    if mid
        .journal
        .get("written")
        .and_then(Value::as_array)
        .is_none()
    {
        bail!("journal must expose written paths: {}", mid.journal);
    }

    let rolled = recover::run(host, &project.dir)?;
    recover::assert_shape(&rolled, "rolledBack");
    let paths = rolled["paths"]
        .as_array()
        .ok_or_else(|| anyhow!("paths array missing: {rolled}"))?;
    if paths.is_empty() {
        bail!("rolledBack must list restored paths: {rolled}");
    }
    if journal::exists(&project.dir) {
        bail!("journal cleared after recover");
    }
    fixture::assert_exact(&project.dir, &project.baseline)?;

    let again = recover::run(host, &project.dir)?;
    recover::assert_shape(&again, "none");
    if again["paths"] != json!([]) {
        bail!("second recover paths must be empty: {again}");
    }
    if journal::exists(&project.dir) {
        bail!("journal must stay absent after idempotent recover");
    }
    fixture::assert_exact(&project.dir, &project.baseline)?;
    Ok(())
}

#[test]
fn project2d_batch_mid_write_kill_rolls_back_exactly_and_idempotent() {
    let host = host::Host::create().expect("host");
    // Bounded retries only when the child finishes the commit before kill settles.
    let attempts = [
        ("batch_mid_0", SCENE_COUNT, PAD_LEN),
        ("batch_mid_1", SCENE_COUNT + 8, PAD_LEN + 32 * 1024),
        ("batch_mid_2", SCENE_COUNT + 16, PAD_LEN + 64 * 1024),
    ];
    let mut last = None;
    for (name, scenes, pad) in attempts {
        match run_mid_write_case(&host, name, scenes, pad) {
            Ok(()) => return,
            Err(err) => last = Some(err),
        }
    }
    panic!(
        "mid-write interrupt/recover failed after {} attempts: {:#}",
        attempts.len(),
        last.unwrap()
    );
}

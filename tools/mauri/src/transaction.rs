//! Atomic multi-file commits with a v1 JSON journal (interop with `file-transaction.mjs`).
//!
//! Callers must hold [`Project::lock`] for the whole `commit` or `recover` call. There is no
//! in-process serialization queue; cross-process exclusion uses the OS lock only.

use crate::common::sha as digest;
use crate::project::Project;
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;

const VERSION: u64 = 1;
const JOURNAL_REL: &str = ".engine-cache/file-transaction.journal";
#[cfg(test)]
const LOCK_REL: &str = ".engine-cache/mauri.lock";
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PATH_LEN: usize = 4096;
const MAX_JOURNAL_BYTES: usize = 32 * 1024 * 1024;

/// One file change in a commit batch.
pub struct Change {
    pub path: String,
    pub before: Option<Vec<u8>>,
    pub after: Option<Vec<u8>>,
}

/// Apply `changes` after validating disk matches `before` for every entry.
pub fn commit(p: &Project, changes: &[Change]) -> Result<Value> {
    assert_no_pending_journal(p)?;
    if changes.is_empty() {
        bail!("Expected nonempty changes");
    }

    let mut seen = HashSet::new();
    let mut paths = Vec::with_capacity(changes.len());

    // Reject aliases before comparing snapshots, even if the first spelling
    // is absent on a case-sensitive filesystem.
    for change in changes {
        validate_change(change)?;
        let canon = canonical_rel(&change.path).filter(|s| !s.is_empty());
        let path = match canon {
            Some(p) => p,
            None => {
                let _ = p.resolve(&change.path);
                bail!("Expected change path");
            }
        };
        let alias = fold_case_key(&path);
        if !seen.insert(alias) {
            bail!("Duplicate path: {}", change.path);
        }
        paths.push(path);
    }

    let mut plan = Vec::with_capacity(changes.len());
    for (change, path) in changes.iter().zip(paths) {
        let snap = snap_file(p, &path)?;
        match &change.before {
            None => {
                if !snap.absent {
                    bail!("Conflict: {path}");
                }
            }
            Some(expected) => {
                bound_bytes(expected, "before")?;
                if snap.absent || snap.bytes != *expected {
                    bail!("Conflict: {path}");
                }
            }
        }
        if let Some(after) = &change.after {
            bound_bytes(after, "after")?;
        }
        let meta = journal_entry_meta(change.before.as_deref(), change.after.as_deref())?;
        plan.push(PlanItem {
            path,
            before: change.before.clone(),
            after: change.after.clone(),
            meta,
        });
    }

    let mut journal = Journal {
        complete: false,
        written: Vec::new(),
        files: plan
            .iter()
            .map(|item| JournalFile {
                path: item.path.clone(),
                meta: item.meta.clone(),
            })
            .collect(),
    };
    write_journal(p, &journal)?;

    let apply = (|| -> Result<()> {
        for item in &plan {
            let unchanged = match (&item.before, &item.after) {
                (Some(b), Some(a)) => b == a,
                _ => false,
            };
            if !unchanged {
                if let Some(after) = &item.after {
                    p.write(&item.path, after)?;
                } else {
                    let abs = p.resolve(&item.path)?;
                    if abs.try_exists()? {
                        fs::remove_file(&abs)
                            .with_context(|| format!("remove {}", abs.display()))?;
                    }
                }
            }
            journal.written.push(item.path.clone());
            write_journal(p, &journal)?;
        }
        journal.complete = true;
        write_journal(p, &journal)?;
        clear_journal(p)?;
        Ok(())
    })();

    if let Err(error) = apply {
        let stuck = read_journal(p).ok().flatten();
        if let Some(stuck) = stuck.filter(|j| !j.complete) {
            let suffix = match apply_recovery(p, &stuck) {
                Ok(r) => recovery_outcome_message(&r.status),
                Err(_) => "recovery required",
            };
            bail!("{}; {suffix}", error);
        }
        return Err(error);
    }

    Ok(json!({
        "paths": plan.iter().map(|i| &i.path).collect::<Vec<_>>()
    }))
}

/// Classify on-disk state against the journal and roll back or clear when safe.
pub fn recover(p: &Project) -> Result<Value> {
    let journal = match read_journal(p)? {
        Some(j) => j,
        None => return Ok(json!({"status": "none", "paths": []})),
    };
    let result = apply_recovery(p, &journal)?;
    Ok(json!({
        "status": result.status,
        "paths": result.paths,
    }))
}

struct RecoveryResult {
    status: String,
    paths: Vec<String>,
}

struct PlanItem {
    path: String,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
    meta: EntryMeta,
}

#[derive(Clone)]
struct EntryMeta {
    before_absent: bool,
    before_b64: Option<String>,
    before_hash: Option<String>,
    after_absent: bool,
    after_hash: Option<String>,
}

struct JournalFile {
    path: String,
    meta: EntryMeta,
}

struct Journal {
    complete: bool,
    written: Vec<String>,
    files: Vec<JournalFile>,
}

struct Snap {
    absent: bool,
    bytes: Vec<u8>,
    hash: String,
}

struct FileState<'a> {
    f: &'a JournalFile,
    matches_before: bool,
    matches_after: bool,
}

fn normalize_rel(path: &str) -> String {
    path.replace('\\', "/")
}

fn canonical_rel(path: &str) -> Option<String> {
    let mut parts = Vec::new();
    let normalized = normalize_rel(path);
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if parts.is_empty() {
                return None;
            }
            parts.pop();
            continue;
        }
        parts.push(seg);
    }
    Some(parts.join("/"))
}

fn fold_case_key(path: &str) -> String {
    path.to_ascii_lowercase()
}

fn assert_user_path(path: &str) -> Result<()> {
    if path.split('/').any(|s| s == "..") {
        bail!("path traversal: {path}");
    }
    let path = path.trim_start_matches("./");
    if matches!(
        path,
        ".mauri2d/registry.lock.json" | ".mauri2d/registry.mjs"
    ) {
        return Ok(());
    }
    if let Some(key) = path
        .strip_prefix(".engine-cache/undo/")
        .and_then(|s| s.strip_suffix(".json"))
    {
        ensure!(
            key.len() == 64
                && key
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "Invalid checkpoint name"
        );
        return Ok(());
    }
    if let Some(alias) = path.strip_prefix(".engine-imports/") {
        if alias.ends_with(".json") && !alias.contains('/') {
            return crate::common::source_path(alias);
        }
    }
    if crate::common::source_path(path).is_err() {
        bail!("Reserved path: {path}");
    }
    Ok(())
}

fn bound_path(path: &str) -> Result<()> {
    if path.len() > MAX_PATH_LEN {
        bail!("path too long");
    }
    Ok(())
}

fn bound_bytes(bytes: &[u8], label: &str) -> Result<()> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        bail!("{label} exceeds 32 MiB");
    }
    Ok(())
}

fn validate_change(change: &Change) -> Result<()> {
    if change.path.is_empty() {
        bail!("Expected change path");
    }
    bound_path(&change.path)?;
    assert_user_path(&change.path)?;
    if change.before.is_none() && change.after.is_none() {
        bail!("Empty change: {}", change.path);
    }
    Ok(())
}

fn snap_file(p: &Project, rel: &str) -> Result<Snap> {
    bound_path(rel)?;
    let abs = p.resolve(rel)?;
    match abs.try_exists() {
        Ok(false) => Ok(Snap {
            absent: true,
            bytes: Vec::new(),
            hash: String::new(),
        }),
        Ok(true) => {
            let bytes = p.read(rel)?;
            Ok(Snap {
                absent: false,
                hash: digest(&bytes),
                bytes,
            })
        }
        Err(e) => Err(e.into()),
    }
}

fn journal_entry_meta(before: Option<&[u8]>, after: Option<&[u8]>) -> Result<EntryMeta> {
    let before_absent = before.is_none();
    let (before_b64, before_hash) = if before_absent {
        (None, None)
    } else {
        let b = before.unwrap();
        bound_bytes(b, "before")?;
        let h = digest(b);
        let b64 = B64.encode(b);
        (Some(b64), Some(h))
    };
    let after_absent = after.is_none();
    let after_hash = if after_absent {
        None
    } else {
        let a = after.unwrap();
        bound_bytes(a, "after")?;
        Some(digest(a))
    };
    Ok(EntryMeta {
        before_absent,
        before_b64,
        before_hash,
        after_absent,
        after_hash,
    })
}

fn before_bytes(entry: &JournalFile) -> Result<Option<Vec<u8>>> {
    if entry.meta.before_absent {
        return Ok(None);
    }
    let b64 = entry
        .meta
        .before_b64
        .as_deref()
        .context("Malformed journal")?;
    let bytes = B64
        .decode(b64.as_bytes())
        .map_err(|_| anyhow!("Malformed journal"))?;
    let hash = entry
        .meta
        .before_hash
        .as_deref()
        .context("Malformed journal")?;
    if digest(&bytes) != hash {
        bail!("Malformed journal");
    }
    bound_bytes(&bytes, "before")?;
    Ok(Some(bytes))
}

fn read_journal(p: &Project) -> Result<Option<Journal>> {
    let abs = p.resolve(JOURNAL_REL)?;
    if !abs.try_exists()? {
        return Ok(None);
    }
    let raw = match p.read(JOURNAL_REL) {
        Ok(b) => b,
        Err(_) => bail!("Malformed journal"),
    };
    if raw.len() > MAX_JOURNAL_BYTES {
        bail!("Malformed journal");
    }
    let text = std::str::from_utf8(&raw).map_err(|_| anyhow!("Malformed journal"))?;
    Ok(Some(parse_journal(text)?))
}

fn parse_journal(raw: &str) -> Result<Journal> {
    let doc: Value = serde_json::from_str(raw).map_err(|_| anyhow!("Malformed journal"))?;
    let obj = doc.as_object().context("Malformed journal")?;
    if obj.get("version").and_then(Value::as_u64) != Some(VERSION) {
        bail!("Malformed journal");
    }
    let complete = obj
        .get("complete")
        .and_then(Value::as_bool)
        .context("Malformed journal")?;
    let written = parse_string_array(obj.get("written"), "written")?;
    let files_val = obj.get("files").context("Malformed journal")?;
    let files_arr = files_val.as_array().context("Malformed journal")?;
    let mut files = Vec::with_capacity(files_arr.len());
    let mut seen = HashSet::new();
    if files_arr.is_empty() {
        bail!("Malformed journal");
    }
    for f in files_arr {
        let file = parse_journal_file(f)?;
        assert_user_path(&file.path)?;
        if !seen.insert(fold_case_key(&file.path)) {
            bail!("Duplicate path: {}", file.path);
        }
        before_bytes(&file)?;
        if let Some(hash) = &file.meta.after_hash {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("Malformed journal");
            }
        }
        files.push(file);
    }
    Ok(Journal {
        complete,
        written,
        files,
    })
}

fn parse_string_array(value: Option<&Value>, _ctx: &str) -> Result<Vec<String>> {
    let arr = value
        .context("Malformed journal")?
        .as_array()
        .context("Malformed journal")?;
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        let s = v.as_str().context("Malformed journal")?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn parse_journal_file(f: &Value) -> Result<JournalFile> {
    let obj = f.as_object().context("Malformed journal")?;
    let path = obj
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .context("Malformed journal")?;
    bound_path(path)?;
    let before_absent = obj
        .get("beforeAbsent")
        .and_then(Value::as_bool)
        .context("Malformed journal")?;
    let after_absent = obj
        .get("afterAbsent")
        .and_then(Value::as_bool)
        .context("Malformed journal")?;
    let before_b64 = json_opt_string(obj.get("beforeB64"));
    let before_hash = json_opt_string(obj.get("beforeHash"));
    let after_hash = json_opt_string(obj.get("afterHash"));
    if before_absent {
        if before_b64.is_some() || before_hash.is_some() {
            bail!("Malformed journal");
        }
    } else if before_b64.is_none() || before_hash.as_deref().filter(|s| !s.is_empty()).is_none() {
        bail!("Malformed journal");
    }
    if after_absent {
        if after_hash.is_some() {
            bail!("Malformed journal");
        }
    } else if after_hash.as_deref().filter(|s| !s.is_empty()).is_none() {
        bail!("Malformed journal");
    }
    Ok(JournalFile {
        path: path.to_string(),
        meta: EntryMeta {
            before_absent,
            before_b64,
            before_hash,
            after_absent,
            after_hash,
        },
    })
}

fn json_opt_string(v: Option<&Value>) -> Option<String> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}

fn journal_to_value(journal: &Journal) -> Result<Value> {
    let files: Vec<Value> = journal
        .files
        .iter()
        .map(|f| {
            let mut m = Map::new();
            m.insert("path".into(), json!(f.path));
            m.insert("beforeAbsent".into(), json!(f.meta.before_absent));
            m.insert(
                "beforeB64".into(),
                f.meta
                    .before_b64
                    .as_ref()
                    .map(|s| json!(s))
                    .unwrap_or(Value::Null),
            );
            m.insert(
                "beforeHash".into(),
                f.meta
                    .before_hash
                    .as_ref()
                    .map(|s| json!(s))
                    .unwrap_or(Value::Null),
            );
            m.insert("afterAbsent".into(), json!(f.meta.after_absent));
            m.insert(
                "afterHash".into(),
                f.meta
                    .after_hash
                    .as_ref()
                    .map(|s| json!(s))
                    .unwrap_or(Value::Null),
            );
            Value::Object(m)
        })
        .collect();
    Ok(json!({
        "version": VERSION,
        "complete": journal.complete,
        "written": journal.written,
        "files": files,
    }))
}

fn write_journal(p: &Project, journal: &Journal) -> Result<()> {
    let doc = journal_to_value(journal)?;
    let text = serde_json::to_string(&doc)?;
    if text.len() > MAX_JOURNAL_BYTES {
        bail!("journal too large");
    }
    p.write(JOURNAL_REL, text.as_bytes())
}

fn clear_journal(p: &Project) -> Result<()> {
    let abs = p.resolve(JOURNAL_REL)?;
    if abs.try_exists()? {
        fs::remove_file(&abs).with_context(|| format!("remove journal {}", abs.display()))?;
    }
    Ok(())
}

fn assert_no_pending_journal(p: &Project) -> Result<()> {
    let journal = match read_journal(p)? {
        Some(j) => j,
        None => return Ok(()),
    };
    if !journal.complete {
        bail!("Incomplete file transaction");
    }
    apply_recovery(p, &journal)?;
    Ok(())
}

fn classify_journal<'a>(p: &Project, journal: &'a Journal) -> Result<Vec<FileState<'a>>> {
    let mut states = Vec::with_capacity(journal.files.len());
    for f in &journal.files {
        let snap = snap_file(p, &f.path)?;
        let matches_before = if f.meta.before_absent {
            snap.absent
        } else {
            !snap.absent && snap.hash == f.meta.before_hash.as_deref().unwrap_or("")
        };
        let matches_after = if f.meta.after_absent {
            snap.absent
        } else {
            !snap.absent && snap.hash == f.meta.after_hash.as_deref().unwrap_or("")
        };
        if !matches_before && !matches_after {
            bail!("Divergence: {}", f.path);
        }
        states.push(FileState {
            f,
            matches_before,
            matches_after,
        });
    }
    Ok(states)
}

fn apply_recovery(p: &Project, journal: &Journal) -> Result<RecoveryResult> {
    let states = classify_journal(p, journal)?;
    let paths: Vec<String> = journal.files.iter().map(|f| f.path.clone()).collect();
    let all_before = states.iter().all(|s| s.matches_before);
    let all_after = states.iter().all(|s| s.matches_after);

    if all_after {
        clear_journal(p)?;
        return Ok(RecoveryResult {
            status: "completed".into(),
            paths,
        });
    }

    if journal.complete {
        if let Some(bad) = states.iter().find(|s| !s.matches_after) {
            bail!("Divergence: {}", bad.f.path);
        }
    }

    if all_before {
        clear_journal(p)?;
        return Ok(RecoveryResult {
            status: "aborted".into(),
            paths: Vec::new(),
        });
    }

    let mut rolled_back = Vec::new();
    for s in &states {
        if !s.matches_after {
            continue;
        }
        let prev = before_bytes(s.f)?;
        match prev {
            None => {
                let abs = p.resolve(&s.f.path)?;
                if abs.try_exists()? {
                    fs::remove_file(&abs).with_context(|| format!("remove {}", abs.display()))?;
                }
            }
            Some(bytes) => {
                p.write(&s.f.path, &bytes)?;
            }
        }
        rolled_back.push(s.f.path.clone());
    }
    clear_journal(p)?;
    Ok(RecoveryResult {
        status: "rolledBack".into(),
        paths: rolled_back,
    })
}

fn recovery_outcome_message(status: &str) -> &'static str {
    match status {
        "rolledBack" => "rolled back",
        "aborted" => "no changes",
        "completed" => "completed",
        _ => "recovery required",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = Project::open(dir.path()).expect("open");
        (dir, project)
    }

    fn hash(b: &[u8]) -> String {
        digest(b)
    }

    fn write_journal_raw(p: &Project, doc: &Value) {
        let text = serde_json::to_string(doc).unwrap();
        p.write(JOURNAL_REL, text.as_bytes()).unwrap();
    }

    #[test]
    fn commit_writes_and_clears_journal() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"one\n")?;
        p.write("scenes/b.txt", b"two\n")?;
        let out = commit(
            &p,
            &[
                Change {
                    path: "a.txt".into(),
                    before: Some(b"one\n".to_vec()),
                    after: Some(b"ONE\n".to_vec()),
                },
                Change {
                    path: "scenes/b.txt".into(),
                    before: Some(b"two\n".to_vec()),
                    after: Some(b"TWO\n".to_vec()),
                },
            ],
        )?;
        assert_eq!(out["paths"], json!(["a.txt", "scenes/b.txt"]));
        assert_eq!(p.read("a.txt")?, b"ONE\n");
        assert_eq!(p.read("scenes/b.txt")?, b"TWO\n");
        assert!(!p.resolve(JOURNAL_REL)?.try_exists()?);
        Ok(())
    }

    #[test]
    fn commit_conflict_before_mismatch() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"stale\n")?;
        let err = commit(
            &p,
            &[Change {
                path: "a.txt".into(),
                before: Some(b"one\n".to_vec()),
                after: Some(b"new\n".to_vec()),
            }],
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Conflict: a.txt");
        assert_eq!(p.read("a.txt")?, b"stale\n");
        Ok(())
    }

    #[test]
    fn recover_partial_rolled_back() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        let before_a = b"alpha\n";
        let before_b = b"beta\n";
        let after_a = b"ALPHA\n";
        p.write("a.txt", before_a)?;
        p.write("b.txt", before_b)?;
        write_journal_raw(
            &p,
            &json!({
                "version": 1,
                "complete": false,
                "written": ["a.txt"],
                "files": [
                    {
                        "path": "a.txt",
                        "beforeAbsent": false,
                        "beforeB64": B64.encode(before_a),
                        "beforeHash": hash(before_a),
                        "afterAbsent": false,
                        "afterHash": hash(after_a),
                    },
                    {
                        "path": "b.txt",
                        "beforeAbsent": false,
                        "beforeB64": B64.encode(before_b),
                        "beforeHash": hash(before_b),
                        "afterAbsent": false,
                        "afterHash": hash(b"BETA\n"),
                    }
                ]
            }),
        );
        p.write("a.txt", after_a)?;
        let out = recover(&p)?;
        assert_eq!(out["status"], "rolledBack");
        assert_eq!(out["paths"], json!(["a.txt"]));
        assert_eq!(p.read("a.txt")?, before_a);
        assert_eq!(p.read("b.txt")?, before_b);
        assert!(!p.resolve(JOURNAL_REL)?.try_exists()?);
        Ok(())
    }

    #[test]
    fn recover_completed_clears_journal() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        let bytes = b"done\n";
        p.write("x.txt", bytes)?;
        write_journal_raw(
            &p,
            &json!({
                "version": 1,
                "complete": true,
                "written": ["x.txt"],
                "files": [{
                    "path": "x.txt",
                    "beforeAbsent": false,
                    "beforeB64": B64.encode(b"old\n"),
                    "beforeHash": hash(b"old\n"),
                    "afterAbsent": false,
                    "afterHash": hash(bytes),
                }]
            }),
        );
        let out = recover(&p)?;
        assert_eq!(out["status"], "completed");
        assert_eq!(p.read("x.txt")?, bytes);
        assert!(!p.resolve(JOURNAL_REL)?.try_exists()?);
        Ok(())
    }

    #[test]
    fn recover_divergent_refuses_clobber() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"unexpected\n")?;
        write_journal_raw(
            &p,
            &json!({
                "version": 1,
                "complete": false,
                "written": [],
                "files": [{
                    "path": "a.txt",
                    "beforeAbsent": false,
                    "beforeB64": B64.encode(b"one\n"),
                    "beforeHash": hash(b"one\n"),
                    "afterAbsent": false,
                    "afterHash": hash(b"two\n"),
                }]
            }),
        );
        let err = recover(&p).unwrap_err();
        assert_eq!(err.to_string(), "Divergence: a.txt");
        assert!(p.resolve(JOURNAL_REL)?.try_exists()?);
        Ok(())
    }

    #[test]
    fn corrupt_journal_on_commit() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"x\n")?;
        p.write(JOURNAL_REL, b"{")?;
        let err = commit(
            &p,
            &[Change {
                path: "a.txt".into(),
                before: Some(b"x\n".to_vec()),
                after: Some(b"y\n".to_vec()),
            }],
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Malformed journal");
        Ok(())
    }

    #[test]
    fn replay_after_recovery() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"old\n")?;
        assert_eq!(recover(&p)?["status"], "none");
        commit(
            &p,
            &[Change {
                path: "a.txt".into(),
                before: Some(b"old\n".to_vec()),
                after: Some(b"new\n".to_vec()),
            }],
        )?;
        assert_eq!(p.read("a.txt")?, b"new\n");
        Ok(())
    }

    #[test]
    fn incomplete_journal_blocks_commit() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"x\n")?;
        write_journal_raw(
            &p,
            &json!({
                "version": 1,
                "complete": false,
                "written": [],
                "files": [{
                    "path": "a.txt",
                    "beforeAbsent": false,
                    "beforeB64": B64.encode(b"x\n"),
                    "beforeHash": hash(b"x\n"),
                    "afterAbsent": false,
                    "afterHash": hash(b"y\n"),
                }]
            }),
        );
        let err = commit(
            &p,
            &[Change {
                path: "a.txt".into(),
                before: Some(b"x\n".to_vec()),
                after: Some(b"z\n".to_vec()),
            }],
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Incomplete file transaction");
        recover(&p)?;
        commit(
            &p,
            &[Change {
                path: "a.txt".into(),
                before: Some(b"x\n".to_vec()),
                after: Some(b"z\n".to_vec()),
            }],
        )?;
        assert_eq!(p.read("a.txt")?, b"z\n");
        Ok(())
    }

    #[test]
    fn reserved_paths_and_duplicates() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"x\n")?;
        for path in [
            ".engine-cache/file-transaction.journal",
            LOCK_REL,
            ".engine-cache/./mauri.lock",
        ] {
            let err = commit(
                &p,
                &[Change {
                    path: path.into(),
                    before: None,
                    after: Some(b"bad\n".to_vec()),
                }],
            )
            .unwrap_err();
            assert!(err.to_string().starts_with("Reserved path: "), "{err}");
        }
        let err = commit(
            &p,
            &[
                Change {
                    path: "a.txt".into(),
                    before: Some(b"x\n".to_vec()),
                    after: Some(b"y\n".to_vec()),
                },
                Change {
                    path: "a.txt".into(),
                    before: Some(b"x\n".to_vec()),
                    after: Some(b"z\n".to_vec()),
                },
            ],
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Duplicate path: a.txt");

        let err = commit(
            &p,
            &[
                Change {
                    path: "a.txt".into(),
                    before: Some(b"x\n".to_vec()),
                    after: Some(b"y\n".to_vec()),
                },
                Change {
                    path: "./a.txt".into(),
                    before: Some(b"x\n".to_vec()),
                    after: Some(b"z\n".to_vec()),
                },
            ],
        )
        .unwrap_err();
        assert!(err.to_string().starts_with("Duplicate path:"));

        let err = commit(
            &p,
            &[
                Change {
                    path: "A.txt".into(),
                    before: Some(b"x\n".to_vec()),
                    after: Some(b"y\n".to_vec()),
                },
                Change {
                    path: "a.txt".into(),
                    before: Some(b"x\n".to_vec()),
                    after: Some(b"z\n".to_vec()),
                },
            ],
        )
        .unwrap_err();
        assert!(err.to_string().starts_with("Duplicate path:"));
        Ok(())
    }

    #[test]
    fn duplicate_case_paths_precede_first_entry_conflict() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        let changes = ["Conflict.txt", "conflict.txt"].map(|path| Change {
            path: path.into(),
            before: Some(b"missing".to_vec()),
            after: Some(b"new".to_vec()),
        });
        let err = commit(&p, &changes).unwrap_err();
        assert_eq!(err.to_string(), "Duplicate path: conflict.txt");
        assert!(!p.resolve("Conflict.txt")?.try_exists()?);
        assert!(!p.resolve("conflict.txt")?.try_exists()?);
        assert!(!p.resolve(JOURNAL_REL)?.try_exists()?);
        Ok(())
    }

    #[test]
    fn create_and_delete_null_before_after() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("gone.txt", b"bye\n")?;
        commit(
            &p,
            &[
                Change {
                    path: "new.txt".into(),
                    before: None,
                    after: Some(b"hi\n".to_vec()),
                },
                Change {
                    path: "gone.txt".into(),
                    before: Some(b"bye\n".to_vec()),
                    after: None,
                },
            ],
        )?;
        assert_eq!(p.read("new.txt")?, b"hi\n");
        assert!(!p.resolve("gone.txt")?.try_exists()?);
        Ok(())
    }

    #[test]
    fn recover_complete_flag_divergence() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"still-before\n")?;
        write_journal_raw(
            &p,
            &json!({
                "version": 1,
                "complete": true,
                "written": ["a.txt"],
                "files": [{
                    "path": "a.txt",
                    "beforeAbsent": false,
                    "beforeB64": B64.encode(b"still-before\n"),
                    "beforeHash": hash(b"still-before\n"),
                    "afterAbsent": false,
                    "afterHash": hash(b"after\n"),
                }]
            }),
        );
        let err = recover(&p).unwrap_err();
        assert_eq!(err.to_string(), "Divergence: a.txt");
        Ok(())
    }

    #[test]
    fn recover_aborted_all_before() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"alpha\n")?;
        write_journal_raw(
            &p,
            &json!({
                "version": 1,
                "complete": false,
                "written": [],
                "files": [{
                    "path": "a.txt",
                    "beforeAbsent": false,
                    "beforeB64": B64.encode(b"alpha\n"),
                    "beforeHash": hash(b"alpha\n"),
                    "afterAbsent": false,
                    "afterHash": hash(b"ALPHA\n"),
                }]
            }),
        );
        let out = recover(&p)?;
        assert_eq!(out["status"], "aborted");
        assert_eq!(out["paths"], json!([]));
        assert!(!p.resolve(JOURNAL_REL)?.try_exists()?);
        Ok(())
    }

    #[test]
    fn traversal_rejected() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        let err = commit(
            &p,
            &[Change {
                path: "../escape.txt".into(),
                before: None,
                after: Some(b"n\n".to_vec()),
            }],
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("traversal") || msg.contains("outside project"),
            "{msg}"
        );
        Ok(())
    }

    #[test]
    fn symlink_path_rejected() -> Result<()> {
        let (dir, p) = temp_project();
        let _lock = p.lock()?;
        #[cfg(unix)]
        {
            fs::create_dir(dir.path().join("link-dir")).unwrap();
            fs::write(dir.path().join("link-dir/secret"), b"s\n").unwrap();
            std::os::unix::fs::symlink("link-dir", dir.path().join("linked")).unwrap();
            p.write("a.txt", b"x\n")?;
            let err = commit(
                &p,
                &[Change {
                    path: "linked/secret".into(),
                    before: Some(b"s\n".to_vec()),
                    after: Some(b"t\n".to_vec()),
                }],
            )
            .unwrap_err();
            assert!(err.to_string().contains("symlink"));
        }
        #[cfg(not(unix))]
        {
            let _ = (dir, p);
        }
        Ok(())
    }

    #[test]
    fn before_hash_mismatch_corrupt_entry() -> Result<()> {
        let (_dir, p) = temp_project();
        let _lock = p.lock()?;
        p.write("a.txt", b"ALPHA\n")?;
        write_journal_raw(
            &p,
            &json!({
                "version": 1,
                "complete": false,
                "written": ["a.txt"],
                "files": [{
                    "path": "a.txt",
                    "beforeAbsent": false,
                    "beforeB64": B64.encode(b"alpha\n"),
                    "beforeHash": "deadbeef",
                    "afterAbsent": false,
                    "afterHash": hash(b"ALPHA\n"),
                }]
            }),
        );
        let err = recover(&p).unwrap_err();
        assert_eq!(err.to_string(), "Malformed journal");
        Ok(())
    }
}

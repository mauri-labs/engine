//! Bounded durable JSON checkpoints for native hosts.
//!
//! Each file is a JSON object with a top-level `u32` `revision`. Missing files
//! read as revision 0. Writers take a blocking exclusive lock on a sibling lock
//! file, reject a stale `expected` revision, and replace the checkpoint through
//! a same-directory temp file that is flushed and synced before rename.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const MAX_BYTES: usize = 1024 * 1024;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Load a checkpoint. `Ok(None)` means the file is absent.
pub fn read(path: &Path) -> Result<Option<String>, String> {
    let parent = parent_dir(path);
    if !parent.exists() {
        return Ok(None);
    }
    let _guard = lock_exclusive(path)?;
    read_locked(path)
}

/// Replace a checkpoint when the on-disk revision equals `expected`.
///
/// `text` must be a JSON object whose top-level `revision` is greater than
/// `expected`. The previous file is left untouched if any step fails.
pub fn commit(path: &Path, expected: u32, text: &str) -> Result<(), String> {
    if text.len() > MAX_BYTES {
        return Err("checkpoint exceeds 1 MiB".into());
    }
    let new_revision = parse_revision(text)?;
    if new_revision <= expected {
        return Err("new revision must be greater than expected".into());
    }

    let parent = parent_dir(path);
    fs::create_dir_all(parent).map_err(|e| format!("create checkpoint directory: {e}"))?;
    let _guard = lock_exclusive(path)?;

    let current = match read_bounded(path) {
        Ok(None) => 0,
        Ok(Some(previous)) => {
            parse_revision(&previous).map_err(|_| "malformed previous revision".to_string())?
        }
        Err(err) => return Err(err),
    };
    if current != expected {
        return Err(format!(
            "stale checkpoint revision: disk {current}, expected {expected}"
        ));
    }

    atomic_write(path, text)
}

fn read_locked(path: &Path) -> Result<Option<String>, String> {
    match read_bounded(path)? {
        None => Ok(None),
        Some(text) => {
            parse_revision(&text)?;
            Ok(Some(text))
        }
    }
}

fn read_bounded(path: &Path) -> Result<Option<String>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("open checkpoint: {e}")),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("checkpoint metadata: {e}"))?;
    if !meta.is_file() {
        return Err("checkpoint path is not a file".into());
    }
    if meta.len() > MAX_BYTES as u64 {
        return Err("checkpoint exceeds 1 MiB".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read checkpoint: {e}"))?;
    if bytes.len() > MAX_BYTES {
        return Err("checkpoint exceeds 1 MiB".into());
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| "checkpoint is not UTF-8".into())
}

fn atomic_write(path: &Path, text: &str) -> Result<(), String> {
    let parent = parent_dir(path);
    let (tmp, mut file) = create_temp(parent, path)?;
    let result = (|| {
        file.write_all(text.as_bytes())
            .map_err(|e| format!("write checkpoint temp: {e}"))?;
        file.flush()
            .map_err(|e| format!("flush checkpoint temp: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("sync checkpoint temp: {e}"))?;
        drop(file);
        fs::rename(&tmp, path).map_err(|e| format!("replace checkpoint: {e}"))?;
        sync_parent(parent);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn create_temp(parent: &Path, dest: &Path) -> Result<(PathBuf, File), String> {
    let stem = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("checkpoint");
    for _ in 0..64 {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{stem}.pending-{}-{id}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create checkpoint temp: {e}")),
        }
    }
    Err("could not allocate checkpoint temp file".into())
}

struct FileLock {
    _file: File,
}

fn lock_exclusive(path: &Path) -> Result<FileLock, String> {
    let lock_path = lock_path(path);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("open checkpoint lock: {e}"))?;
    file.lock().map_err(|e| format!("lock checkpoint: {e}"))?;
    Ok(FileLock { _file: file })
}

fn lock_path(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".lock");
    PathBuf::from(lock)
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn sync_parent(parent: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = parent;
}

fn parse_revision(text: &str) -> Result<u32, String> {
    #[derive(serde::Deserialize)]
    struct Header {
        revision: u32,
    }
    serde_json::from_str::<Header>(text)
        .map(|h| h.revision)
        .map_err(|_| "malformed checkpoint revision".into())
}

#[cfg(test)]
mod tests {
    use super::{commit, lock_path, read, MAX_BYTES};
    use std::{
        fs,
        path::PathBuf,
        sync::{
            atomic::{AtomicU64, Ordering},
            Arc, Barrier,
        },
        thread,
    };

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    fn scratch() -> PathBuf {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "persist-atomic-{}-{}-{}",
            std::process::id(),
            id,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn checkpoint(dir: &std::path::Path) -> PathBuf {
        dir.join("world.json")
    }

    #[test]
    fn missing_reads_none_and_first_commit_starts_from_zero() {
        let dir = scratch();
        let path = checkpoint(&dir);
        assert_eq!(read(&path).unwrap(), None);
        commit(&path, 0, r#"{"revision":1,"hp":3}"#).unwrap();
        assert_eq!(
            read(&path).unwrap().as_deref(),
            Some(r#"{"revision":1,"hp":3}"#)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_stale_writers_and_non_increasing_revision() {
        let dir = scratch();
        let path = checkpoint(&dir);
        commit(&path, 0, r#"{"revision":1,"v":1}"#).unwrap();
        let stale = commit(&path, 0, r#"{"revision":2,"v":2}"#).unwrap_err();
        assert!(stale.contains("stale"), "{stale}");
        let same = commit(&path, 1, r#"{"revision":1,"v":3}"#).unwrap_err();
        assert!(same.contains("greater"), "{same}");
        assert_eq!(
            read(&path).unwrap().as_deref(),
            Some(r#"{"revision":1,"v":1}"#)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_commits_lose_no_update() {
        let dir = scratch();
        let path = checkpoint(&dir);
        commit(&path, 0, r#"{"revision":1,"owner":"start"}"#).unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for owner in ["left", "right"] {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                commit(&path, 1, &format!(r#"{{"revision":2,"owner":"{owner}"}}"#))
            }));
        }

        let mut ok = 0;
        let mut stale = 0;
        for handle in handles {
            match handle.join().unwrap() {
                Ok(()) => ok += 1,
                Err(err) if err.contains("stale") => stale += 1,
                Err(err) => panic!("unexpected error: {err}"),
            }
        }
        assert_eq!(ok, 1);
        assert_eq!(stale, 1);
        let stored = read(&path).unwrap().unwrap();
        assert!(
            stored == r#"{"revision":2,"owner":"left"}"#
                || stored == r#"{"revision":2,"owner":"right"}"#,
            "{stored}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn interrupted_temp_leaves_previous_checkpoint() {
        let dir = scratch();
        let path = checkpoint(&dir);
        commit(&path, 0, r#"{"revision":1,"keep":true}"#).unwrap();
        let leftover = dir.join(".world.json.pending-interrupted");
        fs::write(&leftover, br#"{"revision":9,"partial":"#).unwrap();
        assert_eq!(
            read(&path).unwrap().as_deref(),
            Some(r#"{"revision":1,"keep":true}"#)
        );
        commit(&path, 1, r#"{"revision":2,"keep":true}"#).unwrap();
        assert_eq!(
            read(&path).unwrap().as_deref(),
            Some(r#"{"revision":2,"keep":true}"#)
        );
        assert!(path.is_file());
        assert!(lock_path(&path).is_file());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn bounds_reject_oversize_without_truncating() {
        let dir = scratch();
        let path = checkpoint(&dir);
        commit(&path, 0, r#"{"revision":1,"ok":true}"#).unwrap();

        let prefix = r#"{"revision":2,"pad":""#;
        let suffix = r#""}"#;
        let pad = "a".repeat(MAX_BYTES);
        let huge = format!("{prefix}{pad}{suffix}");
        assert!(huge.len() > MAX_BYTES);
        let err = commit(&path, 1, &huge).unwrap_err();
        assert!(err.contains("1 MiB"), "{err}");
        assert_eq!(
            read(&path).unwrap().as_deref(),
            Some(r#"{"revision":1,"ok":true}"#)
        );

        fs::write(&path, vec![b'x'; MAX_BYTES + 1]).unwrap();
        let read_err = read(&path).unwrap_err();
        assert!(read_err.contains("1 MiB"), "{read_err}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupted_previous_revision_is_rejected() {
        let dir = scratch();
        let path = checkpoint(&dir);
        fs::write(&path, "{not-json").unwrap();
        let read_err = read(&path).unwrap_err();
        assert!(read_err.contains("malformed"), "{read_err}");
        let commit_err = commit(&path, 0, r#"{"revision":1}"#).unwrap_err();
        assert!(
            commit_err.contains("malformed previous revision"),
            "{commit_err}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "{not-json");

        fs::write(&path, r#"{"state":{"revision":4}}"#).unwrap();
        let nested = commit(&path, 0, r#"{"revision":1}"#).unwrap_err();
        assert!(nested.contains("malformed previous revision"), "{nested}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            r#"{"state":{"revision":4}}"#
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_parent_reads_none_and_commit_creates_directory() {
        let dir = scratch();
        let path = dir.join("nested").join("slots-v1.json");
        assert_eq!(read(&path).unwrap(), None);
        commit(
            &path,
            0,
            r#"{"format":1,"owner":"guest","game":"studio.demo","world":"local","profile":"default","revision":1,"base":0,"slots":[{"kind":"world","slot":"campaign","schema":1,"json":{"level":1}}]}"#,
        )
        .unwrap();
        let stored = read(&path).unwrap().unwrap();
        assert!(stored.contains(r#""revision":1"#), "{stored}");
        assert!(stored.contains(r#""slot":"campaign""#), "{stored}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pretty_envelope_keeps_top_level_revision() {
        let dir = scratch();
        let path = checkpoint(&dir);
        let text =
            "{\n  \"owner\": \"guest\",\n  \"revision\": 1,\n  \"note\": \"\\uD83D\\uDE00\"\n}\n";
        commit(&path, 0, text).unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some(text));
        let _ = fs::remove_dir_all(dir);
    }
}

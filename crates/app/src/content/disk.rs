//! Native public package install: digest-addressed blocks, signed catalogs, atomic pointers.

use super::catalog::{digest, verify, Block, File, Selection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File as FsFile, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_CATALOG_JSON: usize = 4 * 1024 * 1024;
const SIGNATURE_BYTES: usize = 64;
const CHUNK_BYTES: usize = 1_048_576;
const MAX_IDS: usize = 256;
const MAX_POINTER_BYTES: usize = 32 * 1024 * 1024;
const MAX_HASHES: usize = 262_145;
const LOCK_NAME: &str = "install.lock";
const BLOCKS_DIR: &str = "blocks";
const PACKAGES_DIR: &str = "packages";

fn fail(message: impl Into<String>) -> String {
    message.into()
}

fn io_err(error: std::io::Error) -> String {
    error.to_string()
}

fn held_roots() -> &'static Mutex<HashSet<PathBuf>> {
    static HELD: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashSet::new()))
}

struct WriteGuard {
    _file: FsFile,
    key: PathBuf,
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        if let Ok(mut held) = held_roots().lock() {
            held.remove(&self.key);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Pointer {
    version: String,
    fingerprint: String,
    hashes: Vec<String>,
}

/// Active public installation. `load` reads only the selected generation.
#[derive(Debug)]
pub struct Installed {
    root: PathBuf,
    id: String,
    version: String,
    hashes: Vec<String>,
    files: BTreeMap<String, File>,
    subset: bool,
}

/// Scope immutable package versions to one publisher trust root.
pub fn publisher_root(parent: &Path, key: &[u8; 32]) -> PathBuf {
    parent.join(digest(key))
}

#[test]
fn rotated_key_cannot_mutate_or_read_the_previous_namespace() {
    let a = publisher_root(Path::new("updates"), &[1; 32]);
    let b = publisher_root(Path::new("updates"), &[2; 32]);
    assert_ne!(a, b);
    assert_eq!(publisher_root(Path::new("updates"), &[1; 32]), a);
}

fn token_ok(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'_' || *b == b'-')
}

fn hash_ok(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn version_parts(value: &str) -> Option<Vec<u64>> {
    if value.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for part in value.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        parts.push(part.parse().ok()?);
    }
    Some(parts)
}

fn is_older(next: &str, current: &str) -> bool {
    if next == current {
        return false;
    }
    match (version_parts(next), version_parts(current)) {
        (Some(a), Some(b)) => {
            let n = a.len().max(b.len());
            for i in 0..n {
                let x = *a.get(i).unwrap_or(&0);
                let y = *b.get(i).unwrap_or(&0);
                if x < y {
                    return true;
                }
                if x > y {
                    return false;
                }
            }
            false
        }
        _ => next < current,
    }
}

fn is_symlink(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_symlink()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_err(error)),
    }
}

fn reject_symlink(path: &Path) -> Result<(), String> {
    if is_symlink(path)? {
        return Err(fail("Symlink rejected"));
    }
    Ok(())
}

fn ensure_dir(path: &Path) -> Result<(), String> {
    reject_symlink(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(fail("Symlink rejected"));
            }
            if !meta.is_dir() {
                return Err(fail("Expected directory"));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(io_err)?;
            reject_symlink(path)?;
            let meta = fs::symlink_metadata(path).map_err(io_err)?;
            if !meta.is_dir() {
                return Err(fail("Expected directory"));
            }
            Ok(())
        }
        Err(error) => Err(io_err(error)),
    }
}

fn ensure_root(root: &Path) -> Result<PathBuf, String> {
    if root.as_os_str().is_empty() {
        return Err(fail("Invalid root"));
    }
    if root
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(fail("Path traversal rejected"));
    }
    reject_symlink(root)?;
    if !root.exists() {
        if let Some(parent) = root.parent() {
            if !parent.as_os_str().is_empty() {
                reject_symlink(parent)?;
            }
        }
        fs::create_dir_all(root).map_err(io_err)?;
    }
    reject_symlink(root)?;
    let meta = fs::symlink_metadata(root).map_err(io_err)?;
    if !meta.is_dir() {
        return Err(fail("Expected directory"));
    }
    Ok(root.to_path_buf())
}

fn package_dir(root: &Path, id: &str) -> Result<PathBuf, String> {
    if !token_ok(id) {
        return Err(fail("Invalid catalog id"));
    }
    let packages = root.join(PACKAGES_DIR);
    ensure_dir(&packages)?;
    let dir = packages.join(id);
    ensure_dir(&dir)?;
    Ok(dir)
}

fn block_path(root: &Path, hash: &str) -> Result<PathBuf, String> {
    if !hash_ok(hash) {
        return Err(fail("Invalid hash"));
    }
    let blocks = root.join(BLOCKS_DIR);
    reject_symlink(&blocks)?;
    Ok(blocks.join(hash))
}

fn pointer_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|value| value.to_os_string())
        .unwrap_or_default();
    name.push(".bak");
    path.with_file_name(name)
}

fn recover_pointer(path: &Path) -> Result<(), String> {
    reject_symlink(path)?;
    let backup = backup_path(path);
    reject_symlink(&backup)?;
    if !path.exists() && backup.exists() {
        fs::rename(&backup, path).map_err(io_err)?;
    }
    Ok(())
}

fn read_exact_file(path: &Path, expected: usize, max: usize) -> Result<Vec<u8>, String> {
    if expected > max {
        return Err(fail("Read exceeds size limit"));
    }
    reject_symlink(path)?;
    let meta = fs::symlink_metadata(path).map_err(io_err)?;
    if meta.file_type().is_symlink() {
        return Err(fail("Symlink rejected"));
    }
    if !meta.is_file() {
        return Err(fail("Expected file"));
    }
    if meta.len() != expected as u64 {
        return Err(fail("Block size mismatch"));
    }
    let mut file = FsFile::open(path).map_err(io_err)?;
    let opened = file.metadata().map_err(io_err)?;
    if opened.len() != expected as u64 {
        return Err(fail("Block size mismatch"));
    }
    let mut buf = vec![0u8; expected];
    file.read_exact(&mut buf).map_err(io_err)?;
    let mut extra = [0u8; 1];
    if file.read(&mut extra).map_err(io_err)? != 0 {
        return Err(fail("Block size mismatch"));
    }
    Ok(buf)
}

fn read_bounded_file(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    reject_symlink(path)?;
    let meta = fs::symlink_metadata(path).map_err(io_err)?;
    if meta.file_type().is_symlink() {
        return Err(fail("Symlink rejected"));
    }
    if !meta.is_file() {
        return Err(fail("Expected file"));
    }
    if meta.len() > max as u64 {
        return Err(fail("Read exceeds size limit"));
    }
    let expected = usize::try_from(meta.len()).map_err(|_| fail("Read exceeds size limit"))?;
    read_exact_file(path, expected, max)
}

fn read_pointer(path: &Path) -> Result<Option<Pointer>, String> {
    recover_pointer(path)?;
    if !path.exists() {
        return Ok(None);
    }
    let bytes = read_bounded_file(path, MAX_POINTER_BYTES)?;
    let pointer: Pointer = serde_json::from_slice(&bytes).map_err(|_| fail("Invalid pointer"))?;
    validate_pointer(&pointer)?;
    Ok(Some(pointer))
}

fn validate_pointer(pointer: &Pointer) -> Result<(), String> {
    if pointer.version.is_empty() || pointer.version.len() > 64 {
        return Err(fail("Invalid pointer"));
    }
    if !hash_ok(&pointer.fingerprint) {
        return Err(fail("Invalid pointer"));
    }
    if pointer.hashes.is_empty()
        || pointer.hashes.len() > MAX_HASHES
        || pointer.hashes[0] != pointer.fingerprint
    {
        return Err(fail("Invalid pointer"));
    }
    let mut seen = HashSet::new();
    for hash in &pointer.hashes {
        if !hash_ok(hash) || !seen.insert(hash) {
            return Err(fail("Invalid pointer"));
        }
    }
    Ok(())
}

fn sync_dir(path: &Path) {
    if let Ok(dir) = FsFile::open(path) {
        let _ = dir.sync_all();
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    reject_symlink(path)?;
    let parent = path.parent().ok_or_else(|| fail("Invalid path"))?;
    reject_symlink(parent)?;
    let tmp = parent.join(format!(
        ".pending-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(io_err)?;
        file.write_all(bytes).map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
        drop(file);
        match fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(_) if path.exists() => {
                reject_symlink(path)?;
                let backup = backup_path(path);
                let _ = fs::remove_file(&backup);
                fs::rename(path, &backup).map_err(io_err)?;
                match fs::rename(&tmp, path) {
                    Ok(()) => {
                        let _ = fs::remove_file(&backup);
                        Ok(())
                    }
                    Err(error) => {
                        let _ = fs::rename(&backup, path);
                        Err(io_err(error))
                    }
                }
            }
            Err(error) => Err(io_err(error)),
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    if result.is_ok() {
        sync_dir(parent);
    }
    result
}

fn write_pointer(path: &Path, pointer: &Pointer) -> Result<(), String> {
    validate_pointer(pointer)?;
    let bytes = serde_json::to_vec(pointer).map_err(|_| fail("Invalid pointer"))?;
    if bytes.len() > MAX_POINTER_BYTES {
        return Err(fail("Invalid pointer"));
    }
    atomic_write(path, &bytes)
}

fn remove_pointer(path: &Path) -> Result<(), String> {
    reject_symlink(path)?;
    if path.exists() {
        fs::remove_file(path).map_err(io_err)?;
    }
    let backup = backup_path(path);
    if backup.exists() {
        reject_symlink(&backup)?;
        fs::remove_file(&backup).map_err(io_err)?;
    }
    Ok(())
}

fn acquire_lock(root: &Path) -> Result<WriteGuard, String> {
    let key = root.to_path_buf();
    {
        let mut held = held_roots()
            .lock()
            .map_err(|_| fail("File transaction in progress"))?;
        if !held.insert(key.clone()) {
            return Err(fail("File transaction in progress"));
        }
    }
    let lock_path = root.join(LOCK_NAME);
    let setup = (|| {
        reject_symlink(&lock_path)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(io_err)?;
        reject_symlink(&lock_path)?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => Err(fail("File transaction in progress")),
            Err(std::fs::TryLockError::Error(error)) => Err(io_err(error)),
        }
    })();
    match setup {
        Ok(file) => Ok(WriteGuard { _file: file, key }),
        Err(error) => {
            if let Ok(mut held) = held_roots().lock() {
                held.remove(&key);
            }
            Err(error)
        }
    }
}

fn collect_blocks(selection: &Selection) -> Result<BTreeMap<String, usize>, String> {
    let mut blocks = BTreeMap::new();
    for file in selection.files.values() {
        if file.blocks.is_empty() {
            return Err(fail("Invalid chunks"));
        }
        let mut sum = 0usize;
        for block in &file.blocks {
            if !hash_ok(&block.sha256) || block.bytes > CHUNK_BYTES {
                return Err(fail("Invalid chunks"));
            }
            sum = sum
                .checked_add(block.bytes)
                .ok_or_else(|| fail("Invalid chunks"))?;
            match blocks.get(&block.sha256) {
                Some(prev) if *prev != block.bytes => {
                    return Err(fail("Conflicting block size"));
                }
                Some(_) => {}
                None => {
                    blocks.insert(block.sha256.clone(), block.bytes);
                }
            }
        }
        if sum != file.bytes {
            return Err(fail("Chunk bytes mismatch"));
        }
    }
    Ok(blocks)
}

fn selection_hashes(fingerprint: &str, blocks: &BTreeMap<String, usize>) -> Vec<String> {
    let mut hashes = Vec::with_capacity(1 + blocks.len());
    hashes.push(fingerprint.to_string());
    hashes.extend(blocks.keys().cloned());
    hashes
}

fn descriptor_bytes(catalog: &[u8], sig: &[u8]) -> Result<Vec<u8>, String> {
    if catalog.is_empty() || catalog.len() > MAX_CATALOG_JSON {
        return Err(fail("Catalog exceeds size limit"));
    }
    if sig.len() != SIGNATURE_BYTES {
        return Err(fail("Invalid signature"));
    }
    let mut out = Vec::with_capacity(SIGNATURE_BYTES + catalog.len());
    out.extend_from_slice(sig);
    out.extend_from_slice(catalog);
    Ok(out)
}

fn split_descriptor(bytes: &[u8]) -> Result<(&[u8], &[u8]), String> {
    if bytes.len() <= SIGNATURE_BYTES {
        return Err(fail("Missing catalog"));
    }
    Ok((&bytes[SIGNATURE_BYTES..], &bytes[..SIGNATURE_BYTES]))
}

fn read_block(root: &Path, hash: &str, expected: usize) -> Result<Vec<u8>, String> {
    let path = block_path(root, hash)?;
    if !path.exists() {
        return Err(fail("Missing block"));
    }
    let data = read_exact_file(
        &path,
        expected,
        CHUNK_BYTES.max(SIGNATURE_BYTES + MAX_CATALOG_JSON),
    )?;
    if digest(&data) != hash {
        return Err(fail("Block hash mismatch"));
    }
    Ok(data)
}

fn cached_block(root: &Path, hash: &str, expected: usize) -> Result<Option<Vec<u8>>, String> {
    let path = block_path(root, hash)?;
    if !path.exists() {
        return Ok(None);
    }
    match read_block(root, hash, expected) {
        Ok(data) => Ok(Some(data)),
        Err(_) => Ok(None),
    }
}

fn put_block(root: &Path, hash: &str, data: &[u8]) -> Result<(), String> {
    if digest(data) != hash {
        return Err(fail("Block hash mismatch"));
    }
    let blocks = root.join(BLOCKS_DIR);
    ensure_dir(&blocks)?;
    let path = block_path(root, hash)?;
    if path.exists() {
        reject_symlink(&path)?;
        if let Ok(existing) = read_block(root, hash, data.len()) {
            if existing == data {
                return Ok(());
            }
        }
    }
    atomic_write(&path, data)
}

fn strict_hash_superset(requested: &[String], active: &[String]) -> bool {
    requested.len() > active.len() && requested.first() == active.first() && {
        let have: HashSet<_> = requested.iter().collect();
        active.iter().all(|hash| have.contains(hash))
    }
}

fn load_verified(
    root: &Path,
    id: &str,
    key: &[u8; 32],
    features: &[&str],
    ids: &[&str],
    pointer: &Pointer,
) -> Result<(Selection, bool), String> {
    let descriptor_len_limit = SIGNATURE_BYTES + MAX_CATALOG_JSON;
    let path = block_path(root, &pointer.fingerprint)?;
    reject_symlink(&path)?;
    if !path.exists() {
        return Err(fail("Missing catalog"));
    }
    let meta = fs::symlink_metadata(&path).map_err(io_err)?;
    if meta.len() as usize > descriptor_len_limit || meta.len() <= SIGNATURE_BYTES as u64 {
        return Err(fail("Catalog exceeds size limit"));
    }
    let descriptor = read_block(root, &pointer.fingerprint, meta.len() as usize)?;
    let (catalog, sig) = split_descriptor(&descriptor)?;
    let selection = verify(catalog, sig, key, features, ids)?;
    if selection.id != id {
        return Err(fail("Wrong catalog"));
    }
    if selection.version != pointer.version {
        return Err(fail("Mixed versions rejected"));
    }
    let blocks = collect_blocks(&selection)?;
    let expected = selection_hashes(&pointer.fingerprint, &blocks);
    let subset = expected != pointer.hashes;
    if subset && !strict_hash_superset(&pointer.hashes, &expected) {
        return Err(fail("Missing coverage"));
    }
    for (hash, bytes) in blocks {
        read_block(root, &hash, bytes)?;
    }
    Ok((selection, subset))
}

fn parse_load_key(relative: &str) -> Result<(&str, Option<(usize, usize)>), String> {
    if relative.is_empty() || relative.contains('\0') || relative.contains('\\') {
        return Err(fail("Unsafe path"));
    }
    if relative.starts_with('/')
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        // ranges are checked after the split; path traversal is always rejected
        if !relative.contains('#') {
            return Err(fail("Unsafe path"));
        }
    }
    let mark = relative.find('#');
    let (path, range) = match mark {
        None => (relative, None),
        Some(index) => {
            if relative[index + 1..].contains('#') {
                return Err(fail("Invalid range"));
            }
            let path = &relative[..index];
            let fragment = &relative[index + 1..];
            let Some((left, right)) = fragment.split_once(':') else {
                return Err(fail("Invalid range"));
            };
            if !range_token(left) || !range_token(right) {
                return Err(fail("Invalid range"));
            }
            let offset = left.parse::<usize>().map_err(|_| fail("Invalid range"))?;
            let size = right.parse::<usize>().map_err(|_| fail("Invalid range"))?;
            (path, Some((offset, size)))
        }
    };
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(fail("Unsafe path"));
    }
    Ok((path, range))
}

fn range_token(value: &str) -> bool {
    if value == "0" {
        return true;
    }
    let bytes = value.as_bytes();
    !bytes.is_empty() && bytes[0] != b'0' && bytes.iter().all(|b| b.is_ascii_digit())
}

fn active_matches(root: &Path, id: &str, version: &str, hashes: &[String]) -> Result<(), String> {
    let dir = root.join(PACKAGES_DIR).join(id);
    reject_symlink(&dir)?;
    let active = read_pointer(&pointer_path(&dir, "active"))?;
    match active {
        Some(pointer) if pointer.version == version && pointer.hashes == hashes => Ok(()),
        _ => Err(fail("Inactive installation")),
    }
}

/// Install or reopen a signed public catalog under `root`.
/// `update` is `Some((catalog, signature))` or `None` for verified offline reopen.
/// Same-version online updates may extend the selected closure only when the
/// signed descriptor fingerprint is unchanged and the requested blocks are a
/// strict superset of the active pins. Offline reopen of a covered subset keeps
/// the existing pins and never calls `read`.
pub fn install(
    root: &Path,
    id: &str,
    key: &[u8; 32],
    features: &[&str],
    ids: &[&str],
    update: Option<(&[u8], &[u8])>,
    mut read: impl FnMut(&str, usize) -> Result<Vec<u8>, String>,
) -> Result<Installed, String> {
    if !token_ok(id) {
        return Err(fail("Invalid catalog id"));
    }
    if ids.is_empty() || ids.len() > MAX_IDS {
        return Err(fail("Invalid ids"));
    }
    let root = ensure_root(root)?;
    let _guard = acquire_lock(&root)?;
    let dir = package_dir(&root, id)?;
    let active_path = pointer_path(&dir, "active");
    let confirmed_path = pointer_path(&dir, "confirmed");
    let current = read_pointer(&active_path)?;
    read_pointer(&confirmed_path)?;

    let (selection, pointer, subset) = match update {
        None => {
            let pointer = current.ok_or_else(|| fail("No installed catalog"))?;
            let (selection, subset) = load_verified(&root, id, key, features, ids, &pointer)?;
            (selection, pointer, subset)
        }
        Some((catalog, sig)) => {
            let selection = verify(catalog, sig, key, features, ids)?;
            if selection.id != id {
                return Err(fail("Wrong catalog"));
            }
            if let Some(active) = &current {
                if is_older(&selection.version, &active.version) {
                    return Err(fail("Catalog downgrade rejected"));
                }
            }
            let descriptor = descriptor_bytes(catalog, sig)?;
            let fingerprint = digest(&descriptor);
            let blocks = collect_blocks(&selection)?;
            let hashes = selection_hashes(&fingerprint, &blocks);
            if current.as_ref().is_some_and(|active| {
                active.version == selection.version
                    && (active.fingerprint != fingerprint
                        || (active.hashes != hashes
                            && !strict_hash_superset(&hashes, &active.hashes)))
            }) {
                return Err(fail("Immutable installation changed"));
            }
            if cached_block(&root, &fingerprint, descriptor.len())?.is_none() {
                put_block(&root, &fingerprint, &descriptor)?;
            } else {
                let stored = read_block(&root, &fingerprint, descriptor.len())?;
                if stored != descriptor {
                    return Err(fail("Block hash mismatch"));
                }
            }
            for (hash, bytes) in &blocks {
                if cached_block(&root, hash, *bytes)?.is_some() {
                    continue;
                }
                let fetched = read(hash, *bytes)?;
                if fetched.len() != *bytes {
                    return Err(fail("Block size mismatch"));
                }
                if digest(&fetched) != *hash {
                    return Err(fail("Block hash mismatch"));
                }
                put_block(&root, hash, &fetched)?;
            }
            read_block(&root, &fingerprint, descriptor.len())?;
            for (hash, bytes) in &blocks {
                read_block(&root, hash, *bytes)?;
            }
            let pointer = Pointer {
                version: selection.version.clone(),
                fingerprint,
                hashes,
            };
            if current.as_ref() != Some(&pointer) {
                write_pointer(&active_path, &pointer)?;
            }
            (selection, pointer, false)
        }
    };

    Ok(Installed {
        root,
        id: id.to_string(),
        version: pointer.version,
        hashes: pointer.hashes,
        files: selection.files,
        subset,
    })
}

impl Installed {
    /// Stable digest of only the selected logical paths and their contents.
    /// Ignore transport chunking, packing order and unrelated package updates.
    pub fn fingerprint(&self) -> String {
        let mut fields = Vec::new();
        for (path, file) in &self.files {
            fields.extend((path.len() as u32).to_be_bytes());
            fields.extend(path.as_bytes());
            fields.extend(file.sha256.as_bytes());
        }
        digest(&fields)
    }

    /// Signed paths in lexical order, including the selected dependencies.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// Load a selected file or `path#offset:size`, hashing only intersecting blocks.
    pub fn load(&self, relative: &str) -> Result<Vec<u8>, String> {
        let (path, range) = parse_load_key(relative)?;
        let file = self
            .files
            .get(path)
            .ok_or_else(|| fail(format!("Unknown key {path}")))?;
        let begin = range.map(|item| item.0).unwrap_or(0);
        let size = range.map(|item| item.1).unwrap_or(file.bytes);
        let end = begin
            .checked_add(size)
            .ok_or_else(|| fail("Invalid range"))?;
        if range.is_some() && size == 0 {
            return Err(fail("Invalid range"));
        }
        if end > file.bytes {
            return Err(fail("Invalid range"));
        }
        active_matches(&self.root, &self.id, &self.version, &self.hashes)?;
        let mut output = vec![0u8; end - begin];
        let mut cursor = 0usize;
        for Block { bytes, sha256 } in &file.blocks {
            if cursor >= end {
                break;
            }
            let next = cursor
                .checked_add(*bytes)
                .ok_or_else(|| fail("Invalid chunks"))?;
            if next > begin {
                let data = read_block(&self.root, sha256, *bytes)?;
                let left = cursor.max(begin);
                let right = next.min(end);
                output[left - begin..right - begin]
                    .copy_from_slice(&data[left - cursor..right - cursor]);
            }
            cursor = next;
        }
        if range.is_none() && file.blocks.len() > 1 && digest(&output) != file.sha256 {
            return Err(fail("Block hash mismatch"));
        }
        active_matches(&self.root, &self.id, &self.version, &self.hashes)?;
        Ok(output)
    }

    /// Mark this generation as last known good.
    pub fn confirm(&self) -> Result<(), String> {
        let _guard = acquire_lock(&self.root)?;
        let dir = package_dir(&self.root, &self.id)?;
        let active =
            read_pointer(&pointer_path(&dir, "active"))?.ok_or_else(|| fail("Stale confirm"))?;
        if self.subset
            || active.version != self.version
            || active.fingerprint != self.hashes[0]
            || active.hashes != self.hashes
        {
            return Err(fail("Stale confirm"));
        }
        write_pointer(&pointer_path(&dir, "confirmed"), &active)
    }

    /// Restore the last confirmed generation, or drop an unconfirmed first install.
    pub fn rollback(&self) -> Result<(), String> {
        let _guard = acquire_lock(&self.root)?;
        let dir = package_dir(&self.root, &self.id)?;
        let active_path = pointer_path(&dir, "active");
        let confirmed_path = pointer_path(&dir, "confirmed");
        let active = read_pointer(&active_path)?.ok_or_else(|| fail("Stale rollback"))?;
        if self.subset
            || active.version != self.version
            || active.fingerprint != self.hashes[0]
            || active.hashes != self.hashes
        {
            return Err(fail("Stale rollback"));
        }
        match read_pointer(&confirmed_path)? {
            Some(confirmed)
                if confirmed.version == active.version
                    && confirmed.fingerprint == active.fingerprint
                    && confirmed.hashes == active.hashes =>
            {
                Err(fail("Stale rollback"))
            }
            Some(confirmed) => write_pointer(&active_path, &confirmed),
            None => remove_pointer(&active_path),
        }
    }
}

/// Load a file or `path#offset:size` from a signature-verified immutable selection.
/// Fetches only missing or corrupt blocks that intersect the requested range.
/// The bundled descriptor is the authority; install pointers are not consulted.
pub(super) fn load_on_demand(
    root: &Path,
    selection: &super::catalog::Selection,
    relative: &str,
    mut fetch: impl FnMut(&str, usize) -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    let (path, range) = parse_load_key(relative)?;
    let file = selection
        .files
        .get(path)
        .ok_or_else(|| fail(format!("Unknown key {path}")))?;
    let begin = range.map(|item| item.0).unwrap_or(0);
    let size = range.map(|item| item.1).unwrap_or(file.bytes);
    let end = begin
        .checked_add(size)
        .ok_or_else(|| fail("Invalid range"))?;
    if range.is_some() && size == 0 {
        return Err(fail("Invalid range"));
    }
    if end > file.bytes {
        return Err(fail("Invalid range"));
    }
    let root = ensure_root(root)?;
    let mut output = vec![0u8; end - begin];
    let mut cursor = 0usize;
    for Block { bytes, sha256 } in &file.blocks {
        if cursor >= end {
            break;
        }
        let next = cursor
            .checked_add(*bytes)
            .ok_or_else(|| fail("Invalid chunks"))?;
        if next > begin {
            if !hash_ok(sha256) || *bytes > CHUNK_BYTES {
                return Err(fail("Invalid chunks"));
            }
            let cached_path = block_path(&root, sha256)?;
            reject_symlink(&cached_path)?;
            let data = match cached_block(&root, sha256, *bytes)? {
                Some(data) => data,
                None => {
                    let fetched = fetch(sha256, *bytes)?;
                    if fetched.len() != *bytes {
                        return Err(fail("Block size mismatch"));
                    }
                    if digest(&fetched) != *sha256 {
                        return Err(fail("Block hash mismatch"));
                    }
                    put_block(&root, sha256, &fetched)?;
                    read_block(&root, sha256, *bytes)?
                }
            };
            let left = cursor.max(begin);
            let right = next.min(end);
            output[left - begin..right - begin]
                .copy_from_slice(&data[left - cursor..right - cursor]);
        }
        cursor = next;
    }
    if cursor < end {
        return Err(fail("Invalid chunks"));
    }
    if range.is_none() && file.blocks.len() > 1 && digest(&output) != file.sha256 {
        return Err(fail("Block hash mismatch"));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TempRoot(PathBuf);
    impl TempRoot {
        fn new() -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mauri-disk-{}-{}-{}",
                std::process::id(),
                id,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn signing() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn public_key(signing: &SigningKey) -> [u8; 32] {
        signing.verifying_key().to_bytes()
    }

    fn sign(signing: &SigningKey, catalog: &[u8]) -> Vec<u8> {
        signing.sign(catalog).to_bytes().to_vec()
    }

    fn file_json(path: &str, data: &[u8]) -> Value {
        if data.len() > CHUNK_BYTES {
            let mut chunks = Vec::new();
            for chunk in data.chunks(CHUNK_BYTES) {
                chunks.push(json!({"bytes": chunk.len(), "sha256": digest(chunk)}));
            }
            json!({
                "path": path,
                "bytes": data.len(),
                "sha256": digest(data),
                "chunks": chunks
            })
        } else {
            json!({
                "path": path,
                "bytes": data.len(),
                "sha256": digest(data)
            })
        }
    }

    fn catalog_bytes(version: &str, files: Vec<Value>) -> Vec<u8> {
        catalog_with_packages(
            version,
            vec![json!({
                "id": "scene-base",
                "kind": "scene",
                "quality": "base",
                "access": "public",
                "depends": [],
                "files": files
            })],
        )
    }

    fn catalog_with_packages(version: &str, packages: Vec<Value>) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "format": 1,
            "id": "demo",
            "version": version,
            "requires": [],
            "packages": packages
        }))
        .unwrap()
    }

    fn package_json(id: &str, files: Vec<Value>) -> Value {
        json!({
            "id": id,
            "kind": "scene",
            "quality": "base",
            "access": "public",
            "depends": [],
            "files": files
        })
    }

    fn two_package_catalog(version: &str, base: &[u8], extra: &[u8]) -> Vec<u8> {
        catalog_with_packages(
            version,
            vec![
                package_json("scene-base", vec![file_json("scenes/main.json", base)]),
                package_json("scene-extra", vec![file_json("scenes/extra.json", extra)]),
            ],
        )
    }

    fn install_ids(
        root: &Path,
        catalog: &[u8],
        sig: &[u8],
        ids: &[&str],
        signing: &SigningKey,
        blobs: &BTreeMap<String, Vec<u8>>,
        mut on_read: impl FnMut(&str),
    ) -> Result<Installed, String> {
        install(
            root,
            "demo",
            &public_key(signing),
            &[],
            ids,
            Some((catalog, sig)),
            |hash, bytes| {
                on_read(hash);
                let data = blobs
                    .get(hash)
                    .cloned()
                    .ok_or_else(|| format!("missing {hash}"))?;
                if data.len() != bytes {
                    return Err("size".into());
                }
                Ok(data)
            },
        )
    }

    fn active_hashes(root: &Path) -> Vec<String> {
        let dir = root.join(PACKAGES_DIR).join("demo");
        read_pointer(&pointer_path(&dir, "active"))
            .unwrap()
            .unwrap()
            .hashes
    }

    fn blobs_for(files: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
        let mut blobs = BTreeMap::new();
        for (_, data) in files {
            if data.len() > CHUNK_BYTES {
                for chunk in data.chunks(CHUNK_BYTES) {
                    blobs.insert(digest(chunk), chunk.to_vec());
                }
            } else {
                blobs.insert(digest(data), data.to_vec());
            }
        }
        blobs
    }

    fn install_files(
        root: &Path,
        version: &str,
        files: &[(&str, &[u8])],
        signing: &SigningKey,
    ) -> Installed {
        let catalog = catalog_bytes(
            version,
            files
                .iter()
                .map(|(path, data)| file_json(path, data))
                .collect(),
        );
        let sig = sign(signing, &catalog);
        let blobs = blobs_for(files);
        install(
            root,
            "demo",
            &public_key(signing),
            &[],
            &["scene-base"],
            Some((&catalog, &sig)),
            |hash, bytes| {
                let data = blobs
                    .get(hash)
                    .cloned()
                    .ok_or_else(|| format!("missing {hash}"))?;
                if data.len() != bytes {
                    return Err("size".into());
                }
                Ok(data)
            },
        )
        .unwrap()
    }

    #[test]
    fn install_loads_ranges_and_confirms() {
        let root = TempRoot::new();
        let signing = signing();
        let payload = b"{\"ok\":true}";
        let session = install_files(&root.0, "1.0.0", &[("scenes/main.json", payload)], &signing);
        assert_eq!(session.load("scenes/main.json").unwrap(), payload);
        assert_eq!(session.load("scenes/main.json#1:2").unwrap(), b"\"o");
        assert!(session.load("scenes/main.json#01:2").is_err());
        assert!(session.load("scenes/main.json#1").is_err());
        assert!(session.load("scenes/main.json#0:99").is_err());
        assert!(session.load("../scenes/main.json").is_err());
        session.confirm().unwrap();
        assert_eq!(session.load("scenes/main.json").unwrap(), payload);
    }

    #[test]
    fn offline_reopen_never_reads_source() {
        let root = TempRoot::new();
        let signing = signing();
        let payload = b"cached-bytes";
        let first = install_files(&root.0, "1.0.0", &[("scenes/main.json", payload)], &signing);
        first.confirm().unwrap();
        let mut reads = 0usize;
        let reopened = install(
            &root.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base"],
            None,
            |_, _| {
                reads += 1;
                Err("offline".into())
            },
        )
        .unwrap();
        assert_eq!(reads, 0);
        assert_eq!(reopened.load("scenes/main.json").unwrap(), payload);
    }

    #[test]
    fn downgrade_and_corrupt_update_keep_last_good() {
        let root = TempRoot::new();
        let signing = signing();
        let first = install_files(
            &root.0,
            "2.0.0",
            &[("scenes/main.json", b"version-two")],
            &signing,
        );
        first.confirm().unwrap();
        let older = catalog_bytes("1.0.0", vec![file_json("scenes/main.json", b"version-one")]);
        let older_sig = sign(&signing, &older);
        let err = install(
            &root.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base"],
            Some((&older, &older_sig)),
            |_, _| Ok(b"version-one".to_vec()),
        )
        .unwrap_err();
        assert!(err.contains("downgrade"));
        assert_eq!(first.load("scenes/main.json").unwrap(), b"version-two");

        let next = catalog_bytes("2.1.0", vec![file_json("scenes/main.json", b"next-bytes")]);
        let next_sig = sign(&signing, &next);
        assert!(install(
            &root.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base"],
            Some((&next, &next_sig)),
            |_, _| Ok(b"tampered!".to_vec()),
        )
        .is_err());
        assert_eq!(first.load("scenes/main.json").unwrap(), b"version-two");
    }

    #[test]
    fn rollback_restores_confirmed_and_stale_confirm_fails() {
        let root = TempRoot::new();
        let signing = signing();
        let first = install_files(
            &root.0,
            "1.0.0",
            &[("scenes/main.json", b"scene-bytes")],
            &signing,
        );
        first.confirm().unwrap();
        let second = install_files(
            &root.0,
            "2.0.0",
            &[("scenes/main.json", b"scene-bytes-2")],
            &signing,
        );
        assert_eq!(second.load("scenes/main.json").unwrap(), b"scene-bytes-2");
        assert!(first.confirm().is_err());
        assert!(first.load("scenes/main.json").is_err());
        second.rollback().unwrap();
        assert_eq!(first.load("scenes/main.json").unwrap(), b"scene-bytes");
        assert!(second.confirm().is_err());
    }

    #[test]
    fn shared_blocks_are_fetched_once_and_ranges_hash_intersections() {
        let root = TempRoot::new();
        let signing = signing();
        let mut payload = vec![3u8; CHUNK_BYTES + 8];
        payload[CHUNK_BYTES..].copy_from_slice(b"tailtail");
        let catalog = catalog_bytes(
            "1.0.0",
            vec![
                file_json("scenes/main.bin", &payload),
                file_json("copy/main.bin", &payload),
            ],
        );
        let sig = sign(&signing, &catalog);
        let blobs = blobs_for(&[("scenes/main.bin", &payload)]);
        let mut reads = 0usize;
        let session = install(
            &root.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base"],
            Some((&catalog, &sig)),
            |hash, bytes| {
                reads += 1;
                let data = blobs.get(hash).cloned().unwrap();
                assert_eq!(data.len(), bytes);
                Ok(data)
            },
        )
        .unwrap();
        assert_eq!(reads, 2);
        let tail = session
            .load(&format!("scenes/main.bin#{CHUNK_BYTES}:8"))
            .unwrap();
        assert_eq!(tail, b"tailtail");
        session.confirm().unwrap();

        let first_hash = digest(&payload[..CHUNK_BYTES]);
        fs::write(
            root.0.join(BLOCKS_DIR).join(first_hash),
            vec![0u8; CHUNK_BYTES],
        )
        .unwrap();
        assert!(session.load("scenes/main.bin").is_err());
        assert_eq!(
            session
                .load(&format!("scenes/main.bin#{CHUNK_BYTES}:8"))
                .unwrap(),
            b"tailtail"
        );
    }

    #[test]
    fn rejects_symlinks_mixed_versions_and_concurrent_writers() {
        let root = TempRoot::new();
        let signing = signing();
        let session = install_files(&root.0, "1.0.0", &[("scenes/main.json", b"one")], &signing);
        session.confirm().unwrap();

        #[cfg(unix)]
        {
            let outside = root.0.join("outside");
            fs::write(&outside, b"x").unwrap();
            let link = root.0.join(BLOCKS_DIR).join("link");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            let next = catalog_bytes("1.1.0", vec![file_json("scenes/main.json", b"two")]);
            let sig = sign(&signing, &next);
            let hash = digest(b"two");
            fs::rename(&link, root.0.join(BLOCKS_DIR).join(&hash)).ok();
            assert!(install(
                &root.0,
                "demo",
                &public_key(&signing),
                &[],
                &["scene-base"],
                Some((&next, &sig)),
                |_, _| Ok(b"two".to_vec()),
            )
            .is_err());
            assert_eq!(session.load("scenes/main.json").unwrap(), b"one");
            let block = root.0.join(BLOCKS_DIR).join(digest(b"one"));
            let _ = fs::remove_file(&block);
            std::os::unix::fs::symlink(&outside, &block).unwrap();
            assert!(session.load("scenes/main.json").is_err());
        }

        let mixed_root = TempRoot::new();
        let mixed = install_files(
            &mixed_root.0,
            "1.0.0",
            &[("scenes/main.json", b"one")],
            &signing,
        );
        mixed.confirm().unwrap();
        let changed = catalog_bytes("1.0.0", vec![file_json("scenes/main.json", b"mutated")]);
        let changed_sig = sign(&signing, &changed);
        assert!(install(
            &mixed_root.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base"],
            Some((&changed, &changed_sig)),
            |_, _| Ok(b"mutated".to_vec()),
        )
        .unwrap_err()
        .contains("Immutable"));
        assert_eq!(mixed.load("scenes/main.json").unwrap(), b"one");

        let _guard = acquire_lock(&mixed_root.0).unwrap();
        assert!(acquire_lock(&mixed_root.0).is_err());
        let module = module_path!().split_once("::").unwrap().1;
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::lock_child")])
            .env("MAURI_DISK_HELD_ROOT", &mixed_root.0)
            .output()
            .unwrap();
        assert!(child.status.success());
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    }

    #[test]
    fn lock_child() {
        if let Some(root) = std::env::var_os("MAURI_DISK_HELD_ROOT") {
            assert!(matches!(acquire_lock(Path::new(&root)), Err(e) if e.contains("progress")));
        }
    }

    #[test]
    fn wrong_catalog_and_missing_offline_state_fail_closed() {
        let root = TempRoot::new();
        let signing = signing();
        assert!(install(
            &root.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base"],
            None,
            |_, _| Err("no".into()),
        )
        .is_err());
        let catalog = catalog_bytes("1.0.0", vec![file_json("scenes/main.json", b"one")]);
        let sig = sign(&signing, &catalog);
        assert!(install(
            &root.0,
            "other",
            &public_key(&signing),
            &[],
            &["scene-base"],
            Some((&catalog, &sig)),
            |_, _| Ok(b"one".to_vec()),
        )
        .is_err());
    }

    #[test]
    fn same_version_extension_fetches_only_new_blocks() {
        let root = TempRoot::new();
        let signing = signing();
        let base = b"base-bytes";
        let extra = b"extra-bytes";
        let catalog = two_package_catalog("1.0.0", base, extra);
        let sig = sign(&signing, &catalog);
        let blobs = blobs_for(&[("scenes/main.json", base), ("scenes/extra.json", extra)]);
        let mut first_reads = Vec::new();
        let first = install_ids(
            &root.0,
            &catalog,
            &sig,
            &["scene-base"],
            &signing,
            &blobs,
            |hash| first_reads.push(hash.to_string()),
        )
        .unwrap();
        first.confirm().unwrap();
        assert_eq!(first_reads, vec![digest(base)]);
        let pinned = active_hashes(&root.0);

        let mut extension_reads = Vec::new();
        let extended = install_ids(
            &root.0,
            &catalog,
            &sig,
            &["scene-base", "scene-extra"],
            &signing,
            &blobs,
            |hash| extension_reads.push(hash.to_string()),
        )
        .unwrap();
        assert_eq!(extension_reads, vec![digest(extra)]);
        assert_eq!(extended.load("scenes/main.json").unwrap(), base);
        assert_eq!(extended.load("scenes/extra.json").unwrap(), extra);
        let grown = active_hashes(&root.0);
        assert_eq!(grown[0], pinned[0]);
        assert!(grown.len() > pinned.len());
        for hash in &pinned {
            assert!(grown.contains(hash));
        }

        let unused = catalog_with_packages(
            "1.0.0",
            vec![
                package_json("scene-base", vec![file_json("scenes/main.json", base)]),
                package_json("scene-extra", vec![file_json("scenes/extra.json", extra)]),
                package_json(
                    "scene-spare",
                    vec![file_json("scenes/spare.json", b"spare")],
                ),
            ],
        );
        let unused_sig = sign(&signing, &unused);
        let err = install_ids(
            &root.0,
            &unused,
            &unused_sig,
            &["scene-base", "scene-extra"],
            &signing,
            &blobs,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("Immutable"));
        assert_eq!(active_hashes(&root.0), grown);

        let reduced = install_ids(
            &root.0,
            &catalog,
            &sig,
            &["scene-base"],
            &signing,
            &blobs,
            |_| {},
        )
        .unwrap_err();
        assert!(reduced.contains("Immutable"));
        assert_eq!(extended.load("scenes/extra.json").unwrap(), extra);
    }

    #[test]
    fn interrupted_extension_keeps_the_active_closure() {
        let root = TempRoot::new();
        let signing = signing();
        let base = b"base-bytes";
        let extra = b"extra-bytes";
        let catalog = two_package_catalog("1.0.0", base, extra);
        let sig = sign(&signing, &catalog);
        let blobs = blobs_for(&[("scenes/main.json", base), ("scenes/extra.json", extra)]);
        let first = install_ids(
            &root.0,
            &catalog,
            &sig,
            &["scene-base"],
            &signing,
            &blobs,
            |_| {},
        )
        .unwrap();
        first.confirm().unwrap();
        let pinned = active_hashes(&root.0);
        let err = install(
            &root.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base", "scene-extra"],
            Some((&catalog, &sig)),
            |_, _| Err("interrupted".into()),
        )
        .unwrap_err();
        assert!(err.contains("interrupted"));
        assert_eq!(active_hashes(&root.0), pinned);
        assert_eq!(first.load("scenes/main.json").unwrap(), base);
        assert!(first.load("scenes/extra.json").is_err());
    }

    #[test]
    fn stale_handle_fails_after_same_version_extension() {
        let root = TempRoot::new();
        let signing = signing();
        let base = b"base-bytes";
        let extra = b"extra-bytes";
        let catalog = two_package_catalog("1.0.0", base, extra);
        let sig = sign(&signing, &catalog);
        let blobs = blobs_for(&[("scenes/main.json", base), ("scenes/extra.json", extra)]);
        let first = install_ids(
            &root.0,
            &catalog,
            &sig,
            &["scene-base"],
            &signing,
            &blobs,
            |_| {},
        )
        .unwrap();
        first.confirm().unwrap();
        let extended = install_ids(
            &root.0,
            &catalog,
            &sig,
            &["scene-base", "scene-extra"],
            &signing,
            &blobs,
            |_| {},
        )
        .unwrap();
        assert!(first.load("scenes/main.json").is_err());
        assert!(first.confirm().unwrap_err().contains("Stale confirm"));
        assert!(first.rollback().unwrap_err().contains("Stale rollback"));
        assert_eq!(extended.load("scenes/extra.json").unwrap(), extra);
        assert!(extended.confirm().is_ok());
        assert!(first.confirm().is_err());
        assert!(first.rollback().is_err());
    }

    #[test]
    fn offline_subset_keeps_pins_and_skips_network() {
        let root = TempRoot::new();
        let signing = signing();
        let base = b"base-bytes";
        let extra = b"extra-bytes";
        let catalog = two_package_catalog("1.0.0", base, extra);
        let sig = sign(&signing, &catalog);
        let blobs = blobs_for(&[("scenes/main.json", base), ("scenes/extra.json", extra)]);
        let full = install_ids(
            &root.0,
            &catalog,
            &sig,
            &["scene-base", "scene-extra"],
            &signing,
            &blobs,
            |_| {},
        )
        .unwrap();
        full.confirm().unwrap();
        let pinned = active_hashes(&root.0);

        let mut reads = 0usize;
        let subset = install(
            &root.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base"],
            None,
            |_, _| {
                reads += 1;
                Err("offline".into())
            },
        )
        .unwrap();
        assert_eq!(reads, 0);
        assert_eq!(subset.load("scenes/main.json").unwrap(), base);
        assert!(subset.confirm().is_err());
        assert!(subset.rollback().is_err());
        assert!(subset.load("scenes/extra.json").is_err());
        assert_eq!(subset.paths().collect::<Vec<_>>(), vec!["scenes/main.json"]);
        assert_eq!(active_hashes(&root.0), pinned);

        let reopened = install(
            &root.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base", "scene-extra"],
            None,
            |_, _| {
                reads += 1;
                Err("offline".into())
            },
        )
        .unwrap();
        assert_eq!(reads, 0);
        assert_eq!(reopened.load("scenes/extra.json").unwrap(), extra);
        assert_eq!(active_hashes(&root.0), pinned);

        let narrow = TempRoot::new();
        let only_base = install_ids(
            &narrow.0,
            &catalog,
            &sig,
            &["scene-base"],
            &signing,
            &blobs,
            |_| {},
        )
        .unwrap();
        only_base.confirm().unwrap();
        let err = install(
            &narrow.0,
            "demo",
            &public_key(&signing),
            &[],
            &["scene-base", "scene-extra"],
            None,
            |_, _| {
                reads += 1;
                Err("offline".into())
            },
        )
        .unwrap_err();
        assert_eq!(reads, 0);
        assert!(err.contains("coverage") || err.contains("Mixed"));
        assert_eq!(only_base.load("scenes/main.json").unwrap(), base);
    }

    #[test]
    fn rollback_restores_the_pre_extension_closure() {
        let root = TempRoot::new();
        let signing = signing();
        let base = b"base-bytes";
        let extra = b"extra-bytes";
        let catalog = two_package_catalog("1.0.0", base, extra);
        let sig = sign(&signing, &catalog);
        let blobs = blobs_for(&[("scenes/main.json", base), ("scenes/extra.json", extra)]);
        let first = install_ids(
            &root.0,
            &catalog,
            &sig,
            &["scene-base"],
            &signing,
            &blobs,
            |_| {},
        )
        .unwrap();
        first.confirm().unwrap();
        let pinned = active_hashes(&root.0);
        let extended = install_ids(
            &root.0,
            &catalog,
            &sig,
            &["scene-base", "scene-extra"],
            &signing,
            &blobs,
            |_| {},
        )
        .unwrap();
        assert_eq!(extended.load("scenes/extra.json").unwrap(), extra);
        extended.rollback().unwrap();
        assert_eq!(active_hashes(&root.0), pinned);
        assert_eq!(first.load("scenes/main.json").unwrap(), base);
        assert!(extended.load("scenes/extra.json").is_err());
        assert!(extended.confirm().is_err());
        assert!(first.rollback().is_err());
    }

    fn selection_from(files: &[(&str, &[u8])]) -> Selection {
        let mut map = BTreeMap::new();
        for (path, data) in files {
            let mut blocks = Vec::new();
            if data.len() > CHUNK_BYTES {
                for chunk in data.chunks(CHUNK_BYTES) {
                    blocks.push(Block {
                        bytes: chunk.len(),
                        sha256: digest(chunk),
                    });
                }
            } else {
                blocks.push(Block {
                    bytes: data.len(),
                    sha256: digest(data),
                });
            }
            map.insert(
                (*path).to_string(),
                File {
                    bytes: data.len(),
                    sha256: digest(data),
                    blocks,
                },
            );
        }
        Selection {
            id: "demo".into(),
            version: "1.0.0".into(),
            files: map,
        }
    }

    #[test]
    fn on_demand_loads_ranges_from_intersecting_blocks() {
        let root = TempRoot::new();
        let mut payload = vec![9u8; CHUNK_BYTES + 8];
        payload[CHUNK_BYTES..].copy_from_slice(b"tailtail");
        let selection = selection_from(&[("scenes/main.bin", &payload)]);
        let blobs = blobs_for(&[("scenes/main.bin", &payload)]);
        let mut reads = Vec::new();
        let tail = load_on_demand(
            &root.0,
            &selection,
            &format!("scenes/main.bin#{CHUNK_BYTES}:8"),
            |hash, bytes| {
                reads.push(hash.to_string());
                let data = blobs
                    .get(hash)
                    .cloned()
                    .ok_or_else(|| format!("missing {hash}"))?;
                assert_eq!(data.len(), bytes);
                Ok(data)
            },
        )
        .unwrap();
        assert_eq!(tail, b"tailtail");
        assert_eq!(reads, vec![digest(&payload[CHUNK_BYTES..])]);
        assert!(load_on_demand(
            &root.0,
            &selection,
            "scenes/main.bin#01:2",
            |_, _| Err("unused".into())
        )
        .is_err());
        assert!(load_on_demand(
            &root.0,
            &selection,
            &format!("scenes/main.bin#0:{}", payload.len() + 1),
            |_, _| Err("unused".into()),
        )
        .is_err());
        assert!(load_on_demand(
            &root.0,
            &selection,
            "../scenes/main.bin",
            |_, _| Err("unused".into())
        )
        .is_err());
        assert!(!root.0.join(PACKAGES_DIR).exists());
    }

    #[test]
    fn on_demand_reuses_cached_blocks() {
        let root = TempRoot::new();
        let payload = b"cached-on-demand";
        let selection = selection_from(&[("scenes/main.json", payload)]);
        let blobs = blobs_for(&[("scenes/main.json", payload)]);
        let mut reads = 0usize;
        let first = load_on_demand(
            &root.0,
            &selection,
            "scenes/main.json",
            |hash, bytes| {
                reads += 1;
                let data = blobs
                    .get(hash)
                    .cloned()
                    .ok_or_else(|| format!("missing {hash}"))?;
                assert_eq!(data.len(), bytes);
                Ok(data)
            },
        )
        .unwrap();
        assert_eq!(first, payload);
        assert_eq!(reads, 1);
        let second = load_on_demand(
            &root.0,
            &selection,
            "scenes/main.json#7:2",
            |_, _| {
                reads += 1;
                Err("cached".into())
            },
        )
        .unwrap();
        assert_eq!(second, b"on");
        assert_eq!(reads, 1);
        assert_eq!(
            cached_block(&root.0, &digest(payload), payload.len())
                .unwrap()
                .as_deref(),
            Some(payload.as_slice())
        );
    }

    #[test]
    fn on_demand_rejects_invalid_fetched_bytes() {
        let root = TempRoot::new();
        let payload = b"valid-bytes";
        let selection = selection_from(&[("scenes/main.json", payload)]);
        let hash = digest(payload);
        assert!(load_on_demand(
            &root.0,
            &selection,
            "scenes/main.json",
            |_, _| Ok(b"short".to_vec())
        )
        .unwrap_err()
        .contains("size"));
        assert!(cached_block(&root.0, &hash, payload.len())
            .unwrap()
            .is_none());
        assert!(load_on_demand(
            &root.0,
            &selection,
            "scenes/main.json",
            |_, _| Ok(b"tampered!!!".to_vec())
        )
        .unwrap_err()
        .contains("hash"));
        assert!(cached_block(&root.0, &hash, payload.len())
            .unwrap()
            .is_none());
        assert_eq!(
            load_on_demand(
                &root.0,
                &selection,
                "scenes/main.json",
                |_, _| Ok(payload.to_vec())
            )
            .unwrap(),
            payload
        );
    }

    #[test]
    fn on_demand_missing_file_fails() {
        let root = TempRoot::new();
        let payload = b"present";
        let selection = selection_from(&[("scenes/main.json", payload)]);
        let mut reads = 0usize;
        let err = load_on_demand(
            &root.0,
            &selection,
            "scenes/missing.json",
            |_, _| {
                reads += 1;
                Ok(payload.to_vec())
            },
        )
        .unwrap_err();
        assert!(err.contains("Unknown key"));
        assert_eq!(reads, 0);
        let missing_source = load_on_demand(
            &root.0,
            &selection,
            "scenes/main.json",
            |_, _| Err("missing block".into()),
        )
        .unwrap_err();
        assert!(missing_source.contains("missing block"));
    }

    #[test]
    fn on_demand_repairs_corrupt_cached_block() {
        let root = TempRoot::new();
        let payload = b"repair-me";
        let selection = selection_from(&[("scenes/main.json", payload)]);
        let blobs = blobs_for(&[("scenes/main.json", payload)]);
        let mut reads = 0usize;
        assert_eq!(
            load_on_demand(
                &root.0,
                &selection,
                "scenes/main.json",
                |hash, bytes| {
                    reads += 1;
                    let data = blobs
                        .get(hash)
                        .cloned()
                        .ok_or_else(|| format!("missing {hash}"))?;
                    assert_eq!(data.len(), bytes);
                    Ok(data)
                },
            )
            .unwrap(),
            payload
        );
        assert_eq!(reads, 1);
        let hash = digest(payload);
        fs::write(
            root.0.join(BLOCKS_DIR).join(&hash),
            vec![0u8; payload.len()],
        )
        .unwrap();
        assert!(cached_block(&root.0, &hash, payload.len())
            .unwrap()
            .is_none());
        assert_eq!(
            load_on_demand(
                &root.0,
                &selection,
                "scenes/main.json",
                |got, bytes| {
                    reads += 1;
                    assert_eq!(got, hash);
                    let data = blobs.get(got).cloned().unwrap();
                    assert_eq!(data.len(), bytes);
                    Ok(data)
                },
            )
            .unwrap(),
            payload
        );
        assert_eq!(reads, 2);
        assert_eq!(
            load_on_demand(
                &root.0,
                &selection,
                "scenes/main.json",
                |_, _| {
                    reads += 1;
                    Err("cached".into())
                },
            )
            .unwrap(),
            payload
        );
        assert_eq!(reads, 2);
    }
}

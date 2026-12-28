//! Signed public content catalog: schema, hashes, chunk blocks and package selection.

use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

const KINDS: &[&str] = &[
    "scene", "physics", "vehicle", "audio", "texture", "rules", "ui",
];
const QUALITIES: &[&str] = &["low", "high", "base"];
const ACCESS: &[&str] = &["public", "private"];
const DATA_EXT: &[&str] = &[
    "json", "bin", "glb", "gltf", "png", "jpg", "jpeg", "webp", "ktx", "ktx2", "hdr", "exr", "wav",
    "ogg", "mp3", "flac", "aac", "opus", "txt", "csv",
];
const EXECUTABLE_EXT: &[&str] = &[
    "js", "mjs", "cjs", "mts", "cts", "ts", "tsx", "jsx", "wasm", "html", "htm", "exe", "dll",
    "so", "dylib", "sh", "bat", "cmd", "php", "py", "rb", "jar",
];
const UNSAFE: &[&str] = &["__proto__", "constructor", "prototype"];

const MAX_PACKAGES: usize = 256;
const MAX_FILES_PER_PACKAGE: usize = 256;
const MAX_FILES_TOTAL: usize = 4096;
const MAX_DEPS: usize = 64;
const MAX_REQUIRES: usize = 32;
const MAX_FEATURES: usize = 256;
const MAX_IDS: usize = 256;
const MAX_PATH: usize = 240;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CATALOG_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CATALOG_JSON: usize = 4 * 1024 * 1024;
const SIGNATURE_BYTES: usize = 64;
const CHUNK_BYTES: u64 = 1_048_576;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub bytes: usize,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub bytes: usize,
    pub sha256: String,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub id: String,
    pub version: String,
    pub files: BTreeMap<String, File>,
}

struct Pack {
    id: String,
    access: String,
    depends: Vec<String>,
    files: Vec<(String, File)>,
}

struct Catalog {
    id: String,
    version: String,
    packages: Vec<Pack>,
}

fn fail(message: impl Into<String>) -> String {
    message.into()
}

fn unsafe_key(key: &str) -> bool {
    UNSAFE.iter().any(|item| *item == key)
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// SHA-256 of `data` as lowercase hex.
pub fn digest(data: &[u8]) -> String {
    hex_lower(&Sha256::digest(data))
}

fn token(value: &str, extra: &[u8]) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..].iter().all(|b| {
        b.is_ascii_alphanumeric() || *b == b'.' || *b == b'_' || *b == b'-' || extra.contains(b)
    })
}

fn require_id(value: &Value, label: &str) -> Result<String, String> {
    let text = value
        .as_str()
        .ok_or_else(|| fail(format!("Invalid {label}")))?;
    if !token(text, &[]) || unsafe_key(text) {
        return Err(fail(format!("Invalid {label}")));
    }
    Ok(text.to_string())
}

fn require_version(value: &Value) -> Result<String, String> {
    if let Some(text) = value.as_str() {
        if token(text, b"+") {
            return Ok(text.to_string());
        }
        return Err(fail("Invalid version"));
    }
    let number = require_safe_u64(value, "Invalid version")?;
    Ok(number.to_string())
}

fn require_safe_u64(value: &Value, message: &str) -> Result<u64, String> {
    let number = value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|n| u64::try_from(n).ok()))
        .ok_or_else(|| fail(message))?;
    if number > MAX_SAFE_INTEGER {
        return Err(fail(message));
    }
    Ok(number)
}

fn require_sha(value: &Value) -> Result<String, String> {
    let text = value.as_str().ok_or_else(|| fail("Invalid sha256"))?;
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(fail("Invalid sha256"));
    }
    Ok(text.to_ascii_lowercase())
}

fn require_bytes(value: &Value, cap: u64) -> Result<u64, String> {
    let bytes = require_safe_u64(value, "Invalid bytes")?;
    if bytes > cap {
        return Err(fail("File exceeds byte limit"));
    }
    Ok(bytes)
}

fn exact_object<'a>(
    value: &'a Value,
    keys: &[&str],
    label: &str,
) -> Result<&'a Map<String, Value>, String> {
    let object = value
        .as_object()
        .ok_or_else(|| fail(format!("{label} must be an object")))?;
    for key in object.keys() {
        if unsafe_key(key) {
            return Err(fail(format!("{label} has unsafe key")));
        }
        if !keys.iter().any(|known| known == key) {
            return Err(fail(format!("{label} has unknown property {key}")));
        }
    }
    for key in keys {
        if !object.contains_key(*key) {
            return Err(fail(format!("{label} missing {key}")));
        }
    }
    Ok(object)
}

fn unique_strings(
    value: &Value,
    label: &str,
    max: usize,
    extra: &[u8],
) -> Result<Vec<String>, String> {
    let list = value
        .as_array()
        .ok_or_else(|| fail(format!("{label} must be an array")))?;
    if list.len() > max {
        return Err(fail(format!("{label} exceeds limit")));
    }
    let mut out = Vec::with_capacity(list.len());
    let mut seen = HashSet::new();
    for item in list {
        let text = item
            .as_str()
            .ok_or_else(|| fail(format!("Invalid {label}")))?;
        if !token(text, extra) || unsafe_key(text) {
            return Err(fail(format!("Invalid {label}")));
        }
        if !seen.insert(text.to_string()) {
            return Err(fail(format!("Duplicate {label}")));
        }
        out.push(text.to_string());
    }
    Ok(out)
}

fn extension_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => name[dot + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn require_path(value: &Value) -> Result<String, String> {
    let path = value.as_str().ok_or_else(|| fail("Invalid path"))?;
    if path.is_empty() || path.len() > MAX_PATH {
        return Err(fail("Invalid path"));
    }
    if path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return Err(fail("Unsafe path"));
    }
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(fail("Unsafe path"));
        }
        if !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        {
            return Err(fail("Unsafe path"));
        }
    }
    let ext = extension_of(path);
    if EXECUTABLE_EXT.iter().any(|item| *item == ext) || !DATA_EXT.iter().any(|item| *item == ext) {
        return Err(fail("Path is not a data file"));
    }
    Ok(path.to_string())
}

fn read_features(features: &[&str]) -> Result<HashSet<String>, String> {
    if features.len() > MAX_FEATURES {
        return Err(fail("features exceeds limit"));
    }
    let mut out = HashSet::new();
    for item in features {
        if !token(item, &[]) || unsafe_key(item) {
            return Err(fail("Invalid features"));
        }
        out.insert((*item).to_string());
    }
    Ok(out)
}

fn parse_chunks(value: &Value, file_bytes: u64) -> Result<Vec<Block>, String> {
    let list = value
        .as_array()
        .ok_or_else(|| fail("chunks must be an array"))?;
    if list.is_empty() {
        return Err(fail("Invalid chunks"));
    }
    let expected = file_bytes.div_ceil(CHUNK_BYTES) as usize;
    if list.len() != expected {
        return Err(fail("Invalid chunks"));
    }
    let mut blocks = Vec::with_capacity(list.len());
    let mut sum = 0u64;
    for (index, item) in list.iter().enumerate() {
        let chunk = exact_object(item, &["bytes", "sha256"], &format!("chunks[{index}]"))?;
        let bytes = require_bytes(&chunk["bytes"], CHUNK_BYTES)?;
        let last = index + 1 == list.len();
        if last {
            let remain = file_bytes - (CHUNK_BYTES * (list.len() as u64 - 1));
            if bytes == 0 || bytes != remain {
                return Err(fail("Invalid chunk size"));
            }
        } else if bytes != CHUNK_BYTES {
            return Err(fail("Invalid chunk size"));
        }
        sum = sum
            .checked_add(bytes)
            .ok_or_else(|| fail("Invalid chunks"))?;
        blocks.push(Block {
            bytes: usize::try_from(bytes).map_err(|_| fail("Invalid bytes"))?,
            sha256: require_sha(&chunk["sha256"])?,
        });
    }
    if sum != file_bytes {
        return Err(fail("Chunk bytes mismatch"));
    }
    Ok(blocks)
}

fn parse_file(value: &Value, label: &str) -> Result<(String, File, u64), String> {
    let object = value
        .as_object()
        .ok_or_else(|| fail(format!("{label} must be an object")))?;
    let bytes_value = object
        .get("bytes")
        .ok_or_else(|| fail(format!("{label} missing bytes")))?;
    let bytes = require_bytes(bytes_value, MAX_FILE_BYTES)?;
    let keys: &[&str] = if bytes > CHUNK_BYTES {
        &["path", "bytes", "sha256", "chunks"]
    } else {
        &["path", "bytes", "sha256"]
    };
    let entry = exact_object(value, keys, label)?;
    let path = require_path(&entry["path"])?;
    let sha256 = require_sha(&entry["sha256"])?;
    let size = usize::try_from(bytes).map_err(|_| fail("Invalid bytes"))?;
    let blocks = if bytes > CHUNK_BYTES {
        parse_chunks(&entry["chunks"], bytes)?
    } else {
        vec![Block {
            bytes: size,
            sha256: sha256.clone(),
        }]
    };
    Ok((
        path,
        File {
            bytes: size,
            sha256,
            blocks,
        },
        bytes,
    ))
}

fn assert_acyclic(packages: &[Pack]) -> Result<(), String> {
    let by_id: BTreeMap<&str, &Pack> = packages
        .iter()
        .map(|pack| (pack.id.as_str(), pack))
        .collect();
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    fn walk<'a>(
        id: &'a str,
        by_id: &BTreeMap<&'a str, &'a Pack>,
        visiting: &mut HashSet<&'a str>,
        visited: &mut HashSet<&'a str>,
    ) -> Result<(), String> {
        if visited.contains(id) {
            return Ok(());
        }
        if !visiting.insert(id) {
            return Err(fail("Cyclic package dependencies"));
        }
        let pack = by_id
            .get(id)
            .ok_or_else(|| fail("Missing package dependency"))?;
        for dep in &pack.depends {
            walk(dep, by_id, visiting, visited)?;
        }
        visiting.remove(id);
        visited.insert(id);
        Ok(())
    }
    for pack in packages {
        walk(pack.id.as_str(), &by_id, &mut visiting, &mut visited)?;
    }
    Ok(())
}

fn assert_public_isolation(packages: &[Pack]) -> Result<(), String> {
    let by_id: BTreeMap<&str, &Pack> = packages
        .iter()
        .map(|pack| (pack.id.as_str(), pack))
        .collect();
    for pack in packages {
        if pack.access != "public" {
            continue;
        }
        let mut stack = pack.depends.clone();
        let mut seen = HashSet::new();
        while let Some(dep) = stack.pop() {
            if !seen.insert(dep.clone()) {
                continue;
            }
            let target = by_id
                .get(dep.as_str())
                .ok_or_else(|| fail(format!("Missing package dependency {dep}")))?;
            if target.access != "public" {
                return Err(fail("Public package depends on private package"));
            }
            stack.extend(target.depends.iter().cloned());
        }
    }
    Ok(())
}

fn validate_catalog(value: &Value, features: &HashSet<String>) -> Result<Catalog, String> {
    let catalog = exact_object(
        value,
        &["format", "id", "version", "requires", "packages"],
        "catalog",
    )?;
    if catalog["format"].as_u64() != Some(1) {
        return Err(fail("Unsupported catalog format"));
    }
    let id = require_id(&catalog["id"], "catalog id")?;
    let version = require_version(&catalog["version"])?;
    let requires = unique_strings(&catalog["requires"], "requires", MAX_REQUIRES, &[])?;
    for feature in &requires {
        if !features.contains(feature) {
            return Err(fail(format!("Missing required feature {feature}")));
        }
    }
    let packages_value = catalog["packages"]
        .as_array()
        .ok_or_else(|| fail("packages must be an array"))?;
    if packages_value.len() > MAX_PACKAGES {
        return Err(fail("Too many packages"));
    }

    let mut packages = Vec::with_capacity(packages_value.len());
    let mut ids = HashSet::new();
    let mut paths = HashSet::new();
    let mut total_bytes = 0u64;
    let mut total_files = 0usize;

    for (i, raw_value) in packages_value.iter().enumerate() {
        let raw = exact_object(
            raw_value,
            &["id", "kind", "quality", "access", "depends", "files"],
            &format!("packages[{i}]"),
        )?;
        let pack_id = require_id(&raw["id"], "package id")?;
        if !ids.insert(pack_id.clone()) {
            return Err(fail("Duplicate package id"));
        }
        let kind = raw["kind"]
            .as_str()
            .ok_or_else(|| fail("Invalid package kind"))?;
        if !KINDS.iter().any(|item| *item == kind) {
            return Err(fail("Invalid package kind"));
        }
        let quality = raw["quality"]
            .as_str()
            .ok_or_else(|| fail("Invalid package quality"))?;
        if !QUALITIES.iter().any(|item| *item == quality) {
            return Err(fail("Invalid package quality"));
        }
        let access = raw["access"]
            .as_str()
            .ok_or_else(|| fail("Invalid package access"))?;
        if !ACCESS.iter().any(|item| *item == access) {
            return Err(fail("Invalid package access"));
        }
        let depends = unique_strings(&raw["depends"], "depends", MAX_DEPS, &[])?;
        let files_value = raw["files"]
            .as_array()
            .ok_or_else(|| fail("files must be an array"))?;
        if files_value.len() > MAX_FILES_PER_PACKAGE {
            return Err(fail("Too many files"));
        }
        let mut files = Vec::with_capacity(files_value.len());
        for (f, file_value) in files_value.iter().enumerate() {
            let (path, file, bytes) = parse_file(file_value, &format!("files[{f}]"))?;
            if !paths.insert(path.clone()) {
                return Err(fail("Duplicate path"));
            }
            total_bytes = total_bytes
                .checked_add(bytes)
                .ok_or_else(|| fail("Catalog exceeds maxBytes"))?;
            if total_bytes > MAX_CATALOG_BYTES {
                return Err(fail("Catalog exceeds maxBytes"));
            }
            files.push((path, file));
        }
        total_files += files.len();
        if total_files > MAX_FILES_TOTAL {
            return Err(fail("Too many files"));
        }
        packages.push(Pack {
            id: pack_id,
            access: access.to_string(),
            depends,
            files,
        });
    }

    let by_id: BTreeMap<&str, &Pack> = packages
        .iter()
        .map(|pack| (pack.id.as_str(), pack))
        .collect();
    for pack in &packages {
        for dep in &pack.depends {
            if dep == &pack.id {
                return Err(fail("Package depends on itself"));
            }
            let target = by_id
                .get(dep.as_str())
                .ok_or_else(|| fail(format!("Missing package dependency {dep}")))?;
            if pack.access == "public" && target.access != "public" {
                return Err(fail("Public package depends on private package"));
            }
        }
    }
    assert_acyclic(&packages)?;
    assert_public_isolation(&packages)?;
    Ok(Catalog {
        id,
        version,
        packages,
    })
}

fn resolve_packages<'a>(catalog: &'a Catalog, ids: &[&str]) -> Result<Vec<&'a Pack>, String> {
    if ids.len() > MAX_IDS {
        return Err(fail("Invalid ids"));
    }
    let by_id: BTreeMap<&str, &Pack> = catalog
        .packages
        .iter()
        .map(|pack| (pack.id.as_str(), pack))
        .collect();
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    let mut visiting = HashSet::new();

    fn visit<'a>(
        id: &str,
        by_id: &BTreeMap<&'a str, &'a Pack>,
        ordered: &mut Vec<&'a Pack>,
        seen: &mut HashSet<&'a str>,
        visiting: &mut HashSet<&'a str>,
    ) -> Result<(), String> {
        let pack = by_id
            .get(id)
            .copied()
            .ok_or_else(|| fail(format!("Unknown package {id}")))?;
        if seen.contains(pack.id.as_str()) {
            return Ok(());
        }
        if !visiting.insert(pack.id.as_str()) {
            return Err(fail("Cyclic package dependencies"));
        }
        for dep in &pack.depends {
            visit(dep, by_id, ordered, seen, visiting)?;
        }
        visiting.remove(pack.id.as_str());
        seen.insert(pack.id.as_str());
        ordered.push(pack);
        Ok(())
    }

    for id in ids {
        visit(id, &by_id, &mut ordered, &mut seen, &mut visiting)?;
    }
    Ok(ordered)
}

/// Verify a signed catalog and select files from public packages only.
pub fn verify(
    body: &[u8],
    sig: &[u8],
    key: &[u8; 32],
    features: &[&str],
    ids: &[&str],
) -> Result<Selection, String> {
    if body.is_empty() || body.len() > MAX_CATALOG_JSON {
        return Err(fail("Catalog exceeds size limit"));
    }
    if sig.len() != SIGNATURE_BYTES {
        return Err(fail("Invalid signature"));
    }
    let verifying = VerifyingKey::from_bytes(key).map_err(|_| fail("Invalid signature"))?;
    let signature = Signature::from_slice(sig).map_err(|_| fail("Invalid signature"))?;
    verifying
        .verify_strict(body, &signature)
        .map_err(|_| fail("Invalid signature"))?;

    let text = std::str::from_utf8(body).map_err(|_| fail("Invalid catalog"))?;
    let parsed: Value = serde_json::from_str(text).map_err(|_| fail("Invalid catalog"))?;
    let feature_set = read_features(features)?;
    let catalog = validate_catalog(&parsed, &feature_set)?;
    let resolved = resolve_packages(&catalog, ids)?;
    let mut files = BTreeMap::new();
    for pack in resolved {
        if pack.access != "public" {
            return Err(fail("Private package rejected for public scope"));
        }
        for (path, file) in &pack.files {
            files.insert(path.clone(), file.clone());
        }
    }
    Ok(Selection {
        id: catalog.id,
        version: catalog.version,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn catalog_value(files: Value) -> Value {
        serde_json::json!({
            "format": 1,
            "id": "demo",
            "version": "1.0.0",
            "requires": [],
            "packages": [{
                "id": "scene-base",
                "kind": "scene",
                "quality": "base",
                "access": "public",
                "depends": [],
                "files": files
            }]
        })
    }

    #[test]
    fn digest_matches_sha256_empty() {
        assert_eq!(
            digest(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn small_file_is_a_single_block() {
        let catalog = validate_catalog(
            &catalog_value(serde_json::json!([{
                "path": "scenes/main.json",
                "bytes": 4,
                "sha256": SHA
            }])),
            &HashSet::new(),
        )
        .unwrap();
        let file = &catalog.packages[0].files[0].1;
        assert_eq!(file.blocks.len(), 1);
        assert_eq!(file.blocks[0].bytes, 4);
        assert_eq!(file.blocks[0].sha256, SHA);
    }

    #[test]
    fn large_file_requires_exact_mib_chunks() {
        let tail = 100u64;
        let bytes = CHUNK_BYTES + tail;
        let ok = catalog_value(serde_json::json!([{
            "path": "scenes/main.bin",
            "bytes": bytes,
            "sha256": SHA,
            "chunks": [
                {"bytes": CHUNK_BYTES, "sha256": SHA},
                {"bytes": tail, "sha256": SHA}
            ]
        }]));
        assert!(validate_catalog(&ok, &HashSet::new()).is_ok());

        let missing = catalog_value(serde_json::json!([{
            "path": "scenes/main.bin",
            "bytes": bytes,
            "sha256": SHA
        }]));
        assert!(validate_catalog(&missing, &HashSet::new()).is_err());

        let extra_on_small = catalog_value(serde_json::json!([{
            "path": "scenes/main.json",
            "bytes": CHUNK_BYTES,
            "sha256": SHA,
            "chunks": [{"bytes": CHUNK_BYTES, "sha256": SHA}]
        }]));
        assert!(validate_catalog(&extra_on_small, &HashSet::new()).is_err());
    }
}

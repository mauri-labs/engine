//! Runtime baked index LOD: gzip unpack, payload cache, and screen-space level selection.

use std::collections::HashMap;
use std::io::Read;

use engine_render::{Camera, Renderer};
use flate2::bufread::GzDecoder;

const MAX_LEVELS: usize = 6;
const MAX_LOD_BYTES: usize = 64 * 1024 * 1024;
const MAX_PAYLOAD_CACHE: usize = 20 * 1024 * 1024;
const HYSTERESIS: f32 = 0.1;
const MIN_DISTANCE: f32 = 1e-6;

trait IndexLodTarget {
    fn install_index_lod(&mut self, key: &str, level: u32, packed: &[u32]) -> Result<(), String>;
    fn select_index_lod(&mut self, key: &str, level: u32) -> Result<(), String>;
}

impl IndexLodTarget for Renderer {
    fn install_index_lod(&mut self, key: &str, level: u32, packed: &[u32]) -> Result<(), String> {
        Renderer::install_index_lod(self, key, level, packed)
    }

    fn select_index_lod(&mut self, key: &str, level: u32) -> Result<(), String> {
        Renderer::select_index_lod(self, key, level)
    }
}

/// Decompress a bounded gzip LOD payload and install each packed index level.
///
/// Levels are little-endian u32 arrays prefixed by their word counts, matching
/// `unpackLevels`. Renderer levels start at 1; original geometry stays level 0.
pub fn install(
    renderer: &mut Renderer,
    key: &str,
    gzip: &[u8],
    count: usize,
) -> Result<(), String> {
    install_on(renderer, key, gzip, count)
}

fn install_on<T: IndexLodTarget>(
    target: &mut T,
    key: &str,
    gzip: &[u8],
    count: usize,
) -> Result<(), String> {
    let bytes = gunzip_bounded(gzip)?;
    let levels = unpack_levels(&bytes, count)?;
    for (index, packed) in levels.iter().enumerate() {
        target.install_index_lod(key, (index as u32) + 1, packed)?;
    }
    Ok(())
}

/// Choose an index LOD from camera projection, matching web `projectedPixels`
/// and `selectLevel` with hysteresis 0.1.
///
/// `camera.fov` is degrees. Orthographic cameras use `ortho_height`. `previous`
/// is always applied, so callers should keep the last returned level.
pub fn select(
    camera: &Camera,
    height: f32,
    position: [f32; 3],
    diameter: f32,
    thresholds: &[f32],
    previous: u32,
    pressure: f32,
) -> u32 {
    if thresholds.is_empty() {
        return 0;
    }
    let max_level = thresholds.len() as u32;
    let previous = previous.min(max_level);
    let Some(pixels) = projected_pixels(camera, height, position, diameter) else {
        return previous;
    };
    select_level(pixels, thresholds, previous, HYSTERESIS, pressure).unwrap_or(previous)
}

struct Binding {
    path: String,
    count: usize,
}

/// Game-agnostic cache of gzip index-LOD payloads and per-key level installs.
///
/// Call [`Self::apply`] after the GLB is on the renderer. Call [`Self::invalidate`]
/// when that GLB is unloaded or reinstalled so levels are packed again.
#[derive(Default)]
pub struct IndexLods {
    payloads: HashMap<String, Vec<u8>>,
    lru: Vec<String>,
    bytes: usize,
    installed: HashMap<String, Binding>,
    #[cfg(test)]
    cache_limit: usize,
}

impl IndexLods {
    /// Load `path` once, install packed levels for `key`, then select `level`.
    ///
    /// Missing files are requested through [`crate::Io::need`] and this returns
    /// `Ok(())` until the host delivers bytes. Original geometry stays selected
    /// until install succeeds.
    pub fn apply(
        &mut self,
        io: &mut crate::Io,
        r: &mut engine_render::Renderer,
        key: &str,
        path: &str,
        count: usize,
        level: u32,
    ) -> Result<(), String> {
        self.apply_on(io, r, key, path, count, level)
    }

    /// Forget installed levels for `key`. Payload cache for the path is kept.
    pub fn invalidate(&mut self, key: &str) {
        self.installed.remove(key);
    }

    fn apply_on<T: IndexLodTarget>(
        &mut self,
        io: &mut crate::Io,
        target: &mut T,
        key: &str,
        path: &str,
        count: usize,
        level: u32,
    ) -> Result<(), String> {
        if key.is_empty() {
            return Err("Expected LOD key".into());
        }
        if path.is_empty() {
            return Err("Expected LOD path".into());
        }
        if count < 1 || count > MAX_LEVELS {
            return Err("Bad LOD payload".into());
        }
        if let Some(binding) = self.installed.get(key) {
            if binding.path == path && binding.count == count {
                return target.select_index_lod(key, level);
            }
        }
        let gzip = match self.payload(io, path)? {
            Some(gzip) => gzip,
            None => return Ok(()),
        };
        install_on(target, key, &gzip, count)?;
        self.installed.insert(
            key.to_owned(),
            Binding {
                path: path.to_owned(),
                count,
            },
        );
        target.select_index_lod(key, level)
    }

    fn payload(&mut self, io: &mut crate::Io, path: &str) -> Result<Option<Vec<u8>>, String> {
        if let Some(gzip) = self.payloads.get(path).cloned() {
            self.touch(path);
            return Ok(Some(gzip));
        }
        if !io.need(path) {
            return Ok(None);
        }
        let gzip = io
            .files
            .get(path)
            .cloned()
            .ok_or_else(|| format!("Missing LOD payload: {path}"))?;
        if gzip.len() > MAX_LOD_BYTES {
            return Err("LOD payload too large".into());
        }
        self.remember(path, gzip.clone());
        Ok(Some(gzip))
    }

    fn remember(&mut self, path: &str, gzip: Vec<u8>) {
        self.drop_path(path);
        let size = gzip.len();
        if size > self.payload_limit() {
            return;
        }
        self.bytes = self.bytes.saturating_add(size);
        self.payloads.insert(path.to_owned(), gzip);
        self.touch(path);
        self.trim(Some(path));
    }

    fn payload_limit(&self) -> usize {
        #[cfg(test)]
        if self.cache_limit != 0 {
            return self.cache_limit;
        }
        MAX_PAYLOAD_CACHE
    }

    fn touch(&mut self, path: &str) {
        if let Some(index) = self.lru.iter().position(|entry| entry == path) {
            self.lru.remove(index);
        }
        self.lru.push(path.to_owned());
    }

    fn drop_path(&mut self, path: &str) {
        if let Some(gzip) = self.payloads.remove(path) {
            self.bytes = self.bytes.saturating_sub(gzip.len());
        }
        if let Some(index) = self.lru.iter().position(|entry| entry == path) {
            self.lru.remove(index);
        }
    }

    fn trim(&mut self, keep: Option<&str>) {
        while self.bytes > self.payload_limit() {
            let Some(oldest) = self.lru.first().cloned() else {
                break;
            };
            if keep == Some(oldest.as_str()) {
                if self.lru.len() == 1 {
                    break;
                }
                self.lru.remove(0);
                self.lru.push(oldest);
                continue;
            }
            self.drop_path(&oldest);
        }
    }
}

fn gunzip_bounded(gzip: &[u8]) -> Result<Vec<u8>, String> {
    if gzip.is_empty() {
        return Err("Invalid LOD gzip".into());
    }
    let mut decoder = GzDecoder::new(gzip);
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = decoder
            .read(&mut buf)
            .map_err(|err| format!("Failed to decompress LOD: {err}"))?;
        if n == 0 {
            break;
        }
        let next = out
            .len()
            .checked_add(n)
            .ok_or_else(|| "LOD payload too large".to_string())?;
        if next > MAX_LOD_BYTES {
            return Err("LOD payload too large".into());
        }
        out.extend_from_slice(&buf[..n]);
    }
    if out.is_empty() {
        return Err("Empty LOD payload".into());
    }
    if !decoder.into_inner().is_empty() {
        return Err("Invalid LOD gzip".into());
    }
    Ok(out)
}

fn unpack_levels(bytes: &[u8], count: usize) -> Result<Vec<Vec<u32>>, String> {
    if bytes.len() % 4 != 0 || count < 1 || count > MAX_LEVELS {
        return Err("Bad LOD payload".into());
    }
    let mut words = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        words.push(u32::from_le_bytes(chunk.try_into().unwrap()));
    }
    let mut levels = Vec::with_capacity(count);
    let mut i = 0usize;
    while i < words.len() {
        let n = words[i] as usize;
        i += 1;
        if n == 0 || n > words.len() - i || levels.len() >= count {
            return Err("Truncated LOD payload".into());
        }
        levels.push(words[i..i + n].to_vec());
        i += n;
    }
    if levels.len() != count {
        return Err("Incorrect LOD count".into());
    }
    Ok(levels)
}

fn finite(value: f32) -> Option<f32> {
    value
        .is_finite()
        .then_some(if value == 0.0 { 0.0 } else { value })
}

fn projected_pixels(
    camera: &Camera,
    height: f32,
    position: [f32; 3],
    diameter: f32,
) -> Option<f32> {
    let diameter = finite(diameter)?;
    let height = finite(height)?;
    if diameter < 0.0 || height <= 0.0 {
        return None;
    }
    if !position.iter().all(|v| v.is_finite()) || !camera.eye.iter().all(|v| v.is_finite()) {
        return None;
    }
    if let Some(ortho) = camera.ortho_height {
        let ortho = finite(ortho)?;
        if ortho <= 0.0 {
            return None;
        }
        return Some((diameter / ortho) * height);
    }
    let dx = camera.eye[0] - position[0];
    let dy = camera.eye[1] - position[1];
    let dz = camera.eye[2] - position[2];
    let distance = (dx * dx + dy * dy + dz * dz).sqrt().max(MIN_DISTANCE);
    let distance = finite(distance)?;
    if distance <= 0.0 {
        return None;
    }
    let fov_deg = finite(camera.fov)?;
    let fov = fov_deg.to_radians();
    if !(fov > 0.0 && fov < std::f32::consts::PI) {
        return None;
    }
    Some((diameter / (2.0 * distance * (fov * 0.5).tan())) * height)
}

fn valid_thresholds(thresholds: &[f32]) -> bool {
    let mut prior = f32::INFINITY;
    for &threshold in thresholds {
        let Some(threshold) = finite(threshold) else {
            return false;
        };
        if threshold <= 0.0 || !(threshold < prior) {
            return false;
        }
        prior = threshold;
    }
    true
}

fn select_level(
    pixels: f32,
    thresholds: &[f32],
    previous: u32,
    hysteresis: f32,
    pressure: f32,
) -> Option<u32> {
    let pixels = finite(pixels)?;
    let hysteresis = finite(hysteresis)?;
    let pressure = finite(pressure)?;
    if pixels < 0.0 || !(hysteresis >= 0.0 && hysteresis < 1.0) || pressure <= 0.0 {
        return None;
    }
    if !valid_thresholds(thresholds) {
        return None;
    }
    if previous as usize > thresholds.len() {
        return None;
    }
    if thresholds.is_empty() {
        return Some(0);
    }
    let effective = pixels / pressure;
    let raise = 1.0 + hysteresis;
    let drop = 1.0 - hysteresis;
    for i in 0..previous {
        if effective >= thresholds[i as usize] * raise {
            return Some(i);
        }
    }
    let mut level = previous;
    while (level as usize) < thresholds.len() && effective < thresholds[level as usize] * drop {
        level += 1;
    }
    Some(level)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    use flate2::write::GzEncoder;
    use flate2::Compression;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn pack_words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn pack_levels(levels: &[&[u32]]) -> Vec<u8> {
        let mut words = Vec::new();
        for level in levels {
            words.push(level.len() as u32);
            words.extend_from_slice(level);
        }
        pack_words(&words)
    }

    fn camera(eye: [f32; 3], fov: f32, ortho_height: Option<f32>) -> Camera {
        Camera {
            eye,
            target: [0.0, 0.0, 0.0],
            fov,
            ortho_height,
            ortho_min_width: None,
        }
    }

    fn sample_gzip() -> Vec<u8> {
        gzip(&pack_levels(&[&[3, 0, 1, 2], &[0]]))
    }

    #[derive(Default)]
    struct FakeTarget {
        loaded: HashMap<String, HashMap<u32, Vec<u32>>>,
        selected: HashMap<String, u32>,
        installs: usize,
    }

    impl FakeTarget {
        fn load(&mut self, key: &str) {
            self.loaded.entry(key.to_owned()).or_default();
        }

        fn unload(&mut self, key: &str) {
            self.loaded.remove(key);
            self.selected.remove(key);
        }
    }

    impl IndexLodTarget for FakeTarget {
        fn install_index_lod(
            &mut self,
            key: &str,
            level: u32,
            packed: &[u32],
        ) -> Result<(), String> {
            let slots = self
                .loaded
                .get_mut(key)
                .ok_or_else(|| format!("Renderable is not loaded: {key}"))?;
            slots.insert(level, packed.to_vec());
            self.installs += 1;
            Ok(())
        }

        fn select_index_lod(&mut self, key: &str, level: u32) -> Result<(), String> {
            let slots = self
                .loaded
                .get(key)
                .ok_or_else(|| format!("Renderable is not loaded: {key}"))?;
            if level != 0 && !slots.contains_key(&level) {
                return Err(format!("Index LOD level {level} is not installed: {key}"));
            }
            self.selected.insert(key.to_owned(), level);
            Ok(())
        }
    }

    fn deliver(io: &mut crate::Io, path: &str, bytes: Vec<u8>) {
        io.deliver(path.to_owned(), Ok(bytes));
    }

    #[test]
    fn unpack_matches_prefixed_le_arrays() {
        let bytes = pack_levels(&[&[3, 0, 1, 2], &[0]]);
        let levels = unpack_levels(&bytes, 2).unwrap();
        assert_eq!(levels, vec![vec![3, 0, 1, 2], vec![0]]);
    }

    #[test]
    fn unpack_rejects_bad_payloads() {
        assert_eq!(
            unpack_levels(&pack_words(&[1, 0]), 0).unwrap_err(),
            "Bad LOD payload"
        );
        assert_eq!(
            unpack_levels(&pack_words(&[1, 0]), 7).unwrap_err(),
            "Bad LOD payload"
        );
        assert_eq!(unpack_levels(&[1, 0, 0], 1).unwrap_err(), "Bad LOD payload");
        assert_eq!(
            unpack_levels(&pack_words(&[0]), 1).unwrap_err(),
            "Truncated LOD payload"
        );
        assert_eq!(
            unpack_levels(&pack_words(&[2, 0]), 1).unwrap_err(),
            "Truncated LOD payload"
        );
        assert_eq!(
            unpack_levels(&pack_words(&[1, 0, 1, 3]), 1).unwrap_err(),
            "Truncated LOD payload"
        );
        assert_eq!(
            unpack_levels(&pack_words(&[1, 0]), 2).unwrap_err(),
            "Incorrect LOD count"
        );
    }

    #[test]
    fn gunzip_roundtrip_and_bounds() {
        let raw = pack_levels(&[&[3, 0, 1, 2]]);
        let decoded = gunzip_bounded(&gzip(&raw)).unwrap();
        assert_eq!(decoded, raw);
        assert!(gunzip_bounded(b"not gzip").is_err());
        assert!(gunzip_bounded(&[]).is_err());
        let mut trailing = gzip(&raw);
        trailing.push(0);
        assert_eq!(gunzip_bounded(&trailing).unwrap_err(), "Invalid LOD gzip");
        let empty = gzip(&[]);
        assert_eq!(gunzip_bounded(&empty).unwrap_err(), "Empty LOD payload");
    }

    #[test]
    fn select_matches_ortho_contract() {
        let camera = camera([0.0, 0.0, 10.0], 60.0, Some(72.0));
        assert_eq!(
            select(&camera, 720.0, [0.0, 0.0, 0.0], 4.0, &[220.0, 70.0], 0, 1.0),
            2
        );
        assert_eq!(
            select(&camera, 720.0, [0.0, 0.0, 0.0], 6.9, &[220.0, 70.0], 1, 1.0),
            1
        );
    }

    #[test]
    fn select_uses_pressure_and_history() {
        let camera = camera([0.0, 0.0, 10.0], 60.0, Some(72.0));
        // 80 px at pressure 2 is 40 px effective, which drops to the coarsest level.
        assert_eq!(
            select(&camera, 720.0, [0.0, 0.0, 0.0], 8.0, &[220.0, 70.0], 0, 2.0),
            2
        );
        // Raising from level 2 needs 70 * 1.1 = 77 px.
        assert_eq!(
            select(&camera, 720.0, [0.0, 0.0, 0.0], 7.6, &[220.0, 70.0], 2, 1.0),
            2
        );
        assert_eq!(
            select(&camera, 720.0, [0.0, 0.0, 0.0], 7.8, &[220.0, 70.0], 2, 1.0),
            1
        );
    }

    #[test]
    fn select_perspective_near_is_finer_than_far() {
        let near = camera([0.0, 0.0, 4.0], 60.0, None);
        let far = camera([0.0, 0.0, 80.0], 60.0, None);
        let thresholds = [180.0, 50.0];
        let near_level = select(&near, 720.0, [0.0, 0.0, 0.0], 4.0, &thresholds, 0, 1.0);
        let far_level = select(&far, 720.0, [0.0, 0.0, 0.0], 4.0, &thresholds, 0, 1.0);
        assert!(near_level < far_level);
        assert_eq!(far_level, 2);
    }

    #[test]
    fn select_empty_thresholds_is_original() {
        let camera = camera([0.0, 0.0, 10.0], 60.0, Some(72.0));
        assert_eq!(select(&camera, 720.0, [0.0, 0.0, 0.0], 4.0, &[], 2, 1.0), 0);
    }

    #[test]
    fn select_invalid_inputs_keep_previous() {
        let camera = camera([0.0, 0.0, 10.0], 60.0, Some(72.0));
        assert_eq!(
            select(&camera, 0.0, [0.0, 0.0, 0.0], 4.0, &[220.0, 70.0], 1, 1.0),
            1
        );
        assert_eq!(
            select(&camera, 720.0, [0.0, 0.0, 0.0], 4.0, &[70.0, 220.0], 1, 1.0),
            1
        );
        assert_eq!(
            select(&camera, 720.0, [0.0, 0.0, 0.0], 4.0, &[220.0, 70.0], 9, 1.0),
            2
        );
    }

    #[test]
    fn index_lods_waits_for_payload_then_installs_once() {
        let mut lods = IndexLods::default();
        let mut io = crate::Io::default();
        let mut target = FakeTarget::default();
        target.load("car");

        lods.apply_on(&mut io, &mut target, "car", "car.lod.gz", 2, 1)
            .unwrap();
        assert_eq!(io.requests, vec!["car.lod.gz".to_string()]);
        assert_eq!(target.installs, 0);
        assert_eq!(target.selected.get("car"), None);

        lods.apply_on(&mut io, &mut target, "car", "car.lod.gz", 2, 1)
            .unwrap();
        assert_eq!(io.requests, vec!["car.lod.gz".to_string()]);

        deliver(&mut io, "car.lod.gz", sample_gzip());
        lods.apply_on(&mut io, &mut target, "car", "car.lod.gz", 2, 1)
            .unwrap();
        assert_eq!(target.installs, 2);
        assert_eq!(target.selected.get("car"), Some(&1));
        assert_eq!(lods.payloads.len(), 1);

        lods.apply_on(&mut io, &mut target, "car", "car.lod.gz", 2, 2)
            .unwrap();
        assert_eq!(target.installs, 2);
        assert_eq!(target.selected.get("car"), Some(&2));
        assert_eq!(io.requests.len(), 1);
    }

    #[test]
    fn index_lods_shares_payload_and_reuses_cache_after_files_drop() {
        let mut lods = IndexLods::default();
        let mut io = crate::Io::default();
        let mut target = FakeTarget::default();
        target.load("a");
        target.load("b");
        io.files.insert("shared.lod.gz".into(), sample_gzip());

        lods.apply_on(&mut io, &mut target, "a", "shared.lod.gz", 2, 1)
            .unwrap();
        lods.apply_on(&mut io, &mut target, "b", "shared.lod.gz", 2, 2)
            .unwrap();
        assert_eq!(lods.payloads.len(), 1);
        assert_eq!(target.installs, 4);
        assert!(io.requests.is_empty());

        io.files.remove("shared.lod.gz");
        lods.invalidate("a");
        target.unload("a");
        target.load("a");
        lods.apply_on(&mut io, &mut target, "a", "shared.lod.gz", 2, 1)
            .unwrap();
        assert_eq!(target.installs, 6);
        assert_eq!(target.selected.get("a"), Some(&1));
        assert!(io.requests.is_empty());
    }

    #[test]
    fn index_lods_invalidate_reinstalls_after_glb_replace() {
        let mut lods = IndexLods::default();
        let mut io = crate::Io::default();
        let mut target = FakeTarget::default();
        target.load("car");
        io.files.insert("car.lod.gz".into(), sample_gzip());
        lods.apply_on(&mut io, &mut target, "car", "car.lod.gz", 2, 1)
            .unwrap();

        target.unload("car");
        target.load("car");
        assert!(lods
            .apply_on(&mut io, &mut target, "car", "car.lod.gz", 2, 1)
            .is_err());

        lods.invalidate("car");
        lods.apply_on(&mut io, &mut target, "car", "car.lod.gz", 2, 1)
            .unwrap();
        assert_eq!(target.installs, 4);
        assert_eq!(target.selected.get("car"), Some(&1));
        lods.invalidate("missing");
    }

    #[test]
    fn index_lods_caps_payload_memory() {
        let mut lods = IndexLods::default();
        let first = sample_gzip();
        let second = gzip(&pack_levels(&[&[0], &[3, 1, 2, 0]]));
        lods.cache_limit = first.len().max(second.len());
        lods.remember("a.lod.gz", first.clone());
        lods.remember("b.lod.gz", second.clone());
        assert_eq!(lods.payloads.len(), 1);
        assert!(lods.payloads.contains_key("b.lod.gz"));
        assert!(lods.bytes <= lods.cache_limit);

        let mut huge = first;
        huge.resize(lods.cache_limit + 1, 0);
        lods.remember("c.lod.gz", huge);
        assert!(!lods.payloads.contains_key("c.lod.gz"));
        assert!(lods.bytes <= lods.cache_limit);
    }

    #[test]
    fn index_lods_rejects_bad_gzip_and_empty_ids() {
        let mut lods = IndexLods::default();
        let mut io = crate::Io::default();
        let mut target = FakeTarget::default();
        target.load("car");
        io.files.insert("car.lod.gz".into(), b"not gzip".to_vec());
        assert!(lods
            .apply_on(&mut io, &mut target, "car", "car.lod.gz", 2, 1)
            .is_err());
        assert_eq!(target.installs, 0);
        assert_eq!(
            lods.apply_on(&mut io, &mut target, "", "car.lod.gz", 2, 1)
                .unwrap_err(),
            "Expected LOD key"
        );
        assert_eq!(
            lods.apply_on(&mut io, &mut target, "car", "", 2, 1)
                .unwrap_err(),
            "Expected LOD path"
        );
        assert_eq!(
            lods.apply_on(&mut io, &mut target, "car", "car.lod.gz", 0, 1)
                .unwrap_err(),
            "Bad LOD payload"
        );
    }
}

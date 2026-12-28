//! Camera-driven virtual geometry and texture page residency.

use std::collections::{HashMap, HashSet};
use std::io::Read;

use engine_render::{Camera, Renderer};
use flate2::bufread::GzDecoder;
use glam::{Vec2, Vec3};
use serde::Deserialize;

const PAGE: u32 = 256;
const GUTTER: u32 = 2;
const SLOT: u32 = PAGE + GUTTER * 2;
const SLOT_BYTES: usize = (SLOT * SLOT * 4) as usize;
const MAX_SIDE: u32 = 8;
const MAX_PAGES: usize = 256;
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const MAX_RAW_PAGE_BYTES: usize = 64 * 1024 * 1024;

const NEAR: f32 = 24.0;
const MOVE: f32 = 2.0;
const LOOK: f32 = 0.997;
const FRUSTUM_MARGIN: f32 = 1.15;
const BEHIND_MARGIN: f32 = 1.5;
const KEEP_THRESHOLD: f32 = 0.8;
const KEEP_BOOST: f32 = 1.15;
const GEOMETRY_MIN_PIXELS: f32 = 60.0;
const ATLAS_MIN_PIXELS: f32 = 24.0;
const GEOMETRY_RANGE: f32 = 42.0;
const ATLAS_PERSPECTIVE_RANGE: f32 = 55.0;
const KEEP_RANGE_BONUS: f32 = 10.0;
const DEFAULT_ASPECT: f32 = 1.78;
const WORK_PER_UPDATE: usize = 4;
const STREAM_IN_FLIGHT: usize = 4;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawManifest {
    version: u32,
    bytes: usize,
    root: RawRangePage,
    geometry: Vec<RawGeometryPage>,
    texture: RawTextureManifest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRangePage {
    offset: usize,
    length: usize,
    raw_size: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGeometryPage {
    id: u32,
    center: [f32; 3],
    radius: f32,
    first: u32,
    count: u32,
    offset: usize,
    length: usize,
    raw_size: usize,
    triangles: u32,
    coarse_triangles: u32,
    gpu_bytes: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTextureManifest {
    width: u32,
    height: u32,
    materials: Vec<u32>,
    pages: Vec<RawTexturePage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTexturePage {
    id: u32,
    offset: usize,
    length: usize,
    raw_size: usize,
}

struct SpatialPage {
    id: u32,
    center: [f32; 3],
    radius: f32,
}

struct GeometryPage {
    first: u32,
    count: u32,
    offset: usize,
    length: usize,
    raw_size: usize,
    gpu_bytes: usize,
}

struct TexturePage {
    id: u32,
    offset: usize,
    length: usize,
    raw_size: usize,
}

#[derive(Clone, Copy)]
struct CameraSnapshot {
    eye: [f32; 3],
    target: [f32; 3],
    fov: f32,
    ortho_height: Option<f32>,
    ortho_min_width: Option<f32>,
    height: f32,
    aspect: f32,
}

trait SceneBackend {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    fn install_decoded(
        &mut self,
        _key: &str,
        _root: engine_render::DecodedScene,
        _prepared: &PreparedScene,
        _side: u32,
    ) -> Result<(), String> {
        Err("Unsupported predecoded scene".into())
    }

    fn install_virtual_scene(
        &mut self,
        key: &str,
        bytes: &[u8],
        width: u32,
        height: u32,
        side: u32,
        materials: &[u32],
    ) -> Result<(), String>;
    fn install_geometry_page(
        &mut self,
        key: &str,
        first: u32,
        count: u32,
        data: &[u8],
    ) -> Result<(), String>;
    fn remove_geometry_page(&mut self, key: &str, first: u32);
    fn write_texture_page(
        &mut self,
        key: &str,
        page: u32,
        slot: u32,
        rgba: &[u8],
    ) -> Result<(), String>;
    fn remove_texture_page(&mut self, key: &str, page: u32, slot: u32);
}

impl SceneBackend for Renderer {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    fn install_decoded(
        &mut self,
        key: &str,
        root: engine_render::DecodedScene,
        prepared: &PreparedScene,
        side: u32,
    ) -> Result<(), String> {
        self.install_decoded_virtual_scene(
            key,
            root,
            prepared.texture_width,
            prepared.texture_height,
            side,
            &prepared.materials,
        )
    }

    fn install_virtual_scene(
        &mut self,
        key: &str,
        bytes: &[u8],
        width: u32,
        height: u32,
        side: u32,
        materials: &[u32],
    ) -> Result<(), String> {
        Renderer::install_virtual_scene(self, key, bytes, width, height, side, materials)
    }

    fn install_geometry_page(
        &mut self,
        key: &str,
        first: u32,
        count: u32,
        data: &[u8],
    ) -> Result<(), String> {
        Renderer::install_geometry_page(self, key, first, count, data)
    }

    fn remove_geometry_page(&mut self, key: &str, first: u32) {
        Renderer::remove_geometry_page(self, key, first);
    }

    fn write_texture_page(
        &mut self,
        key: &str,
        page: u32,
        slot: u32,
        rgba: &[u8],
    ) -> Result<(), String> {
        Renderer::write_texture_page(self, key, page, slot, rgba)
    }

    fn remove_texture_page(&mut self, key: &str, page: u32, slot: u32) {
        Renderer::remove_texture_page(self, key, page, slot);
    }
}

/// Manages camera-driven geometry and texture page residency for one virtual scene.
pub struct VirtualScene {
    key: String,
    packed: Vec<u8>,
    budget: usize,
    reserved: usize,
    atlas_slots: usize,
    geometry_pages: Vec<GeometryPage>,
    geometry_spatial: Vec<SpatialPage>,
    texture_pages: Vec<TexturePage>,
    atlas_spatial: Vec<SpatialPage>,
    geometry_resident: HashSet<u32>,
    atlas_resident: HashMap<u32, u32>,
    free_slots: Vec<u32>,
    desired_geometry: Vec<u32>,
    desired_atlas: Vec<u32>,
    last_camera: Option<CameraSnapshot>,
    forecast: engine_streaming::forecast::TravelForecast,
    lead: Vec2,
    stream: Option<StreamState>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PageId {
    Geometry(u32),
    Texture(u32),
}

struct StreamState {
    path: String,
    compressed: HashMap<PageId, Vec<u8>>,
    inflight: HashSet<PageId>,
}

enum Root {
    Bytes(Vec<u8>),
    #[cfg(any(target_os = "ios", target_os = "android"))]
    Decoded(engine_render::DecodedScene),
}

fn fetch_root(
    io: &mut crate::Io,
    path: &str,
    prepared: &PreparedScene,
) -> Result<Option<Root>, String> {
    #[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
    let request = crate::Io::range_key(path, prepared.root_offset, prepared.root_length);
    #[cfg(any(target_os = "ios", target_os = "android"))]
    if let Some(root) = io.decoded_roots.remove(&request) {
        return Ok(Some(Root::Decoded(root)));
    }
    #[cfg(target_arch = "wasm32")]
    let inflated = io.inflated_roots.remove(&request);
    #[cfg(not(target_arch = "wasm32"))]
    let inflated: Option<Vec<u8>> = None;
    let root_bytes = if let Some(raw) = inflated {
        if raw.len() != prepared.root_raw_size {
            return Err("Root length mismatch".into());
        }
        raw
    } else {
        let Some(packed) =
            io.prioritized_range(path, prepared.root_offset, prepared.root_length, 4)
        else {
            #[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
            io.root_requests.insert(request, prepared.root_raw_size);
            return Ok(None);
        };
        if packed.len() != prepared.root_length {
            return Err("Root range size mismatch".into());
        }
        gunzip_bounded(&packed, prepared.root_raw_size)?
    };

    Ok(Some(Root::Bytes(root_bytes)))
}

/// Pending replacement. The current VirtualScene keeps streaming independently.
/// Drop this object on cancellation. No GPU model is published until completion.
pub struct SceneTransition {
    prepared: PreparedScene,
    key: String,
    path: String,
    budget: usize,
    side: u32,
    work: engine_render::SceneUpload,
    #[cfg(any(target_os = "ios", target_os = "android"))]
    trace: Option<(u32, std::time::Duration)>,
}

impl SceneTransition {
    /// Wait for the same file delivery as open_stream. Once this returns Some,
    /// advance exactly once on each drawing turn until the new scene is ready.
    pub fn begin(
        io: &mut crate::Io,
        key: &str,
        manifest: &[u8],
        path: &str,
        side: u32,
        budget: usize,
        bounds: [f32; 4],
    ) -> Result<Option<Self>, String> {
        if path.is_empty() {
            return Err("Expected scene path".into());
        }
        let prepared = prepare_scene(key, manifest, None, side, budget, bounds)?;
        require_stream_length(prepared.root_length, "root")?;
        let Some(root) = fetch_root(io, path, &prepared)? else {
            return Ok(None);
        };
        let work = match root {
            Root::Bytes(bytes) => engine_render::SceneUpload::from_glb(&bytes)?,
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Root::Decoded(decoded) => engine_render::SceneUpload::from_decoded(decoded),
        };
        Ok(Some(Self {
            prepared,
            key: key.into(),
            path: path.into(),
            side,
            budget,
            work,
            #[cfg(any(target_os = "ios", target_os = "android"))]
            trace: io.query.contains_key("trace").then_some(Default::default()),
        }))
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn advance(
        slot: &mut Option<Self>,
        renderer: &mut Renderer,
    ) -> Result<Option<VirtualScene>, String> {
        let Some(mut stage) = slot.take() else {
            return Err("Missing scene transition".into());
        };
        let prepared = &stage.prepared;
        #[cfg(any(target_os = "ios", target_os = "android"))]
        let t = std::time::Instant::now();
        let more = stage.work.advance(
            renderer,
            &stage.key,
            Some((
                prepared.texture_width,
                prepared.texture_height,
                stage.side,
                &prepared.materials,
            )),
        )?;
        #[cfg(any(target_os = "ios", target_os = "android"))]
        if let Some((steps, peak)) = &mut stage.trace {
            *steps += 1;
            *peak = (*peak).max(t.elapsed());
            if more.is_none() {
                eprintln!(
                    "scene {} staged in {} steps, max submission {:?}",
                    stage.key, steps, peak
                );
            }
        }
        if let Some(work) = more {
            stage.work = work;
            *slot = Some(stage);
            Ok(None)
        } else {
            Ok(Some(VirtualScene::from_stream(
                &stage.key,
                &stage.path,
                stage.budget,
                stage.prepared,
            )))
        }
    }
}

impl VirtualScene {
    /// Validate a virtual scene manifest and packed archive, decompress and install the root GLB
    /// into `renderer`, and prepare bounded page streaming for subsequent [`Self::update`] calls.
    pub fn install(
        renderer: &mut Renderer,
        key: &str,
        manifest: &[u8],
        packed: Vec<u8>,
        side: u32,
        budget: usize,
        bounds: [f32; 4],
    ) -> Result<Self, String> {
        Self::install_with(renderer, key, manifest, packed, side, budget, bounds)
    }

    /// Update page priorities from `camera`, evict unneeded pages, and decompress/upload a bounded
    /// batch of pages to `renderer`. Returns `Ok(true)` if additional calls are needed to finish
    /// installing the current desired set.
    pub fn update(
        &mut self,
        renderer: &mut Renderer,
        camera: &engine_render::Camera,
        height: f32,
        aspect: f32,
    ) -> Result<bool, String> {
        self.update_with(renderer, camera, height, aspect)
    }

    /// Validate a virtual scene manifest, fetch the compressed root through [`crate::Io::range`],
    /// decompress and install it into `renderer`, and prepare HTTP range streaming for later
    /// [`Self::stream`] calls. Returns `Ok(None)` while the root range is still in flight.
    pub fn open_stream(
        io: &mut crate::Io,
        r: &mut Renderer,
        key: &str,
        manifest: &[u8],
        path: &str,
        side: u32,
        budget: usize,
        bounds: [f32; 4],
    ) -> Result<Option<Self>, String> {
        Self::open_stream_with(io, r, key, manifest, path, side, budget, bounds)
    }

    /// Update page priorities from `camera`, fetch desired compressed pages with at most four
    /// range requests in flight, evict obsolete GPU and CPU data, and install a bounded batch.
    /// Returns `Ok(true)` only when downloaded pages still need another install pass. Waiting on
    /// the network returns `Ok(false)` so the host can sleep until [`crate::Io`] delivery.
    pub fn stream(
        &mut self,
        io: &mut crate::Io,
        r: &mut Renderer,
        camera: &Camera,
        height: f32,
        aspect: f32,
    ) -> Result<bool, String> {
        self.stream_with(io, r, camera, height, aspect)
    }

    fn install_with<B: SceneBackend>(
        backend: &mut B,
        key: &str,
        manifest: &[u8],
        packed: Vec<u8>,
        side: u32,
        budget: usize,
        bounds: [f32; 4],
    ) -> Result<Self, String> {
        let prepared = prepare_scene(key, manifest, Some(packed.len()), side, budget, bounds)?;
        let root_slice = packed_range(&packed, prepared.root_offset, prepared.root_length)?;
        let root_bytes = gunzip_bounded(root_slice, prepared.root_raw_size)?;
        backend.install_virtual_scene(
            key,
            &root_bytes,
            prepared.texture_width,
            prepared.texture_height,
            side,
            &prepared.materials,
        )?;

        Ok(Self {
            key: key.to_string(),
            packed,
            budget,
            reserved: prepared.reserved,
            atlas_slots: prepared.atlas_slots,
            geometry_pages: prepared.geometry_pages,
            geometry_spatial: prepared.geometry_spatial,
            texture_pages: prepared.texture_pages,
            atlas_spatial: prepared.atlas_spatial,
            geometry_resident: HashSet::new(),
            atlas_resident: HashMap::new(),
            free_slots: (0..prepared.atlas_slots as u32).collect(),
            desired_geometry: Vec::new(),
            desired_atlas: Vec::new(),
            last_camera: None,
            forecast: Default::default(),
            lead: Vec2::ZERO,
            stream: None,
        })
    }

    fn open_stream_with<B: SceneBackend>(
        io: &mut crate::Io,
        backend: &mut B,
        key: &str,
        manifest: &[u8],
        path: &str,
        side: u32,
        budget: usize,
        bounds: [f32; 4],
    ) -> Result<Option<Self>, String> {
        if path.is_empty() {
            return Err("Expected scene path".into());
        }
        let prepared = prepare_scene(key, manifest, None, side, budget, bounds)?;
        require_stream_length(prepared.root_length, "root")?;
        let Some(root) = fetch_root(io, path, &prepared)? else {
            return Ok(None);
        };
        match root {
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Root::Decoded(decoded) => backend.install_decoded(key, decoded, &prepared, side)?,
            Root::Bytes(root_bytes) => backend.install_virtual_scene(
                key,
                &root_bytes,
                prepared.texture_width,
                prepared.texture_height,
                side,
                &prepared.materials,
            )?,
        }
        Ok(Some(Self::from_stream(key, path, budget, prepared)))
    }

    fn from_stream(key: &str, path: &str, budget: usize, prepared: PreparedScene) -> Self {
        Self {
            key: key.to_string(),
            packed: Vec::new(),
            budget,
            reserved: prepared.reserved,
            atlas_slots: prepared.atlas_slots,
            geometry_pages: prepared.geometry_pages,
            geometry_spatial: prepared.geometry_spatial,
            texture_pages: prepared.texture_pages,
            atlas_spatial: prepared.atlas_spatial,
            geometry_resident: HashSet::new(),
            atlas_resident: HashMap::new(),
            free_slots: (0..prepared.atlas_slots as u32).collect(),
            desired_geometry: Vec::new(),
            desired_atlas: Vec::new(),
            last_camera: None,
            forecast: Default::default(),
            lead: Vec2::ZERO,
            stream: Some(StreamState {
                path: path.to_string(),
                compressed: HashMap::new(),
                inflight: HashSet::new(),
            }),
        }
    }

    fn update_with<B: SceneBackend>(
        &mut self,
        backend: &mut B,
        camera: &Camera,
        height: f32,
        aspect: f32,
    ) -> Result<bool, String> {
        if self.stream.is_some() {
            return Err("Streamed scene requires stream".into());
        }
        if !height.is_finite()
            || height <= 0.0
            || !Vec3::from(camera.eye).is_finite()
            || !Vec3::from(camera.target).is_finite()
        {
            return Ok(false);
        }

        let safe_aspect = if aspect.is_finite() && aspect > 0.0 {
            aspect
        } else {
            DEFAULT_ASPECT
        };

        if appreciable(self.last_camera, camera, height, safe_aspect) {
            self.last_camera = Some(snapshot_camera(camera, height, safe_aspect));
            self.recompute_desired(camera, height, safe_aspect);
            self.evict_unneeded(backend);
        }

        self.pump_work(backend)?;
        Ok(self.has_pending_work())
    }

    fn stream_with<B: SceneBackend>(
        &mut self,
        io: &mut crate::Io,
        backend: &mut B,
        camera: &Camera,
        height: f32,
        aspect: f32,
    ) -> Result<bool, String> {
        if self.stream.is_none() {
            return Err("Packed scene requires update".into());
        }
        if !height.is_finite()
            || height <= 0.0
            || !Vec3::from(camera.eye).is_finite()
            || !Vec3::from(camera.target).is_finite()
        {
            return Ok(false);
        }

        let safe_aspect = if aspect.is_finite() && aspect > 0.0 {
            aspect
        } else {
            DEFAULT_ASPECT
        };

        // Predict from the active view, not from a particular player or car.
        // A cut, teleport or discontinuous clock drops the speculative lead.
        let [x, _, z] = if effective_ortho_height(camera, safe_aspect).is_some() {
            camera.target
        } else {
            camera.eye
        };
        let focus = Vec2::new(x, z);
        let lead = self.forecast.advance(focus, io.dt, 0.3, 12., 125.) - focus;
        if appreciable(self.last_camera, camera, height, safe_aspect)
            || self.lead.distance_squared(lead) > MOVE * MOVE
        {
            self.lead = lead;
            self.last_camera = Some(snapshot_camera(camera, height, safe_aspect));
            self.recompute_desired(camera, height, safe_aspect);
            self.evict_unneeded(backend);
            self.drop_obsolete_compressed();
        }

        self.collect_stream_arrivals(io)?;
        self.request_stream_pages(io)?;
        self.pump_work(backend)?;
        self.request_stream_pages(io)?;
        Ok(self.has_ready_work())
    }

    fn recompute_desired(&mut self, camera: &Camera, height: f32, aspect: f32) {
        let ortho = effective_ortho_height(camera, aspect);
        let focal = if ortho.is_some() {
            Vec3::from(camera.target)
        } else {
            Vec3::from(camera.eye)
        };

        let predicted = focal + Vec3::new(self.lead.x, 0., self.lead.y);
        let geometry_ranked = with_near(
            rank_pages(
                &self.geometry_spatial,
                camera,
                height,
                GEOMETRY_MIN_PIXELS,
                aspect,
                &self.geometry_resident,
            ),
            &self.geometry_spatial,
            focal,
            predicted,
            &self.geometry_resident,
        );
        let geometry_wanted = nearest(
            &geometry_ranked,
            &self.geometry_spatial,
            focal,
            predicted,
            &self.geometry_resident,
            GEOMETRY_RANGE,
        );
        self.desired_geometry = fit_budget(
            &geometry_wanted,
            &self.geometry_pages,
            self.budget,
            self.reserved,
        );

        let atlas_keep: HashSet<u32> = self.atlas_resident.keys().copied().collect();
        let atlas_ranked = with_near(
            rank_pages(
                &self.atlas_spatial,
                camera,
                height,
                ATLAS_MIN_PIXELS,
                aspect,
                &atlas_keep,
            ),
            &self.atlas_spatial,
            focal,
            predicted,
            &atlas_keep,
        );
        let atlas_range = ortho.unwrap_or(ATLAS_PERSPECTIVE_RANGE);
        let tiles = nearest(
            &atlas_ranked,
            &self.atlas_spatial,
            focal,
            predicted,
            &atlas_keep,
            atlas_range,
        );

        // Unused slots retain the last visible tiles until new work needs them.
        let mut retained: Vec<u32> = self.atlas_resident.keys().copied().collect();
        retained.sort_unstable();
        self.desired_atlas = dedup_cap(tiles.into_iter().chain(retained), self.atlas_slots);
    }

    fn evict_unneeded<B: SceneBackend>(&mut self, backend: &mut B) {
        let wanted_geo: HashSet<u32> = self.desired_geometry.iter().copied().collect();
        let mut evict_geo: Vec<u32> = self
            .geometry_resident
            .iter()
            .copied()
            .filter(|id| !wanted_geo.contains(id))
            .collect();
        evict_geo.sort_unstable();
        for id in evict_geo {
            self.geometry_resident.remove(&id);
            if let Some(page) = self.geometry_pages.get(id as usize) {
                backend.remove_geometry_page(&self.key, page.first);
            }
        }

        let wanted_atlas: HashSet<u32> = self.desired_atlas.iter().copied().collect();
        let mut evict_atlas: Vec<(u32, u32)> = self
            .atlas_resident
            .iter()
            .filter(|(id, _)| !wanted_atlas.contains(id))
            .map(|(&id, &slot)| (id, slot))
            .collect();
        evict_atlas.sort_unstable();
        for (id, slot) in evict_atlas {
            self.atlas_resident.remove(&id);
            self.free_slots.push(slot);
            backend.remove_texture_page(&self.key, id, slot);
        }
    }

    fn pump_work<B: SceneBackend>(&mut self, backend: &mut B) -> Result<(), String> {
        let mut geo_queue = self
            .desired_geometry
            .iter()
            .copied()
            .filter(|id| {
                !self.geometry_resident.contains(id) && self.page_ready(PageId::Geometry(*id))
            })
            .take(WORK_PER_UPDATE)
            .collect::<Vec<_>>()
            .into_iter();
        let mut atlas_queue = self
            .desired_atlas
            .iter()
            .copied()
            .filter(|id| {
                !self.atlas_resident.contains_key(id) && self.page_ready(PageId::Texture(*id))
            })
            .take(WORK_PER_UPDATE)
            .collect::<Vec<_>>()
            .into_iter();

        let mut remaining = WORK_PER_UPDATE;
        let mut prefer_geo = true;
        while remaining > 0 {
            let next_geo = if prefer_geo { geo_queue.next() } else { None };
            if let Some(id) = next_geo {
                self.install_geometry(backend, id)?;
                remaining -= 1;
                prefer_geo = false;
                continue;
            }
            if let Some(id) = atlas_queue.next() {
                self.install_atlas(backend, id)?;
                remaining -= 1;
                prefer_geo = true;
                continue;
            }
            if let Some(id) = geo_queue.next() {
                self.install_geometry(backend, id)?;
                remaining -= 1;
                continue;
            }
            break;
        }
        Ok(())
    }

    fn install_geometry<B: SceneBackend>(
        &mut self,
        backend: &mut B,
        id: u32,
    ) -> Result<(), String> {
        let page = self
            .geometry_pages
            .get(id as usize)
            .ok_or_else(|| format!("Unknown geometry page {id}"))?;
        let raw_size = page.raw_size;
        let first = page.first;
        let count = page.count;
        let compressed = self.compressed_bytes(PageId::Geometry(id))?;
        let data = gunzip_bounded(&compressed, raw_size)?;
        backend.install_geometry_page(&self.key, first, count, &data)?;
        self.geometry_resident.insert(id);
        self.drop_compressed(PageId::Geometry(id));
        Ok(())
    }

    fn install_atlas<B: SceneBackend>(&mut self, backend: &mut B, id: u32) -> Result<(), String> {
        let page = self
            .texture_pages
            .get(id as usize)
            .ok_or_else(|| format!("Unknown texture page {id}"))?;
        let slot =
            take_slot(&mut self.free_slots).ok_or_else(|| "No free page slot".to_string())?;
        let raw_size = page.raw_size;
        let page_id = page.id;
        let compressed = match self.compressed_bytes(PageId::Texture(id)) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.free_slots.push(slot);
                return Err(err);
            }
        };
        let rgba = match gunzip_bounded(&compressed, raw_size) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.free_slots.push(slot);
                return Err(err);
            }
        };
        if let Err(err) = backend.write_texture_page(&self.key, page_id, slot, &rgba) {
            self.free_slots.push(slot);
            return Err(err);
        }
        self.atlas_resident.insert(id, slot);
        self.drop_compressed(PageId::Texture(id));
        Ok(())
    }

    fn has_pending_work(&self) -> bool {
        self.desired_geometry
            .iter()
            .any(|id| !self.geometry_resident.contains(id))
            || self
                .desired_atlas
                .iter()
                .any(|id| !self.atlas_resident.contains_key(id))
    }

    fn has_ready_work(&self) -> bool {
        self.desired_geometry.iter().any(|id| {
            !self.geometry_resident.contains(id) && self.page_ready(PageId::Geometry(*id))
        }) || self.desired_atlas.iter().any(|id| {
            !self.atlas_resident.contains_key(id) && self.page_ready(PageId::Texture(*id))
        })
    }

    fn page_ready(&self, id: PageId) -> bool {
        match &self.stream {
            Some(stream) => stream.compressed.contains_key(&id),
            None => true,
        }
    }

    fn page_range(&self, id: PageId) -> Result<(usize, usize), String> {
        match id {
            PageId::Geometry(page_id) => {
                let page = self
                    .geometry_pages
                    .get(page_id as usize)
                    .ok_or_else(|| format!("Unknown geometry page {page_id}"))?;
                Ok((page.offset, page.length))
            }
            PageId::Texture(page_id) => {
                let page = self
                    .texture_pages
                    .get(page_id as usize)
                    .ok_or_else(|| format!("Unknown texture page {page_id}"))?;
                Ok((page.offset, page.length))
            }
        }
    }

    fn page_desired(&self, id: PageId) -> bool {
        match id {
            PageId::Geometry(page_id) => self.desired_geometry.contains(&page_id),
            PageId::Texture(page_id) => self.desired_atlas.contains(&page_id),
        }
    }

    fn page_resident(&self, id: PageId) -> bool {
        match id {
            PageId::Geometry(page_id) => self.geometry_resident.contains(&page_id),
            PageId::Texture(page_id) => self.atlas_resident.contains_key(&page_id),
        }
    }

    fn compressed_bytes(&self, id: PageId) -> Result<Vec<u8>, String> {
        if let Some(stream) = &self.stream {
            return stream
                .compressed
                .get(&id)
                .cloned()
                .ok_or_else(|| "Missing compressed page".to_string());
        }
        let (offset, length) = self.page_range(id)?;
        packed_range(&self.packed, offset, length).map(|slice| slice.to_vec())
    }

    fn drop_compressed(&mut self, id: PageId) {
        if let Some(stream) = &mut self.stream {
            stream.compressed.remove(&id);
        }
    }

    fn drop_obsolete_compressed(&mut self) {
        let desired_geometry = self.desired_geometry.clone();
        let desired_atlas = self.desired_atlas.clone();
        let geometry_resident = self.geometry_resident.clone();
        let atlas_resident: HashSet<u32> = self.atlas_resident.keys().copied().collect();
        if let Some(stream) = &mut self.stream {
            stream.compressed.retain(|id, _| match id {
                PageId::Geometry(page_id) => {
                    desired_geometry.contains(page_id) && !geometry_resident.contains(page_id)
                }
                PageId::Texture(page_id) => {
                    desired_atlas.contains(page_id) && !atlas_resident.contains(page_id)
                }
            });
        }
    }

    fn collect_stream_arrivals(&mut self, io: &mut crate::Io) -> Result<(), String> {
        let Some(path) = self.stream.as_ref().map(|stream| stream.path.clone()) else {
            return Ok(());
        };
        let inflight: Vec<PageId> = self
            .stream
            .as_ref()
            .map(|stream| stream.inflight.iter().copied().collect())
            .unwrap_or_default();
        for id in inflight {
            let (offset, length) = self.page_range(id)?;
            require_stream_length(length, "page")?;
            let Some(bytes) = io.range(&path, offset, length) else {
                continue;
            };
            if let Some(stream) = &mut self.stream {
                stream.inflight.remove(&id);
            }
            self.accept_stream_bytes(id, bytes, length)?;
        }
        Ok(())
    }

    fn request_stream_pages(&mut self, io: &mut crate::Io) -> Result<(), String> {
        let Some(path) = self.stream.as_ref().map(|stream| stream.path.clone()) else {
            return Ok(());
        };
        let mut wanted = Vec::new();
        for &id in &self.desired_geometry {
            wanted.push(PageId::Geometry(id));
        }
        for &id in &self.desired_atlas {
            wanted.push(PageId::Texture(id));
        }
        for id in wanted {
            let inflight = self
                .stream
                .as_ref()
                .map(|stream| stream.inflight.len())
                .unwrap_or(0);
            if inflight >= STREAM_IN_FLIGHT {
                break;
            }
            if self.page_resident(id) || self.page_ready(id) {
                continue;
            }
            if self
                .stream
                .as_ref()
                .is_some_and(|stream| stream.inflight.contains(&id))
            {
                continue;
            }
            let (offset, length) = self.page_range(id)?;
            require_stream_length(length, "page")?;
            match io.range(&path, offset, length) {
                Some(bytes) => self.accept_stream_bytes(id, bytes, length)?,
                None => {
                    if let Some(stream) = &mut self.stream {
                        stream.inflight.insert(id);
                    }
                }
            }
        }
        Ok(())
    }

    fn accept_stream_bytes(
        &mut self,
        id: PageId,
        bytes: Vec<u8>,
        length: usize,
    ) -> Result<(), String> {
        let keep = self.page_desired(id) && !self.page_resident(id);
        if keep && bytes.len() != length {
            return Err("Range size mismatch".into());
        }
        if keep {
            if let Some(stream) = &mut self.stream {
                stream.compressed.insert(id, bytes);
            }
        }
        Ok(())
    }
}

fn packed_range(packed: &[u8], offset: usize, length: usize) -> Result<&[u8], String> {
    let end = offset
        .checked_add(length)
        .ok_or_else(|| "Invalid page range".to_string())?;
    packed
        .get(offset..end)
        .ok_or_else(|| "Packed page range exceeds file".to_string())
}

fn require_stream_length(length: usize, label: &str) -> Result<(), String> {
    if length == 0 || length > MAX_RAW_PAGE_BYTES {
        return Err(format!("Invalid {label} range"));
    }
    Ok(())
}

fn check_scene_args(
    key: &str,
    side: u32,
    budget: usize,
    bounds: [f32; 4],
) -> Result<(usize, usize), String> {
    if key.is_empty() {
        return Err("Expected scene key".into());
    }
    if !(1..=MAX_SIDE).contains(&side) {
        return Err("Invalid atlas side".into());
    }
    let atlas_slots = (side as usize) * (side as usize);
    let reserved = atlas_slots * SLOT_BYTES;
    if budget < reserved {
        return Err("Invalid GPU budget".into());
    }
    if !bounds.iter().all(|v| v.is_finite()) || !(bounds[2] > bounds[0]) || !(bounds[3] > bounds[1])
    {
        return Err("Invalid world bounds".into());
    }
    Ok((atlas_slots, reserved))
}

struct PreparedScene {
    atlas_slots: usize,
    reserved: usize,
    texture_width: u32,
    texture_height: u32,
    materials: Vec<u32>,
    root_offset: usize,
    root_length: usize,
    root_raw_size: usize,
    geometry_pages: Vec<GeometryPage>,
    geometry_spatial: Vec<SpatialPage>,
    texture_pages: Vec<TexturePage>,
    atlas_spatial: Vec<SpatialPage>,
}

fn prepare_scene(
    key: &str,
    manifest: &[u8],
    packed_len: Option<usize>,
    side: u32,
    budget: usize,
    bounds: [f32; 4],
) -> Result<PreparedScene, String> {
    let (atlas_slots, reserved) = check_scene_args(key, side, budget, bounds)?;
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err("Manifest too large".into());
    }
    let raw: RawManifest = serde_json::from_slice(manifest)
        .map_err(|err| format!("Invalid virtual scene manifest: {err}"))?;
    let streaming = packed_len.is_none();
    let packed_len = packed_len.unwrap_or(raw.bytes);
    let cols = validate_manifest(&raw, packed_len)?;
    if streaming {
        require_stream_length(raw.root.length, "root")?;
        for page in &raw.geometry {
            require_stream_length(page.length, "geometry")?;
        }
        for page in &raw.texture.pages {
            require_stream_length(page.length, "texture")?;
        }
    }

    let mut geometry_pages = Vec::with_capacity(raw.geometry.len());
    let mut geometry_spatial = Vec::with_capacity(raw.geometry.len());
    for page in &raw.geometry {
        geometry_pages.push(GeometryPage {
            first: page.first,
            count: page.count,
            offset: page.offset,
            length: page.length,
            raw_size: page.raw_size,
            gpu_bytes: page.gpu_bytes,
        });
        geometry_spatial.push(SpatialPage {
            id: page.id,
            center: page.center,
            radius: page.radius,
        });
    }

    let atlas_spatial = texture_tiles(&raw.texture, bounds, cols);
    let texture_pages = raw
        .texture
        .pages
        .iter()
        .map(|page| TexturePage {
            id: page.id,
            offset: page.offset,
            length: page.length,
            raw_size: page.raw_size,
        })
        .collect();

    Ok(PreparedScene {
        atlas_slots,
        reserved,
        texture_width: raw.texture.width,
        texture_height: raw.texture.height,
        materials: raw.texture.materials,
        root_offset: raw.root.offset,
        root_length: raw.root.length,
        root_raw_size: raw.root.raw_size,
        geometry_pages,
        geometry_spatial,
        texture_pages,
        atlas_spatial,
    })
}

fn require_range(offset: usize, length: usize, total: usize, label: &str) -> Result<(), String> {
    if length == 0 {
        return Err(format!("Invalid {label} range"));
    }
    match offset.checked_add(length) {
        Some(end) if end <= total => Ok(()),
        _ => Err(format!("{label} range exceeds file")),
    }
}

fn validate_manifest(manifest: &RawManifest, packed_len: usize) -> Result<u32, String> {
    if manifest.version != 1 {
        return Err("Unsupported virtual scene manifest".into());
    }
    if manifest.bytes == 0 {
        return Err("Invalid virtual scene size".into());
    }
    if manifest.bytes != packed_len {
        return Err("Packed virtual scene size mismatch".into());
    }
    require_range(
        manifest.root.offset,
        manifest.root.length,
        manifest.bytes,
        "root",
    )?;
    if manifest.root.raw_size == 0 || manifest.root.raw_size > MAX_RAW_PAGE_BYTES {
        return Err("Invalid root rawSize".into());
    }
    if manifest.geometry.len() > MAX_PAGES {
        return Err("Too many geometry pages".into());
    }
    for (index, page) in manifest.geometry.iter().enumerate() {
        if page.id as usize != index {
            return Err("Invalid geometry page id".into());
        }
        if !page.center.iter().all(|v| v.is_finite()) {
            return Err("Invalid geometry page center".into());
        }
        if !page.radius.is_finite() || page.radius <= 0.0 {
            return Err("Invalid geometry page radius".into());
        }
        if page.count == 0 || page.count > 256 || page.first.checked_add(page.count).is_none() {
            return Err("Invalid geometry page span".into());
        }
        require_range(page.offset, page.length, manifest.bytes, "geometry")?;
        if page.raw_size == 0 || page.raw_size > MAX_RAW_PAGE_BYTES {
            return Err("Invalid geometry rawSize".into());
        }
        if page.triangles == 0 || page.coarse_triangles >= page.triangles {
            return Err("Invalid geometry page triangles".into());
        }
    }

    let texture = &manifest.texture;
    if texture.width == 0 || texture.height == 0 {
        return Err("Invalid texture size".into());
    }
    let cols = texture.width.div_ceil(PAGE);
    let rows = texture.height.div_ceil(PAGE);
    let tiles = cols
        .checked_mul(rows)
        .ok_or_else(|| "Too many texture pages".to_string())?;
    if tiles as usize > MAX_PAGES || texture.pages.len() > MAX_PAGES {
        return Err("Too many texture pages".into());
    }
    for (index, page) in texture.pages.iter().enumerate() {
        if page.id as usize != index || page.id >= tiles {
            return Err("Invalid texture page id".into());
        }
        require_range(page.offset, page.length, manifest.bytes, "texture")?;
        if page.raw_size != SLOT_BYTES {
            return Err("Invalid texture rawSize".into());
        }
    }

    reject_overlapping_ranges(manifest)?;
    reject_overlapping_geometry_spans(manifest)?;
    Ok(cols)
}

fn range_end(offset: usize, length: usize) -> Result<usize, String> {
    offset
        .checked_add(length)
        .ok_or_else(|| "Invalid page range".to_string())
}

fn ranges_overlap(a_off: usize, a_len: usize, b_off: usize, b_len: usize) -> Result<bool, String> {
    let a_end = range_end(a_off, a_len)?;
    let b_end = range_end(b_off, b_len)?;
    Ok(a_off < b_end && b_off < a_end)
}

fn reject_overlapping_ranges(manifest: &RawManifest) -> Result<(), String> {
    let mut ranges = Vec::with_capacity(1 + manifest.geometry.len() + manifest.texture.pages.len());
    ranges.push((manifest.root.offset, manifest.root.length));
    for page in &manifest.geometry {
        ranges.push((page.offset, page.length));
    }
    for page in &manifest.texture.pages {
        ranges.push((page.offset, page.length));
    }
    ranges.sort_unstable_by_key(|range| range.0);
    for pair in ranges.windows(2) {
        if ranges_overlap(pair[0].0, pair[0].1, pair[1].0, pair[1].1)? {
            return Err("Overlapping page range".into());
        }
    }
    Ok(())
}

fn reject_overlapping_geometry_spans(manifest: &RawManifest) -> Result<(), String> {
    let mut spans = Vec::with_capacity(manifest.geometry.len());
    for page in &manifest.geometry {
        let end = page
            .first
            .checked_add(page.count)
            .ok_or_else(|| "Invalid geometry page span".to_string())?;
        spans.push((page.first, end));
    }
    spans.sort_unstable_by_key(|span| span.0);
    for pair in spans.windows(2) {
        if pair[0].0 < pair[1].1 && pair[1].0 < pair[0].1 {
            return Err("Overlapping geometry page span".into());
        }
    }
    Ok(())
}

#[cfg(any(target_vendor = "apple", target_os = "android", windows, test))]
pub(crate) fn decode_root(
    bytes: &[u8],
    raw_size: usize,
) -> Result<engine_render::DecodedScene, String> {
    let raw = gunzip_bounded(bytes, raw_size)?;
    let mut decoded = engine_render::DecodedScene::decode(&raw)?;
    drop(raw);
    decoded.prepare_mips();
    Ok(decoded)
}

#[cfg(test)]
#[test]
fn background_root_rejects_damaged_or_oversized_data() {
    assert!(decode_root(&[0, 1, 2], 128).is_err());
    assert!(decode_root(&[0, 1, 2], MAX_RAW_PAGE_BYTES + 1).is_err());
}

fn gunzip_bounded(bytes: &[u8], raw_size: usize) -> Result<Vec<u8>, String> {
    if raw_size == 0 || raw_size > MAX_RAW_PAGE_BYTES {
        return Err("Invalid page size".into());
    }
    let mut decoder = GzDecoder::new(bytes);
    let mut out = Vec::new();
    out.try_reserve_exact(raw_size)
        .map_err(|_| "Page allocation failed".to_string())?;
    out.resize(raw_size, 0);
    let mut at = 0;
    while at < raw_size {
        let read = decoder
            .read(&mut out[at..])
            .map_err(|err| format!("Failed to decompress page: {err}"))?;
        if read == 0 {
            return Err("Truncated page".into());
        }
        at += read;
    }
    let mut extra = [0u8; 1];
    let trailing = decoder
        .read(&mut extra)
        .map_err(|err| format!("Failed to decompress page: {err}"))?;
    if trailing > 0 {
        return Err("Oversized page".into());
    }
    if !decoder.into_inner().is_empty() {
        return Err("Trailing page data".into());
    }
    Ok(out)
}

fn texture_tiles(texture: &RawTextureManifest, bounds: [f32; 4], cols: u32) -> Vec<SpatialPage> {
    let [min_x, min_z, max_x, max_z] = bounds;
    let span_x = max_x - min_x;
    let span_z = max_z - min_z;
    let width = texture.width as f32;
    let height = texture.height as f32;
    texture
        .pages
        .iter()
        .map(|page| {
            let tx = page.id % cols;
            let ty = page.id / cols;
            let x0 = min_x + ((tx * PAGE) as f32 / width) * span_x;
            let x1 = min_x + (texture.width.min((tx + 1) * PAGE) as f32 / width) * span_x;
            let z0 = min_z + ((ty * PAGE) as f32 / height) * span_z;
            let z1 = min_z + (texture.height.min((ty + 1) * PAGE) as f32 / height) * span_z;
            let dx = x1 - x0;
            let dz = z1 - z0;
            SpatialPage {
                id: page.id,
                center: [(x0 + x1) * 0.5, 0.0, (z0 + z1) * 0.5],
                radius: (0.5 * dx.hypot(dz)).max(1e-3),
            }
        })
        .collect()
}

fn effective_ortho_height(camera: &Camera, aspect: f32) -> Option<f32> {
    let h = camera.ortho_height.filter(|h| h.is_finite() && *h > 0.0)?;
    let min_w = camera
        .ortho_min_width
        .filter(|w| w.is_finite() && *w > 0.0)
        .unwrap_or(0.0);
    Some(h.max(min_w / aspect))
}

fn normalize_opt(value: Option<f32>) -> Option<f32> {
    value.filter(|v| v.is_finite())
}

fn snapshot_camera(camera: &Camera, height: f32, aspect: f32) -> CameraSnapshot {
    CameraSnapshot {
        eye: camera.eye,
        target: camera.target,
        fov: if camera.fov.is_finite() {
            camera.fov
        } else {
            60.0
        },
        ortho_height: normalize_opt(camera.ortho_height),
        ortho_min_width: normalize_opt(camera.ortho_min_width),
        height,
        aspect,
    }
}

fn appreciable(prev: Option<CameraSnapshot>, camera: &Camera, height: f32, aspect: f32) -> bool {
    let Some(prev) = prev else {
        return true;
    };
    let next = snapshot_camera(camera, height, aspect);
    if prev.height != next.height {
        return true;
    }
    if !((prev.aspect - next.aspect).abs() < 1e-4) {
        return true;
    }
    if prev.fov != next.fov
        || prev.ortho_height != next.ortho_height
        || prev.ortho_min_width != next.ortho_min_width
    {
        return true;
    }
    let de = (Vec3::from(next.eye) - Vec3::from(prev.eye)).length();
    let dt = (Vec3::from(next.target) - Vec3::from(prev.target)).length();
    if de > MOVE || dt > MOVE {
        return true;
    }
    let a = Vec3::from(prev.target) - Vec3::from(prev.eye);
    let b = Vec3::from(next.target) - Vec3::from(next.eye);
    let al = a.length();
    let bl = b.length();
    if al < 1e-8 || bl < 1e-8 {
        return true;
    }
    a.dot(b) / (al * bl) < LOOK
}

fn build_basis(camera: &Camera) -> (Vec3, Vec3, Vec3, Vec3) {
    let eye = Vec3::from(camera.eye);
    let target = Vec3::from(camera.target);
    let forward = (target - eye).try_normalize().unwrap_or(Vec3::NEG_Z);
    let mut reference = Vec3::Y;
    let mut right = forward.cross(reference);
    let mut rlen = right.length();
    if rlen < 1e-4 {
        reference = if forward.z.abs() < 0.9 {
            Vec3::new(0.0, 0.0, if forward.y > 0.0 { 1.0 } else { -1.0 })
        } else {
            Vec3::X
        };
        right = forward.cross(reference);
        rlen = right.length();
    }
    right /= rlen;
    let up = right.cross(forward);
    (eye, right, up, forward)
}

fn rank_pages(
    pages: &[SpatialPage],
    camera: &Camera,
    height: f32,
    min_pixels: f32,
    aspect: f32,
    keep: &HashSet<u32>,
) -> Vec<u32> {
    if pages.is_empty() || !height.is_finite() || height <= 0.0 {
        return Vec::new();
    }
    let safe_aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        DEFAULT_ASPECT
    };
    let safe_min = if min_pixels.is_finite() {
        min_pixels.max(0.0)
    } else {
        GEOMETRY_MIN_PIXELS
    };
    let (eye, right, up, forward) = build_basis(camera);
    let ortho = effective_ortho_height(camera, safe_aspect);

    let (pad_half_w, pad_half_h, tan_v, cos_v, sin_v, cos_h, sin_h) = if let Some(ortho_h) = ortho {
        let half_h = ortho_h * 0.5 * FRUSTUM_MARGIN;
        (half_h * safe_aspect, half_h, 0.0, 0.0, 0.0, 0.0, 0.0)
    } else {
        let fov_deg = if camera.fov.is_finite() && camera.fov > 0.0 {
            camera.fov.min(179.0)
        } else {
            60.0
        };
        let tan_v = (fov_deg * std::f32::consts::PI / 360.0).tan();
        let pad_tan_v = tan_v * FRUSTUM_MARGIN;
        let pad_tan_h = tan_v * safe_aspect * FRUSTUM_MARGIN;
        let norm_v = 1.0_f32.hypot(pad_tan_v);
        let norm_h = 1.0_f32.hypot(pad_tan_h);
        (
            0.0,
            0.0,
            tan_v,
            1.0 / norm_v,
            pad_tan_v / norm_v,
            1.0 / norm_h,
            pad_tan_h / norm_h,
        )
    };

    struct Ranked {
        id: u32,
        score: f32,
        kept: bool,
        dist: f32,
        index: usize,
    }

    let mut ranked = Vec::new();
    for (index, page) in pages.iter().enumerate() {
        let r = page.radius;
        if !r.is_finite() || r <= 0.0 {
            continue;
        }
        let rel = Vec3::from(page.center) - eye;
        if !rel.is_finite() {
            continue;
        }
        let x = rel.dot(right);
        let y = rel.dot(up);
        let z = rel.dot(forward);

        if z < -r * BEHIND_MARGIN {
            continue;
        }

        let dist = rel.length();
        let pixels = if let Some(ortho_h) = ortho {
            if x.abs() > pad_half_w + r || y.abs() > pad_half_h + r {
                continue;
            }
            ((2.0 * r) / ortho_h) * height
        } else {
            if x.abs() * cos_h - z * sin_h > r {
                continue;
            }
            if y.abs() * cos_v - z * sin_v > r {
                continue;
            }
            if dist <= r {
                f32::INFINITY
            } else {
                (r / (dist * tan_v)) * height
            }
        };

        let kept = keep.contains(&page.id);
        let threshold = if kept {
            safe_min * KEEP_THRESHOLD
        } else {
            safe_min
        };
        if pixels < threshold {
            continue;
        }

        let score = if kept && pixels.is_finite() {
            pixels * KEEP_BOOST
        } else {
            pixels
        };
        ranked.push(Ranked {
            id: page.id,
            score,
            kept,
            dist,
            index,
        });
    }

    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.kept.cmp(&a.kept))
            .then_with(|| a.dist.total_cmp(&b.dist))
            .then_with(|| a.index.cmp(&b.index))
    });

    ranked.into_iter().map(|item| item.id).collect()
}

fn visual_distance(page: &SpatialPage, focal: Vec3, predicted: Vec3) -> f32 {
    let center = Vec3::from(page.center);
    let actual = center.distance(focal) - page.radius;
    // Preserve the near field even on a tight atlas. The forward bias only
    // affects draw detail and never changes collision or simulation data.
    if focal == predicted || actual <= NEAR * 0.5 {
        return actual;
    }
    actual.min((center.distance(predicted) - page.radius).max(NEAR * 0.5))
}

fn with_near(
    mut ranked: Vec<u32>,
    pages: &[SpatialPage],
    focal: Vec3,
    predicted: Vec3,
    keep: &HashSet<u32>,
) -> Vec<u32> {
    let seen: HashSet<u32> = ranked.iter().copied().collect();
    let mut extra: Vec<(u32, f32)> = Vec::new();
    for page in pages {
        if seen.contains(&page.id) {
            continue;
        }
        let dist = visual_distance(page, focal, predicted);
        let limit = if keep.contains(&page.id) {
            NEAR * 1.25
        } else {
            NEAR
        };
        if dist <= limit {
            extra.push((page.id, dist));
        }
    }
    extra.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    ranked.extend(extra.into_iter().map(|(id, _)| id));
    ranked
}

fn nearest(
    ids: &[u32],
    pages: &[SpatialPage],
    focal: Vec3,
    predicted: Vec3,
    keep: &HashSet<u32>,
    range: f32,
) -> Vec<u32> {
    let mut items: Vec<(u32, f32)> = ids
        .iter()
        .filter_map(|&id| {
            let page = pages.get(id as usize)?;
            let dist = visual_distance(page, focal, predicted);
            let score = dist
                - if keep.contains(&id) {
                    KEEP_RANGE_BONUS
                } else {
                    0.0
                };
            (score < range).then_some((id, score))
        })
        .collect();
    items.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    items.into_iter().map(|(id, _)| id).collect()
}

fn fit_budget(ids: &[u32], pages: &[GeometryPage], budget: usize, reserved: usize) -> Vec<u32> {
    let mut used = reserved;
    let mut out = Vec::new();
    for &id in ids {
        let Some(page) = pages.get(id as usize) else {
            continue;
        };
        let Some(next) = used.checked_add(page.gpu_bytes) else {
            continue;
        };
        if next > budget {
            continue;
        }
        used = next;
        out.push(id);
    }
    out
}

fn dedup_cap(ids: impl IntoIterator<Item = u32>, cap: usize) -> Vec<u32> {
    let mut out = Vec::new();
    if cap == 0 {
        return out;
    }
    let mut seen = HashSet::new();
    for id in ids {
        if seen.insert(id) {
            out.push(id);
            if out.len() >= cap {
                break;
            }
        }
    }
    out
}

fn take_slot(free_slots: &mut Vec<u32>) -> Option<u32> {
    let (best_idx, _) = free_slots
        .iter()
        .enumerate()
        .min_by_key(|&(_, slot)| slot)?;
    Some(free_slots.swap_remove(best_idx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use serde_json::{Value, json};
    use std::io::Write;

    #[derive(Default)]
    struct FakeBackend {
        root: Option<(String, Vec<u8>, u32, u32, u32, Vec<u32>)>,
        geometry: HashMap<u32, (u32, Vec<u8>)>,
        atlas: HashMap<u32, (u32, Vec<u8>)>,
        slot_owner: HashMap<u32, u32>,
        geometry_installs: usize,
        geometry_removes: usize,
        texture_writes: usize,
        texture_removes: usize,
    }

    impl FakeBackend {
        fn reset_counts(&mut self) {
            self.geometry_installs = 0;
            self.geometry_removes = 0;
            self.texture_writes = 0;
            self.texture_removes = 0;
        }
    }

    impl SceneBackend for FakeBackend {
        fn install_virtual_scene(
            &mut self,
            key: &str,
            bytes: &[u8],
            width: u32,
            height: u32,
            side: u32,
            materials: &[u32],
        ) -> Result<(), String> {
            self.root = Some((
                key.to_string(),
                bytes.to_vec(),
                width,
                height,
                side,
                materials.to_vec(),
            ));
            Ok(())
        }

        fn install_geometry_page(
            &mut self,
            _key: &str,
            first: u32,
            count: u32,
            data: &[u8],
        ) -> Result<(), String> {
            self.geometry_installs += 1;
            self.geometry.insert(first, (count, data.to_vec()));
            Ok(())
        }

        fn remove_geometry_page(&mut self, _key: &str, first: u32) {
            self.geometry_removes += 1;
            self.geometry.remove(&first);
        }

        fn write_texture_page(
            &mut self,
            _key: &str,
            page: u32,
            slot: u32,
            rgba: &[u8],
        ) -> Result<(), String> {
            assert_eq!(rgba.len(), SLOT_BYTES);
            assert!(
                !self.slot_owner.contains_key(&slot),
                "slot {slot} overwritten without eviction"
            );
            self.texture_writes += 1;
            self.slot_owner.insert(slot, page);
            self.atlas.insert(page, (slot, rgba.to_vec()));
            Ok(())
        }

        fn remove_texture_page(&mut self, _key: &str, page: u32, slot: u32) {
            self.texture_removes += 1;
            if self.atlas.get(&page).is_some_and(|(s, _)| *s == slot) {
                self.atlas.remove(&page);
                self.slot_owner.remove(&slot);
            }
        }
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    struct GeoSpec {
        center: [f32; 3],
        radius: f32,
        gpu_bytes: usize,
    }

    fn build_archive(geo_specs: &[GeoSpec], tex_cols: u32, tex_rows: u32) -> (Vec<u8>, Vec<u8>) {
        let mut packed = Vec::new();
        let push = |packed: &mut Vec<u8>, raw: &[u8]| -> (usize, usize, usize) {
            let compressed = gzip(raw);
            let offset = packed.len();
            let length = compressed.len();
            packed.extend_from_slice(&compressed);
            (offset, length, raw.len())
        };

        let (root_offset, root_len, root_raw) = push(&mut packed, b"root-glb");
        let mut geometry = Vec::new();
        for (i, spec) in geo_specs.iter().enumerate() {
            let payload = format!("geo-page-{i}").into_bytes();
            let (offset, length, raw_size) = push(&mut packed, &payload);
            geometry.push(json!({
                "id": i,
                "center": spec.center,
                "radius": spec.radius,
                "first": i,
                "count": 1,
                "offset": offset,
                "length": length,
                "rawSize": raw_size,
                "triangles": 120,
                "coarseTriangles": 20,
                "gpuBytes": spec.gpu_bytes,
            }));
        }

        let mut tex_pages = Vec::new();
        let tile_count = tex_cols * tex_rows;
        for id in 0..tile_count {
            let rgba = vec![(id as u8).wrapping_add(1); SLOT_BYTES];
            let (offset, length, raw_size) = push(&mut packed, &rgba);
            tex_pages.push(json!({
                "id": id,
                "offset": offset,
                "length": length,
                "rawSize": raw_size,
            }));
        }

        let manifest = json!({
            "version": 1,
            "bytes": packed.len(),
            "root": {
                "offset": root_offset,
                "length": root_len,
                "rawSize": root_raw,
            },
            "geometry": geometry,
            "texture": {
                "width": tex_cols * PAGE,
                "height": tex_rows * PAGE,
                "materials": [0],
                "pages": tex_pages,
            }
        });
        (serde_json::to_vec(&manifest).unwrap(), packed)
    }

    fn camera_at(eye: [f32; 3], target: [f32; 3]) -> Camera {
        Camera {
            eye,
            target,
            fov: 60.0,
            ortho_height: None,
            ortho_min_width: None,
        }
    }

    #[test]
    fn rejects_malformed_inputs_and_manifests() {
        let (manifest_bytes, packed) = build_archive(
            &[GeoSpec {
                center: [0.0, 0.0, -5.0],
                radius: 2.0,
                gpu_bytes: 1024,
            }],
            1,
            1,
        );
        let budget = 2 * 2 * SLOT_BYTES + 4096;
        let bounds = [-10.0, -10.0, 10.0, 10.0];
        let mut backend = FakeBackend::default();

        assert!(
            VirtualScene::install_with(
                &mut backend,
                "",
                &manifest_bytes,
                packed.clone(),
                2,
                budget,
                bounds
            )
            .is_err()
        );
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &manifest_bytes,
                packed.clone(),
                0,
                budget,
                bounds
            )
            .is_err()
        );
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &manifest_bytes,
                packed.clone(),
                9,
                9 * 9 * SLOT_BYTES,
                bounds
            )
            .is_err()
        );
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &manifest_bytes,
                packed.clone(),
                2,
                2 * 2 * SLOT_BYTES - 1,
                bounds
            )
            .is_err()
        );
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &manifest_bytes,
                packed.clone(),
                2,
                budget,
                [10.0, -10.0, 10.0, 10.0]
            )
            .is_err()
        );
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &manifest_bytes,
                packed.clone(),
                2,
                budget,
                [f32::NAN, -10.0, 10.0, 10.0]
            )
            .is_err()
        );
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                b"{not json",
                packed.clone(),
                2,
                budget,
                bounds
            )
            .is_err()
        );
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &manifest_bytes,
                packed[..packed.len() - 1].to_vec(),
                2,
                budget,
                bounds
            )
            .is_err()
        );

        let base: Value = serde_json::from_slice(&manifest_bytes).unwrap();

        let mut bad_version = base.clone();
        bad_version["version"] = json!(2);
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &serde_json::to_vec(&bad_version).unwrap(),
                packed.clone(),
                2,
                budget,
                bounds
            )
            .is_err()
        );

        let mut bad_geo_id = base.clone();
        bad_geo_id["geometry"][0]["id"] = json!(1);
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &serde_json::to_vec(&bad_geo_id).unwrap(),
                packed.clone(),
                2,
                budget,
                bounds
            )
            .is_err()
        );

        let mut bad_radius = base.clone();
        bad_radius["geometry"][0]["radius"] = json!(0.0);
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &serde_json::to_vec(&bad_radius).unwrap(),
                packed.clone(),
                2,
                budget,
                bounds
            )
            .is_err()
        );

        let mut bad_tex_raw = base.clone();
        bad_tex_raw["texture"]["pages"][0]["rawSize"] = json!(16);
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &serde_json::to_vec(&bad_tex_raw).unwrap(),
                packed.clone(),
                2,
                budget,
                bounds
            )
            .is_err()
        );

        let mut bad_root_raw = base.clone();
        bad_root_raw["root"]["rawSize"] = json!(4);
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &serde_json::to_vec(&bad_root_raw).unwrap(),
                packed.clone(),
                2,
                budget,
                bounds
            )
            .is_err()
        );

        let mut truncated_root = base;
        truncated_root["root"]["rawSize"] = json!(100);
        assert!(
            VirtualScene::install_with(
                &mut backend,
                "scene",
                &serde_json::to_vec(&truncated_root).unwrap(),
                packed,
                2,
                budget,
                bounds
            )
            .is_err()
        );
    }

    #[test]
    fn visual_forecast_prioritizes_the_approach_without_displacing_the_near_field() {
        let pages: Vec<_> = [-28., 28., -5.]
            .into_iter()
            .enumerate()
            .map(|(id, x)| SpatialPage {
                id: id as u32,
                center: [x, 0., 0.],
                radius: 1.,
            })
            .collect();
        for (direction, ahead) in [(Vec3::X, 1), (-Vec3::X, 0)] {
            let ids = with_near(vec![], &pages, Vec3::ZERO, direction * 10., &HashSet::new());
            assert_eq!(ids, [2, ahead]);
        }
    }

    #[test]
    fn prioritizes_visible_and_near_pages_within_gpu_budget() {
        let specs = [
            GeoSpec {
                center: [0.0, 0.0, -8.0],
                radius: 2.0,
                gpu_bytes: 1000,
            },
            GeoSpec {
                center: [0.0, 0.0, 10.0], // behind camera, but within NEAR (24)
                radius: 2.0,
                gpu_bytes: 1000,
            },
            GeoSpec {
                center: [0.0, 0.0, -12.0], // visible, but exceeds remaining budget
                radius: 2.0,
                gpu_bytes: 5000,
            },
            GeoSpec {
                center: [0.0, 0.0, -120.0], // far outside range
                radius: 2.0,
                gpu_bytes: 500,
            },
        ];
        let (manifest, packed) = build_archive(&specs, 1, 1);
        let side = 1;
        let budget = SLOT_BYTES + 2500;
        let mut backend = FakeBackend::default();
        let mut scene = VirtualScene::install_with(
            &mut backend,
            "world",
            &manifest,
            packed,
            side,
            budget,
            [-20.0, -20.0, 20.0, 20.0],
        )
        .unwrap();

        let cam = camera_at([0.0, 0.0, 0.0], [0.0, 0.0, -10.0]);
        let more = scene.update_with(&mut backend, &cam, 720.0, 1.78).unwrap();
        assert!(!more);
        assert!(backend.geometry.contains_key(&0));
        assert!(backend.geometry.contains_key(&1));
        assert!(!backend.geometry.contains_key(&2));
        assert!(!backend.geometry.contains_key(&3));
        assert!(backend.atlas.contains_key(&0));
    }

    #[test]
    fn applies_hysteresis_and_eviction() {
        let specs = [GeoSpec {
            center: [0.0, 0.0, -40.0],
            radius: 3.0,
            gpu_bytes: 1024,
        }];
        let (manifest, packed) = build_archive(&specs, 1, 1);
        let budget = SLOT_BYTES + 4096;
        let mut backend = FakeBackend::default();
        let mut scene = VirtualScene::install_with(
            &mut backend,
            "world",
            &manifest,
            packed,
            1,
            budget,
            [-50.0, -50.0, 50.0, 50.0],
        )
        .unwrap();

        // Distance from eye to sphere surface is 37 < 42, so page 0 loads.
        let cam_near = camera_at([0.0, 0.0, 0.0], [0.0, 0.0, -40.0]);
        assert!(
            !scene
                .update_with(&mut backend, &cam_near, 720.0, 1.78)
                .unwrap()
        );
        assert!(backend.geometry.contains_key(&0));

        // Tiny move (< MOVE) skips re-ranking completely.
        backend.reset_counts();
        let cam_tiny = camera_at([0.5, 0.0, 0.5], [0.0, 0.0, -40.0]);
        assert!(
            !scene
                .update_with(&mut backend, &cam_tiny, 720.0, 1.78)
                .unwrap()
        );
        assert_eq!(backend.geometry_installs, 0);
        assert_eq!(backend.geometry_removes, 0);

        // Move back to z = 7: distance to surface is 44 > 42, but kept hysteresis
        // gives a 10-unit margin (44 - 10 = 34 < 42), so page 0 remains resident.
        let cam_margin = camera_at([0.0, 0.0, 7.0], [0.0, 0.0, -40.0]);
        assert!(
            !scene
                .update_with(&mut backend, &cam_margin, 720.0, 1.78)
                .unwrap()
        );
        assert!(backend.geometry.contains_key(&0));

        // Move far away (z = 30): distance to surface is 67, 67 - 10 = 57 >= 42 -> evicted.
        let cam_far = camera_at([0.0, 0.0, 30.0], [0.0, 0.0, -40.0]);
        assert!(
            !scene
                .update_with(&mut backend, &cam_far, 720.0, 1.78)
                .unwrap()
        );
        assert!(!backend.geometry.contains_key(&0));
        assert_eq!(backend.geometry_removes, 1);
    }

    #[test]
    fn bounds_work_per_update_and_reuses_texture_slots() {
        let specs: Vec<GeoSpec> = (0..6)
            .map(|i| GeoSpec {
                center: [(i as f32 - 2.5) * 2.0, 0.0, -10.0],
                radius: 2.0,
                gpu_bytes: 512,
            })
            .collect();
        let (manifest, packed) = build_archive(&specs, 3, 2);
        let side = 2; // 4 atlas slots for 6 texture tiles
        let budget = (side * side) as usize * SLOT_BYTES + 16_384;
        let mut backend = FakeBackend::default();
        let mut scene = VirtualScene::install_with(
            &mut backend,
            "world",
            &manifest,
            packed,
            side,
            budget,
            [-30.0, -20.0, 30.0, 20.0],
        )
        .unwrap();

        let cam = camera_at([0.0, 2.0, 12.0], [0.0, 0.0, -10.0]);

        // 6 geometry + 4 atlas = 10 total pages, capped to WORK_PER_UPDATE (4) per call.
        let more1 = scene.update_with(&mut backend, &cam, 720.0, 1.78).unwrap();
        assert!(more1);
        assert_eq!(
            backend.geometry_installs + backend.texture_writes,
            WORK_PER_UPDATE
        );

        let more2 = scene.update_with(&mut backend, &cam, 720.0, 1.78).unwrap();
        assert!(more2);
        assert_eq!(
            backend.geometry_installs + backend.texture_writes,
            WORK_PER_UPDATE * 2
        );

        let more3 = scene.update_with(&mut backend, &cam, 720.0, 1.78).unwrap();
        assert!(!more3);
        assert_eq!(backend.geometry.len(), 6);
        assert_eq!(backend.atlas.len(), 4);

        // Settled call does zero work.
        backend.reset_counts();
        assert!(!scene.update_with(&mut backend, &cam, 720.0, 1.78).unwrap());
        assert_eq!(backend.geometry_installs, 0);
        assert_eq!(backend.texture_writes, 0);

        // Move camera to the opposite side so different tiles win the 4 atlas slots.
        let cam_other = camera_at([28.0, 2.0, 18.0], [25.0, 0.0, 15.0]);
        while scene
            .update_with(&mut backend, &cam_other, 720.0, 1.78)
            .unwrap()
        {}
        assert!(backend.atlas.len() <= 4);
        assert!(backend.slot_owner.keys().all(|&slot| slot < 4));
    }

    #[test]
    fn supports_orthographic_camera_selection() {
        let specs = [
            GeoSpec {
                center: [0.0, 0.0, 0.0],
                radius: 2.0,
                gpu_bytes: 512,
            },
            GeoSpec {
                center: [100.0, 0.0, 0.0],
                radius: 2.0,
                gpu_bytes: 512,
            },
        ];
        let (manifest, packed) = build_archive(&specs, 2, 1);
        let budget = 2 * 2 * SLOT_BYTES + 4096;
        let mut backend = FakeBackend::default();
        let mut scene = VirtualScene::install_with(
            &mut backend,
            "world",
            &manifest,
            packed,
            2,
            budget,
            [-20.0, -20.0, 20.0, 20.0],
        )
        .unwrap();

        let ortho_cam = Camera {
            eye: [0.0, 80.0, 0.0],
            target: [0.0, 0.0, 0.0],
            fov: 50.0,
            ortho_height: Some(30.0),
            ortho_min_width: None,
        };
        assert!(
            !scene
                .update_with(&mut backend, &ortho_cam, 720.0, 1.78)
                .unwrap()
        );
        assert!(backend.geometry.contains_key(&0));
        assert!(!backend.geometry.contains_key(&1));
        assert!(!backend.atlas.is_empty());
    }

    fn parse_range_key(key: &str) -> (&str, usize, usize) {
        let (path, rest) = key.rsplit_once('#').unwrap();
        let (offset, length) = rest.split_once(':').unwrap();
        (path, offset.parse().unwrap(), length.parse().unwrap())
    }

    fn deliver_ranges(io: &mut crate::Io, packed: &[u8]) {
        let requests = std::mem::take(&mut io.requests);
        for key in requests {
            let (_, offset, length) = parse_range_key(&key);
            io.deliver(key, Ok(packed[offset..offset + length].to_vec()));
        }
    }

    fn open_streamed(
        io: &mut crate::Io,
        backend: &mut FakeBackend,
        manifest: &[u8],
        packed: &[u8],
        side: u32,
        budget: usize,
        bounds: [f32; 4],
    ) -> VirtualScene {
        assert!(
            VirtualScene::open_stream_with(
                io,
                backend,
                "world",
                manifest,
                "world.bin",
                side,
                budget,
                bounds
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(io.requests.len(), 1);
        deliver_ranges(io, packed);
        VirtualScene::open_stream_with(
            io,
            backend,
            "world",
            manifest,
            "world.bin",
            side,
            budget,
            bounds,
        )
        .unwrap()
        .expect("root range")
    }

    fn settle_stream(
        scene: &mut VirtualScene,
        io: &mut crate::Io,
        backend: &mut FakeBackend,
        packed: &[u8],
        camera: &Camera,
    ) {
        for _ in 0..32 {
            let more = scene.stream_with(io, backend, camera, 720.0, 1.78).unwrap();
            if io.requests.is_empty() && io.pending.is_empty() && !more {
                return;
            }
            if !io.requests.is_empty() {
                deliver_ranges(io, packed);
            }
        }
        panic!("stream did not settle");
    }

    #[test]
    fn stream_waits_for_root_without_zero_filled_archive() {
        let (manifest, packed) = build_archive(
            &[GeoSpec {
                center: [0.0, 0.0, -5.0],
                radius: 2.0,
                gpu_bytes: 1024,
            }],
            1,
            1,
        );
        let budget = 2 * 2 * SLOT_BYTES + 4096;
        let bounds = [-10.0, -10.0, 10.0, 10.0];
        let mut backend = FakeBackend::default();
        let mut io = crate::Io::default();

        assert!(
            VirtualScene::open_stream_with(
                &mut io,
                &mut backend,
                "",
                &manifest,
                "world.bin",
                2,
                budget,
                bounds
            )
            .is_err()
        );
        assert!(
            VirtualScene::open_stream_with(
                &mut io,
                &mut backend,
                "world",
                &manifest,
                "",
                2,
                budget,
                bounds
            )
            .is_err()
        );
        assert!(io.requests.is_empty());

        assert!(
            VirtualScene::open_stream_with(
                &mut io,
                &mut backend,
                "world",
                &manifest,
                "world.bin",
                2,
                budget,
                bounds
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(io.requests.len(), 1);
        let first = io.requests.pop().unwrap();
        assert!(
            VirtualScene::open_stream_with(
                &mut io,
                &mut backend,
                "world",
                &manifest,
                "world.bin",
                2,
                budget,
                bounds
            )
            .unwrap()
            .is_none()
        );
        assert!(io.requests.is_empty());
        assert!(io.pending.contains(&first));
        assert!(backend.root.is_none());

        let (_, offset, length) = parse_range_key(&first);
        io.requests.clear();
        io.deliver(first, Ok(packed[offset..offset + length].to_vec()));
        let scene = VirtualScene::open_stream_with(
            &mut io,
            &mut backend,
            "world",
            &manifest,
            "world.bin",
            2,
            budget,
            bounds,
        )
        .unwrap()
        .unwrap();
        assert!(scene.packed.is_empty());
        assert!(scene.stream.is_some());
        assert_eq!(backend.root.as_ref().unwrap().1, b"root-glb");
    }

    #[test]
    fn stream_fetches_only_desired_pages_with_bounded_inflight() {
        let specs: Vec<GeoSpec> = (0..6)
            .map(|i| GeoSpec {
                center: [(i as f32 - 2.5) * 2.0, 0.0, -10.0],
                radius: 2.0,
                gpu_bytes: 512,
            })
            .collect();
        let (manifest, packed) = build_archive(&specs, 3, 2);
        let side = 2;
        let budget = (side * side) as usize * SLOT_BYTES + 16_384;
        let mut backend = FakeBackend::default();
        let mut io = crate::Io::default();
        let mut scene = open_streamed(
            &mut io,
            &mut backend,
            &manifest,
            &packed,
            side,
            budget,
            [-30.0, -20.0, 30.0, 20.0],
        );
        let cam = camera_at([0.0, 2.0, 12.0], [0.0, 0.0, -10.0]);

        assert!(
            !scene
                .stream_with(&mut io, &mut backend, &cam, 720.0, 1.78)
                .unwrap()
        );
        assert!(io.requests.len() <= STREAM_IN_FLIGHT);
        assert_eq!(io.requests.len(), STREAM_IN_FLIGHT);
        assert_eq!(
            scene.stream.as_ref().unwrap().inflight.len(),
            STREAM_IN_FLIGHT
        );
        assert!(backend.geometry.is_empty());
        assert!(backend.atlas.is_empty());

        let requested = std::mem::take(&mut io.requests);
        assert!(
            !scene
                .stream_with(&mut io, &mut backend, &cam, 720.0, 1.78)
                .unwrap()
        );
        assert!(io.requests.is_empty());
        assert_eq!(io.pending.len(), STREAM_IN_FLIGHT);

        deliver_ranges_from(&mut io, &packed, &requested);
        settle_stream(&mut scene, &mut io, &mut backend, &packed, &cam);
        assert_eq!(backend.geometry.len(), 6);
        assert_eq!(backend.atlas.len(), 4);
        assert!(scene.packed.is_empty());
        assert!(scene.stream.as_ref().unwrap().compressed.is_empty());
        assert!(scene.stream.as_ref().unwrap().inflight.is_empty());
        assert!(io.files.is_empty());
    }

    fn deliver_ranges_from(io: &mut crate::Io, packed: &[u8], requests: &[String]) {
        for key in requests {
            let (_, offset, length) = parse_range_key(key);
            io.deliver(key.clone(), Ok(packed[offset..offset + length].to_vec()));
        }
        io.requests.clear();
    }

    #[test]
    fn stream_skips_far_pages_and_evicts_obsolete_bytes() {
        let specs = [
            GeoSpec {
                center: [0.0, 0.0, -8.0],
                radius: 2.0,
                gpu_bytes: 1000,
            },
            GeoSpec {
                center: [0.0, 0.0, -120.0],
                radius: 2.0,
                gpu_bytes: 500,
            },
        ];
        let (manifest, packed) = build_archive(&specs, 1, 1);
        let budget = SLOT_BYTES + 4096;
        let mut backend = FakeBackend::default();
        let mut io = crate::Io::default();
        let mut scene = open_streamed(
            &mut io,
            &mut backend,
            &manifest,
            &packed,
            1,
            budget,
            [-20.0, -20.0, 20.0, 20.0],
        );

        let cam_near = camera_at([0.0, 0.0, 0.0], [0.0, 0.0, -10.0]);
        let mut seen_offsets = HashSet::new();
        for _ in 0..32 {
            let more = scene
                .stream_with(&mut io, &mut backend, &cam_near, 720.0, 1.78)
                .unwrap();
            for key in io.requests.iter().chain(io.pending.iter()) {
                seen_offsets.insert(parse_range_key(key).1);
            }
            if io.requests.is_empty() && io.pending.is_empty() && !more {
                break;
            }
            if !io.requests.is_empty() {
                deliver_ranges(&mut io, &packed);
            }
        }
        assert!(backend.geometry.contains_key(&0));
        assert!(!backend.geometry.contains_key(&1));
        assert!(!seen_offsets.contains(&scene.geometry_pages[1].offset));

        let cam_far = camera_at([0.0, 0.0, 80.0], [0.0, 0.0, 70.0]);
        settle_stream(&mut scene, &mut io, &mut backend, &packed, &cam_far);
        assert!(!backend.geometry.contains_key(&0));
        assert!(scene.stream.as_ref().unwrap().compressed.is_empty());
        assert!(scene.stream.as_ref().unwrap().inflight.is_empty());
    }

    #[test]
    fn stream_rejects_mismatched_ranges_and_packed_update() {
        let (manifest, packed) = build_archive(
            &[GeoSpec {
                center: [0.0, 0.0, -5.0],
                radius: 2.0,
                gpu_bytes: 1024,
            }],
            1,
            1,
        );
        let budget = 2 * 2 * SLOT_BYTES + 4096;
        let bounds = [-10.0, -10.0, 10.0, 10.0];
        let mut backend = FakeBackend::default();
        let mut io = crate::Io::default();
        assert!(
            VirtualScene::open_stream_with(
                &mut io,
                &mut backend,
                "world",
                b"{not json",
                "world.bin",
                2,
                budget,
                bounds
            )
            .is_err()
        );

        assert!(
            VirtualScene::open_stream_with(
                &mut io,
                &mut backend,
                "world",
                &manifest,
                "world.bin",
                2,
                budget,
                bounds
            )
            .unwrap()
            .is_none()
        );
        let key = io.requests[0].clone();
        io.requests.clear();
        io.deliver(key, Ok(vec![1, 2, 3]));
        assert!(
            VirtualScene::open_stream_with(
                &mut io,
                &mut backend,
                "world",
                &manifest,
                "world.bin",
                2,
                budget,
                bounds
            )
            .is_err()
        );

        let mut io = crate::Io::default();
        let mut scene = open_streamed(&mut io, &mut backend, &manifest, &packed, 2, budget, bounds);
        let cam = camera_at([0.0, 0.0, 0.0], [0.0, 0.0, -5.0]);
        assert!(scene.update_with(&mut backend, &cam, 720.0, 1.78).is_err());

        let mut packed_scene =
            VirtualScene::install_with(&mut backend, "world", &manifest, packed, 2, budget, bounds)
                .unwrap();
        assert!(
            packed_scene
                .stream_with(&mut io, &mut backend, &cam, 720.0, 1.78)
                .is_err()
        );
    }

    fn try_install(manifest: &[u8], packed: Vec<u8>) -> Result<VirtualScene, String> {
        let mut backend = FakeBackend::default();
        VirtualScene::install_with(
            &mut backend,
            "scene",
            manifest,
            packed,
            2,
            2 * 2 * SLOT_BYTES + 4096,
            [-10.0, -10.0, 10.0, 10.0],
        )
    }

    fn two_page_archive() -> (Value, Vec<u8>, Vec<u8>) {
        let (manifest_bytes, packed) = build_archive(
            &[
                GeoSpec {
                    center: [0.0, 0.0, -5.0],
                    radius: 2.0,
                    gpu_bytes: 1024,
                },
                GeoSpec {
                    center: [4.0, 0.0, -5.0],
                    radius: 2.0,
                    gpu_bytes: 1024,
                },
            ],
            2,
            1,
        );
        let manifest = serde_json::from_slice(&manifest_bytes).unwrap();
        (manifest, manifest_bytes, packed)
    }

    #[test]
    fn rejects_malicious_range_overflows() {
        let (base, _, packed) = two_page_archive();
        let mut overflow_root = base.clone();
        overflow_root["root"]["offset"] = json!(usize::MAX);
        overflow_root["root"]["length"] = json!(2);
        assert!(try_install(&serde_json::to_vec(&overflow_root).unwrap(), packed.clone()).is_err());

        let mut overflow_geo = base.clone();
        overflow_geo["geometry"][0]["offset"] = json!(packed.len() - 1);
        overflow_geo["geometry"][0]["length"] = json!(8);
        assert!(try_install(&serde_json::to_vec(&overflow_geo).unwrap(), packed.clone()).is_err());

        let mut overflow_tex = base.clone();
        overflow_tex["texture"]["pages"][0]["offset"] = json!(usize::MAX - 3);
        overflow_tex["texture"]["pages"][0]["length"] = json!(8);
        assert!(try_install(&serde_json::to_vec(&overflow_tex).unwrap(), packed.clone()).is_err());

        let mut zero_length = base;
        zero_length["geometry"][1]["length"] = json!(0);
        assert!(try_install(&serde_json::to_vec(&zero_length).unwrap(), packed).is_err());
    }

    #[test]
    fn rejects_overlapping_page_ranges() {
        let (base, _, packed) = two_page_archive();
        let mut overlap_geo = base.clone();
        overlap_geo["geometry"][1]["offset"] = overlap_geo["geometry"][0]["offset"].clone();
        overlap_geo["geometry"][1]["length"] = overlap_geo["geometry"][0]["length"].clone();
        assert!(try_install(&serde_json::to_vec(&overlap_geo).unwrap(), packed.clone()).is_err());

        let mut overlap_root = base.clone();
        overlap_root["geometry"][0]["offset"] = overlap_root["root"]["offset"].clone();
        overlap_root["geometry"][0]["length"] = overlap_root["root"]["length"].clone();
        assert!(try_install(&serde_json::to_vec(&overlap_root).unwrap(), packed.clone()).is_err());

        let mut overlap_tex = base;
        overlap_tex["texture"]["pages"][1]["offset"] =
            overlap_tex["texture"]["pages"][0]["offset"].clone();
        overlap_tex["texture"]["pages"][1]["length"] =
            overlap_tex["texture"]["pages"][0]["length"].clone();
        assert!(try_install(&serde_json::to_vec(&overlap_tex).unwrap(), packed).is_err());
    }

    #[test]
    fn rejects_duplicate_page_ids() {
        let (base, manifest_bytes, packed) = two_page_archive();
        assert!(try_install(&manifest_bytes, packed.clone()).is_ok());

        let mut dup_geo = base.clone();
        dup_geo["geometry"][1]["id"] = json!(0);
        assert!(try_install(&serde_json::to_vec(&dup_geo).unwrap(), packed.clone()).is_err());

        let mut dup_tex = base;
        dup_tex["texture"]["pages"][1]["id"] = json!(0);
        assert!(try_install(&serde_json::to_vec(&dup_tex).unwrap(), packed).is_err());
    }

    #[test]
    fn rejects_invalid_geometry_values() {
        let (base, _, packed) = two_page_archive();

        let mut inf_center = base.clone();
        inf_center["geometry"][0]["center"] = json!([0.0, 0.0, 1e39]);
        assert!(try_install(&serde_json::to_vec(&inf_center).unwrap(), packed.clone()).is_err());

        let mut bad_count = base.clone();
        bad_count["geometry"][0]["count"] = json!(0);
        assert!(try_install(&serde_json::to_vec(&bad_count).unwrap(), packed.clone()).is_err());

        let mut huge_count = base.clone();
        huge_count["geometry"][0]["count"] = json!(257);
        assert!(try_install(&serde_json::to_vec(&huge_count).unwrap(), packed.clone()).is_err());

        let mut overflow_span = base.clone();
        overflow_span["geometry"][0]["first"] = json!(u32::MAX);
        overflow_span["geometry"][0]["count"] = json!(1);
        assert!(try_install(&serde_json::to_vec(&overflow_span).unwrap(), packed.clone()).is_err());

        let mut overlap_span = base.clone();
        overlap_span["geometry"][1]["first"] = json!(0);
        overlap_span["geometry"][1]["count"] = json!(1);
        assert!(try_install(&serde_json::to_vec(&overlap_span).unwrap(), packed.clone()).is_err());

        let mut bad_triangles = base;
        bad_triangles["geometry"][0]["coarseTriangles"] = json!(120);
        bad_triangles["geometry"][0]["triangles"] = json!(120);
        assert!(try_install(&serde_json::to_vec(&bad_triangles).unwrap(), packed).is_err());
    }

    #[test]
    fn rejects_unbounded_compressed_output() {
        let raw = vec![7u8; 64];
        let gz = gzip(&raw);
        assert_eq!(gunzip_bounded(&gz, 64).unwrap(), raw);
        assert!(gunzip_bounded(&gz, 32).is_err());
        assert!(gunzip_bounded(&gz, MAX_RAW_PAGE_BYTES + 1).is_err());

        let mut trailing = gz.clone();
        trailing.push(0);
        assert!(gunzip_bounded(&trailing, 64).is_err());

        let (base, _, packed) = two_page_archive();
        let mut huge_raw = base.clone();
        huge_raw["geometry"][0]["rawSize"] = json!(MAX_RAW_PAGE_BYTES + 1);
        assert!(try_install(&serde_json::to_vec(&huge_raw).unwrap(), packed.clone()).is_err());

        let mut short_root = base.clone();
        short_root["root"]["rawSize"] = json!(4);
        assert!(try_install(&serde_json::to_vec(&short_root).unwrap(), packed.clone()).is_err());

        let mut short_page = base;
        let actual = short_page["geometry"][0]["rawSize"].as_u64().unwrap();
        short_page["geometry"][0]["rawSize"] = json!(actual - 1);
        let mut backend = FakeBackend::default();
        let mut scene = VirtualScene::install_with(
            &mut backend,
            "scene",
            &serde_json::to_vec(&short_page).unwrap(),
            packed,
            2,
            2 * 2 * SLOT_BYTES + 4096,
            [-10.0, -10.0, 10.0, 10.0],
        )
        .unwrap();
        let cam = camera_at([0.0, 0.0, 0.0], [0.0, 0.0, -5.0]);
        assert!(scene.update_with(&mut backend, &cam, 720.0, 1.78).is_err());
    }

    #[test]
    fn stream_ignores_repeated_stale_responses() {
        let specs = [
            GeoSpec {
                center: [0.0, 0.0, -8.0],
                radius: 2.0,
                gpu_bytes: 1000,
            },
            GeoSpec {
                center: [0.0, 0.0, -120.0],
                radius: 2.0,
                gpu_bytes: 500,
            },
        ];
        let (manifest, packed) = build_archive(&specs, 1, 1);
        let budget = SLOT_BYTES + 4096;
        let mut backend = FakeBackend::default();
        let mut io = crate::Io::default();
        let mut scene = open_streamed(
            &mut io,
            &mut backend,
            &manifest,
            &packed,
            1,
            budget,
            [-20.0, -20.0, 20.0, 20.0],
        );

        let cam_near = camera_at([0.0, 0.0, 0.0], [0.0, 0.0, -10.0]);
        assert!(
            !scene
                .stream_with(&mut io, &mut backend, &cam_near, 720.0, 1.78)
                .unwrap()
        );
        assert!(!io.requests.is_empty());
        let stale = io.requests.clone();

        let cam_far = camera_at([0.0, 0.0, 80.0], [0.0, 0.0, 70.0]);
        assert!(
            !scene
                .stream_with(&mut io, &mut backend, &cam_far, 720.0, 1.78)
                .unwrap()
        );

        deliver_ranges_from(&mut io, &packed, &stale);
        assert!(
            !scene
                .stream_with(&mut io, &mut backend, &cam_far, 720.0, 1.78)
                .unwrap()
        );
        deliver_ranges_from(&mut io, &packed, &stale);
        assert!(
            !scene
                .stream_with(&mut io, &mut backend, &cam_far, 720.0, 1.78)
                .unwrap()
        );
        assert!(!backend.geometry.contains_key(&0));
        assert!(scene.stream.as_ref().unwrap().compressed.is_empty());
        assert!(scene.stream.as_ref().unwrap().inflight.is_empty());

        settle_stream(&mut scene, &mut io, &mut backend, &packed, &cam_near);
        assert!(backend.geometry.contains_key(&0));
        deliver_ranges_from(&mut io, &packed, &stale);
        assert!(
            !scene
                .stream_with(&mut io, &mut backend, &cam_near, 720.0, 1.78)
                .unwrap()
        );
        assert!(backend.geometry.contains_key(&0));
    }
}

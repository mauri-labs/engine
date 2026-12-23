//! Native window and deterministic offscreen capture. Accepts any project's GameLogic.
use engine_core::SlotStore;
use engine_core::{FileSlots, GameLogic, Input, Runtime, SaveDocument};
use engine_render::{Frame, Renderer};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use winit::{
    application::ApplicationHandler,
    event::{ElementState, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    window::{Window, WindowId},
};

fn instance() -> wgpu::Instance {
    wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..Default::default()
    })
}
fn canonical_dir(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
    .canonicalize()
    .map_err(|e| e.to_string())
}

/// Checkpoint store selection for the native host. Settings stay on disk separately.
mod checkpoint {
    use super::*;

    pub(super) fn player_directory(game_id: &str) -> Result<PathBuf, String> {
        let base = if let Some(path) = std::env::var_os("ENGINE_SAVE_DIR") {
            PathBuf::from(path)
        } else if cfg!(target_os = "windows") {
            PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Missing LOCALAPPDATA for saves")?)
                .join("EngineSDK")
        } else if cfg!(target_os = "macos") {
            PathBuf::from(std::env::var_os("HOME").ok_or("Missing HOME for saves")?)
                .join("Library/Application Support/EngineSDK")
        } else {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
                .ok_or("Missing user data directory for saves")?
                .join("engine-sdk")
        };
        // Encode bytes so names from different games never collide on case-insensitive volumes.
        let id: String = game_id.bytes().map(|b| format!("{b:02x}")).collect();
        Ok(base.join(id))
    }

    /// Prefer a caller-supplied store; otherwise use the default per-game file directory.
    pub(super) fn select(
        game_id: &str,
        custom: Option<Box<dyn SlotStore>>,
    ) -> Result<Box<dyn SlotStore>, String> {
        Ok(match custom {
            Some(slots) => slots,
            None => Box::new(FileSlots::new(player_directory(game_id)?)),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::select;
        use engine_core::{MemorySlots, SlotStore};

        #[test]
        fn selects_memory_slots_without_window() {
            let memory = MemorySlots::default();
            memory.write("quick", "{\"tick\":1}").unwrap();
            let backend = select("demo.game", Some(Box::new(memory))).unwrap();
            assert_eq!(backend.read("quick").unwrap(), "{\"tick\":1}");
            assert_eq!(backend.list().unwrap(), vec!["quick".to_owned()]);
        }
    }
}
#[derive(Default)]
struct Assets {
    namespace: String,
    loaded: HashSet<String>,
    failed: HashSet<String>,
    selections: HashMap<String, Selection>,
}
struct Selection {
    primary: String,
    alternate: String,
    far: bool,
}

fn far_lod(distance_sq: f32, switch: f32, hysteresis: f32, previous: Option<bool>) -> bool {
    let threshold = match previous {
        Some(true) => switch * (1. - hysteresis),
        Some(false) => switch * (1. + hysteresis),
        None => switch,
    };
    if previous == Some(true) {
        distance_sq >= threshold * threshold
    } else {
        distance_sq > threshold * threshold
    }
}

impl Assets {
    // Staged scenes may use the same relative filenames for different GLBs.
    fn staged() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self {
            namespace: format!("scene:{}:", NEXT.fetch_add(1, Ordering::Relaxed)),
            ..Default::default()
        }
    }
    fn install(
        &mut self,
        surface: &mut Renderer,
        dir: &Path,
        root: &Path,
        key: &str,
    ) -> Result<(), String> {
        if self.loaded.contains(key) {
            return Ok(());
        }
        let path = dir
            .join(key)
            .canonicalize()
            .map_err(|e| format!("{key}: {e}"))?;
        if !path.starts_with(root) {
            return Err(format!("Asset path outside project: {key}"));
        }
        let bytes = std::fs::read(&path).map_err(|e| format!("{key}: {e}"))?;
        surface
            .install_glb(&format!("{}{key}", self.namespace), &bytes)
            .map_err(|e| format!("{key}: {e}"))?;
        self.loaded.insert(key.into());
        Ok(())
    }
    fn load_frame(
        &mut self,
        surface: &mut Renderer,
        dir: &Path,
        root: &Path,
        json: &str,
    ) -> Result<Frame, String> {
        self.resolve_frame(surface, dir, root, serde_json::from_str(json).map_err(|e| e.to_string())?)
    }
    fn resolve_frame(&mut self, surface: &mut Renderer, dir: &Path, root: &Path, mut frame: Frame) -> Result<Frame, String> {
        self.prepare_frame(surface, dir, root, &mut frame)?;
        Ok(frame)
    }
    fn prepare_frame(&mut self, surface: &mut Renderer, dir: &Path, root: &Path, frame: &mut Frame) -> Result<Vec<(usize,String)>, String> {
        let mut used = HashSet::new();
        let mut lod_entities = HashSet::new();
        let mut candidates = HashSet::new();
        for entity in frame.entities.iter_mut().filter(|e| e.visible) {
            let Some(primary) = &entity.asset else {
                continue;
            };
            let Some(lod) = &entity.lod else {
                self.install(surface, dir, root, primary)?;
                used.insert(primary.clone());
                continue;
            };
            lod_entities.insert(entity.id.clone());
            candidates.insert(primary.clone());
            candidates.insert(lod.asset.clone());
            let previous = self
                .selections
                .get(&entity.id)
                .filter(|p| p.primary == *primary && p.alternate == lod.asset)
                .map(|p| p.far);
            let mut distance_sq = entity
                .position
                .iter()
                .zip(frame.camera.eye)
                .map(|(a, b)| (a - b) * (a - b))
                .sum();
            if let Some(screen) = &lod.screen {
                let (width, height) = surface.viewport();
                let camera = &frame.camera;
                let span = if let Some(h) = camera.ortho_height {
                    h.max(camera.ortho_min_width.unwrap_or(0.) * height as f32 / width as f32)
                } else {
                    let axis = std::array::from_fn::<_, 3, _>(|i| camera.target[i] - camera.eye[i]);
                    let length = axis.iter().map(|v| v * v).sum::<f32>().sqrt();
                    let depth = if length > 0. {
                        (0..3).map(|i| (entity.position[i] - camera.eye[i]) * axis[i] / length).sum()
                    } else { camera.eye[2] - entity.position[2] };
                    2. * depth.max(0.03) * (camera.fov.clamp(5., 160.).to_radians() * 0.5).tan()
                };
                let diameter = screen.diameter * entity.scale.iter().map(|v| v.abs()).fold(0., f32::max);
                distance_sq = (screen.pixels * span / (height as f32 * diameter)).powi(2);
            }
            let mut far = far_lod(distance_sq, if lod.screen.is_some() { 1. } else { lod.distance }, lod.hysteresis, previous);
            let desired = if far { &lod.asset } else { primary };
            if !self.failed.contains(desired) {
                if let Err(e) = self.install(surface, dir, root, desired) {
                    eprintln!("LOD unavailable: {e}");
                    self.failed.insert(desired.clone());
                }
            }
            if self.failed.contains(desired) {
                far = !far;
                self.install(surface, dir, root, if far { &lod.asset } else { primary })?;
            }
            self.selections.insert(
                entity.id.clone(),
                Selection {
                    primary: primary.clone(),
                    alternate: lod.asset.clone(),
                    far,
                },
            );
            used.insert(if far { lod.asset.clone() } else { primary.clone() });
        }
        self.loaded.retain(|key| {
            if used.contains(key) {
                true
            } else {
                surface.unload_glb(&format!("{}{key}", self.namespace));
                false
            }
        });
        self.failed.retain(|key| candidates.contains(key));
        self.selections.retain(|id, _| lod_entities.contains(id));
        let mut originals = Vec::new();
        for (index, entity) in frame.entities.iter_mut().enumerate() {
            let Some(primary) = &mut entity.asset else { continue };
            let far = self.selections.get(&entity.id).is_some_and(|s| s.far);
            if far || !self.namespace.is_empty() {
                let selected = if far { &entity.lod.as_ref().unwrap().asset } else { &*primary };
                let key = format!("{}{selected}", self.namespace);
                originals.push((index, std::mem::replace(primary, key)));
            }
        }
        Ok(originals)
    }
    fn clear(&mut self, r: &mut Renderer) {
        for key in self.loaded.drain() {
            r.unload_glb(&format!("{}{key}", self.namespace));
        }
        self.selections.clear();
        self.failed.clear();
    }
}
pub fn capture(
    frame_json: &str,
    assets: &Path,
    out: &Path,
    width: u32,
    height: u32,
    time: f32,
) -> Result<String, String> {
    capture_with_debug(frame_json, assets, out, width, height, time, None)
}

fn requested_samples() -> Result<u32, String> {
    match std::env::var("ENGINE_MSAA").as_deref() {
        Ok("4") => Ok(4),
        Ok("1") | Err(std::env::VarError::NotPresent) => Ok(1),
        _ => Err("ENGINE_MSAA must be 1 or 4".into()),
    }
}

fn parse_local_shadow_light(value: Option<&std::ffi::OsStr>) -> Result<Option<usize>, String> {
    match value.map(std::ffi::OsStr::to_str) {
        None => Ok(None),
        Some(Some("0")) => Ok(Some(0)),
        Some(Some("1")) => Ok(Some(1)),
        Some(Some("2")) => Ok(Some(2)),
        Some(Some("3")) => Ok(Some(3)),
        _ => Err("ENGINE_LOCAL_SHADOW_LIGHT must be 0, 1, 2, or 3".into()),
    }
}

fn requested_local_shadow_light() -> Result<Option<usize>, String> {
    parse_local_shadow_light(std::env::var_os("ENGINE_LOCAL_SHADOW_LIGHT").as_deref())
}

/// Offscreen capture of a simulation frame with the same diagnostics as the window.
pub fn capture_with_debug(
    frame_json: &str,
    assets: &Path,
    out: &Path,
    width: u32,
    height: u32,
    time: f32,
    snapshot: Option<&engine_core::PhysicsDebugSnapshot>,
) -> Result<String, String> {
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return Err("Capture size must be between 1 and 8192".into());
    }
    let mut r = pollster::block_on(Renderer::with_samples(&instance(), None, width, height, requested_samples()?))?;
    r.set_local_shadow_light(requested_local_shadow_light()?);
    r.set_physics_debug(snapshot)?;
    let assets = canonical_dir(assets)?;
    let frame = Assets::default().load_frame(&mut r, &assets, &assets, frame_json)?;
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let tex = r.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Capture"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: r.format(),
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    r.draw(&tex.create_view(&Default::default()), &frame, time)?;
    let pitch = (width * 4).div_ceil(256) * 256;
    let buf = r.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Capture readback"),
        size: pitch as u64 * height as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = r.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch),
                rows_per_image: None,
            },
        },
        size,
    );
    r.queue.submit(Some(enc.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    buf.slice(..).map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    r.device
        .poll(wgpu::PollType::Wait)
        .map_err(|e| e.to_string())?;
    rx.recv()
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let mapped = buf.slice(..).get_mapped_range();
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for row in mapped.chunks_exact(pitch as usize) {
        pixels.extend_from_slice(&row[..width as usize * 4]);
    }
    image::save_buffer(out, &pixels, width, height, image::ColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(r.backend)
}

struct Host<G: GameLogic> {
    game: Runtime<G>,
    assets: PathBuf,
    project_root: PathBuf,
    scene_file: PathBuf,
    game_id: String,
    checkpoints: Box<dyn SlotStore>,
    resources: Assets,
    #[cfg(target_os = "macos")]
    audio: crate::native_audio::NativeAudio,
    history: engine_core::FrameHistory,
    profile_frames: bool,
    physics_debug: bool,
    last_debug_frame: Option<(u64, u64)>,
    presentation: crate::frame_delta::Presentation,
    window: Option<Arc<Window>>,
    surface: Option<wgpu::Surface<'static>>,
    renderer: Option<Renderer>,
    ui: Option<crate::native_ui::NativeUi>,
    keys: HashSet<KeyCode>,
    bindings: crate::native_input::Bindings,
    fire: bool,
    restart: bool,
    last: Option<Instant>,
    error: Option<String>,
}
impl<G: GameLogic> Host<G> {
    fn open(&mut self, el: &ActiveEventLoop) -> Result<(), String> {
        let w = Arc::new(
            el.create_window(Window::default_attributes().with_title("Game"))
                .map_err(|e| e.to_string())?,
        );
        let i = instance();
        let s = i.create_surface(w.clone()).map_err(|e| e.to_string())?;
        let size = w.inner_size();
        let mut r = pollster::block_on(Renderer::with_samples(&i, Some(&s), size.width, size.height, requested_samples()?))?;
        r.set_local_shadow_light(requested_local_shadow_light()?);
        r.configure(&s);
        match self.settings_slots().and_then(|slots| crate::native_input::Bindings::load(&slots)) {
            Ok(bindings) => self.bindings = bindings,
            Err(err) => eprintln!("Keyboard settings: {err}"),
        }
        self.ui = crate::native_ui::NativeUi::load(&self.project_root, &w, &r)?;
        self.window = Some(w);
        self.surface = Some(s);
        self.renderer = Some(r);
        self.last = None;
        Ok(())
    }
    fn settings_slots(&self) -> Result<FileSlots, String> {
        Ok(FileSlots::new(
            checkpoint::player_directory(&self.game_id)?.join("settings"),
        ))
    }
    fn save_slot(&self, slot: &str) -> Result<(), String> {
        let scene = self
            .scene_file
            .strip_prefix(&self.project_root)
            .map_err(|e| e.to_string())?
            .to_str()
            .ok_or("Scene path must be UTF-8")?
            .replace(std::path::MAIN_SEPARATOR, "/");
        self.checkpoints
            .write(slot, &self.game.save_json(&self.game_id, &scene)?)
            .map_err(|e| e.to_string())
    }
    fn load_slot(&mut self, slot: &str) -> Result<(), String> {
        let text = self.checkpoints.read(slot).map_err(|e| e.to_string())?;
        let d = SaveDocument::parse(&text, &self.game_id)?;
        self.switch_scene(self.project_root.join(&d.scene), Some(d))
    }
    fn switch_scene(
        &mut self,
        path: PathBuf,
        checkpoint: Option<SaveDocument>,
    ) -> Result<(), String> {
        let next = path.canonicalize().map_err(|e| e.to_string())?;
        if !next.starts_with(&self.project_root) {
            return Err("Scene outside project root".into());
        }
        let source = std::fs::read_to_string(&next).map_err(|e| e.to_string())?;
        let mut candidate = if let Some(save) = checkpoint {
            Runtime::<G>::from_save(&source, &self.game_id, save)?
        } else {
            Runtime::from_json(&source)?
        };
        candidate.world.set_physics_debug_enabled(self.physics_debug);
        let directory = next.parent().ok_or("Missing level directory")?.to_owned();
        let renderer = self.renderer.as_mut().ok_or("No active renderer")?;
        let mut resources = Assets::staged();
        if let Err(err) = resources.resolve_frame(
            renderer,
            &directory,
            &self.project_root,
            rmp_serde::from_slice(&candidate.frame_bytes(false)).map_err(|e| e.to_string())?,
        ) {
            resources.clear(renderer);
            return Err(err);
        }
        #[cfg(target_os = "macos")]
        self.audio.clear();
        self.resources.clear(renderer);
        self.resources = resources;
        self.scene_file = next;
        self.game = candidate;
        self.history = Default::default();
        self.assets = directory;
        self.fire = false;
        self.restart = false;
        self.keys.clear();
        self.last = None;
        Ok(())
    }
    fn set_paused(&mut self, on: bool) {
        if let Some(ui) = self.ui.as_mut() {
            ui.paused = on;
        }
        self.last = None;
        self.keys.clear();
        self.fire = false;
        self.restart = false;
    }
    fn set_keyboard(&mut self, action: &str, code: &str) -> Result<(), String> {
        let next = if action == "reset" {
            crate::native_input::Bindings::default()
        } else {
            self.bindings.change(action, code)?
        };
        next.save(&self.settings_slots()?)?;
        self.bindings = next;
        self.keys.clear();
        self.fire = false;
        self.restart = false;
        Ok(())
    }
    fn ui_action(&mut self, name: &str, slot: &str) {
        let result = match name {
            "pause" | "resume" => {
                self.set_paused(name == "pause");
                Ok(())
            }
            "interact" | "restart" => {
                self.set_paused(false);
                self.fire = name == "interact";
                self.restart = name == "restart";
                Ok(())
            }
            name if name.starts_with("keyboard:") => self.set_keyboard(&name[9..], slot),
            #[cfg(target_os = "macos")]
            "sound" => {
                self.audio.toggle();
                if let Some(ui) = self.ui.as_mut() { ui.muted = self.audio.muted; }
                Ok(())
            }
            "save" => self.save_slot(slot),
            "load" => self.load_slot(slot),
            name if name.starts_with("command:") => {
                self.last_debug_frame = None;
                self.game.command(&name["command:".len()..])
            }
            _ => Err(format!("Unknown native UI action {name}")),
        };
        if let Err(error) = result {
            if matches!(name, "save" | "load") {
                eprintln!("Checkpoint: {error}");
            } else {
                eprintln!("Game UI: {error}");
            }
            if let Some(ui) = self.ui.as_mut() {
                ui.feedback("failure", "Action failed", Some(&error));
            }
        } else if let Some(ui) = self.ui.as_mut() {
            if name == "save" {
                ui.feedback("saved", "Game saved", None);
            }
            if name == "load" {
                ui.feedback("loaded", "Game loaded", None);
            }
        }
    }
    fn advance(&mut self) {
        let now = Instant::now();
        let pressed = |action| i32::from(self.bindings.held(action, &self.keys)) as f32;
        let input = Input {
            x: pressed(1) - pressed(0),
            z: pressed(3) - pressed(2),
            interact: std::mem::take(&mut self.fire),
            restart: std::mem::take(&mut self.restart),
        };
        #[cfg(target_os = "macos")]
        if input.restart { self.audio.clear(); }
        self.game.step(
            self.last
                .take()
                .map_or(0., |prev| (now - prev).as_secs_f64())
                .min(0.1),
            input,
        );
        self.last = Some(now);
        #[cfg(target_os = "macos")]
        for event in &self.game.world.game_events {
            self.audio.event(event, &self.game.world.camera);
        }
        for event in self
            .game
            .world
            .game_events
            .iter()
            .filter(|e| e.kind == "save_game")
        {
            if let Err(e) = self.save_slot(if event.name.is_empty() {
                "quick"
            } else {
                &event.name
            }) {
                eprintln!("Game save: {e}");
            }
        }
        if let Some(request) = self
            .game
            .world
            .game_events
            .iter()
            .find(|e| e.kind == "load_scene" || e.kind == "load_game")
        {
            let result = if request.kind == "load_game" {
                let slot = request.name.clone();
                self.load_slot(if slot.is_empty() { "quick" } else { &slot })
            } else {
                self.switch_scene(self.assets.join(&request.name), None)
            };
            if let Err(error) = result {
                eprintln!("Scene load: {error}");
            }
        }
    }
    fn frame(&mut self) -> Result<(), String> {
        if self.renderer.is_none() {
            return Ok(());
        }
        let start = self.profile_frames.then(Instant::now);
        if !self.ui.as_ref().is_some_and(|ui| ui.paused) {
            self.advance();
        }
        let r = self.renderer.as_mut().expect("renderer checked above");
        let after_sim = self.profile_frames.then(Instant::now);
        let bytes = self.history.encode(&self.game, !self.physics_debug, false);
        let after_encode = self.profile_frames.then(Instant::now);
        self.presentation.apply(&bytes)?;
        let after_apply = self.profile_frames.then(Instant::now);
        let frame = &mut self.presentation.frame;
        let originals = self.resources.prepare_frame(r, &self.assets, &self.project_root, frame)?;
        if self.physics_debug {
            let world = &self.game.world;
            let stamp = (world.scene_id(), world.tick);
            if self.last_debug_frame != Some(stamp) {
                r.set_physics_debug(Some(&world.physics_debug()))?;
                self.last_debug_frame = Some(stamp);
            }
        }
        let hud = &self.game.world.hud;
        self.window.as_ref().unwrap().set_title(&format!(
            "{}  ·  {}  ·  {}",
            hud.title, hud.status, hud.score
        ));
        let mut actions = Vec::new();
        let tick = self.game.world.tick;
        let window = self.window.as_ref().unwrap();
        let rendered = r.render_surface_with_overlay(
            self.surface.as_ref().unwrap(),
            &frame,
            tick as f32 / 60.,
            |renderer, view| {
                if let Some(ui) = self.ui.as_mut() {
                    ui.draw(renderer, view, window, hud, tick, &self.bindings, &mut actions)?;
                }
                Ok(())
            },
        );
        for (i, asset) in originals { frame.entities[i].asset = Some(asset); }
        rendered?;
        if let (Some(start), Some(sim), Some(encode), Some(apply)) = (start, after_sim, after_encode, after_apply) {
            let end = Instant::now();
            let ms = |from: Instant, to: Instant| (to-from).as_secs_f64() * 1000.;
            eprintln!("{}", serde_json::json!({
                "type": "sdkFrame", "tick": tick, "framePacketBytes": bytes.len(),
                "frameEntitiesExamined":self.history.entities_examined(), "frameFullScan":self.history.full_scan(),
                "frameCpuMs": {"simulationAndEvents":ms(start, sim),"deltaEncode":ms(sim,encode),
                    "deltaApply":ms(encode,apply),"presentAndUi":ms(apply,end)},
                "graphics":r.stats(),
            }));
        }
        for action in actions {
            self.ui_action(&action.name, &action.slot);
        }
        Ok(())
    }
}
impl<G: GameLogic> ApplicationHandler for Host<G> {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_none() {
            if let Err(e) = self.open(el) {
                self.error = Some(e);
                el.exit();
            }
        }
    }
    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let consumed = if let (Some(ui), Some(window)) = (&mut self.ui, &self.window) {
            ui.event(window, &event)
        } else {
            false
        };
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                if let (Some(r), Some(s)) = (self.renderer.as_mut(), self.surface.as_ref()) {
                    r.resize(size.width, size.height);
                    r.configure(s);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(k) = event.physical_key {
                    if k == KeyCode::F3 {
                        if event.state == ElementState::Pressed && !event.repeat {
                            self.physics_debug = !self.physics_debug;
                            self.last_debug_frame = None;
                            self.game.world.set_physics_debug_enabled(self.physics_debug);
                            if !self.physics_debug {
                                if let Some(r) = &mut self.renderer {
                                    r.clear_physics_debug();
                                }
                            }
                        }
                        return;
                    }
                    if k == KeyCode::Escape
                        && self.ui.is_some()
                        && event.state == ElementState::Pressed
                        && !event.repeat
                    {
                        let paused = self.ui.as_ref().unwrap().paused;
                        self.set_paused(!paused);
                        return;
                    }
                    if consumed
                        && matches!(k, KeyCode::Space | KeyCode::Enter | KeyCode::Tab)
                        && event.state == ElementState::Pressed
                    {
                        return;
                    }
                    if event.state == ElementState::Pressed && self.keys.insert(k) {
                        self.fire |= self.bindings.keys(4).contains(&k);
                        self.restart |= self.bindings.keys(5).contains(&k);
                        match k {
                            KeyCode::F5 => self.ui_action("save", "quick"),
                            KeyCode::F9 => self.ui_action("load", "quick"),
                            _ => {}
                        }
                    } else if event.state == ElementState::Released {
                        self.keys.remove(&k);
                    }
                }
            }
            WindowEvent::Focused(false) => {
                self.keys.clear();
                self.last = None;
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.frame() {
                    self.error = Some(e);
                    el.exit();
                }
            }
            _ => {}
        }
    }
    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }
}
pub fn run_window<G: GameLogic>(game: Runtime<G>, assets: &Path) -> Result<(), String> {
    run_window_at(
        game,
        assets,
        Path::new("scene.json"),
        std::any::type_name::<G>(),
    )
}

/// Launch a game with a project-scoped save namespace and a root-relative entry scene.
pub fn run_window_at<G: GameLogic>(
    game: Runtime<G>,
    root: &Path,
    entry: &Path,
    game_id: &str,
) -> Result<(), String> {
    run_window_shared(game, root, entry, game_id, None)
}

/// Like [`run_window_at`], but checkpoints go through `slots`.
/// Keyboard settings remain in the per-game settings directory and stay independent.
pub fn run_window_with_slots<G: GameLogic>(
    game: Runtime<G>,
    root: &Path,
    entry: &Path,
    game_id: &str,
    slots: Box<dyn SlotStore>,
) -> Result<(), String> {
    run_window_shared(game, root, entry, game_id, Some(slots))
}

fn run_window_shared<G: GameLogic>(
    game: Runtime<G>,
    root: &Path,
    entry: &Path,
    game_id: &str,
    slots: Option<Box<dyn SlotStore>>,
) -> Result<(), String> {
    let root = canonical_dir(root)?;
    let scene_file = root.join(entry);
    if entry
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
        || game_id.is_empty()
    {
        return Err("Invalid entry path or game identifier".into());
    }
    let checkpoints = checkpoint::select(game_id, slots)?;
    let el = EventLoop::new().map_err(|e| e.to_string())?;
    let mut host = Host {
        game,
        assets: scene_file
            .parent()
            .ok_or("Missing entry directory")?
            .to_owned(),
        scene_file,
        game_id: game_id.into(),
        checkpoints,
        #[cfg(target_os = "macos")]
        audio: crate::native_audio::NativeAudio::new(root.clone()),
        project_root: root,
        resources: Assets::default(),
        history: Default::default(),
        physics_debug: false,
        last_debug_frame: None,
        profile_frames: std::env::var("ENGINE_PROFILE_FRAMES").as_deref() == Ok("1"),
        presentation: Default::default(),
        window: None,
        surface: None,
        renderer: None,
        ui: None,
        keys: HashSet::new(),
        bindings: Default::default(),
        fire: false,
        restart: false,
        last: None,
        error: None,
    };
    el.run_app(&mut host).map_err(|e| e.to_string())?;
    host.error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_shadow_light_parses_missing_and_indices() {
        assert_eq!(parse_local_shadow_light(None).unwrap(), None);
        for (raw, index) in [("0", 0), ("1", 1), ("2", 2), ("3", 3)] {
            assert_eq!(
                parse_local_shadow_light(Some(std::ffi::OsStr::new(raw))).unwrap(),
                Some(index)
            );
        }
    }
    #[test]
    fn local_shadow_light_rejects_malformed_values() {
        for raw in ["", "4", "00", " 0", "3 ", "-1", "none"] {
            let err = parse_local_shadow_light(Some(std::ffi::OsStr::new(raw))).unwrap_err();
            assert_eq!(err, "ENGINE_LOCAL_SHADOW_LIGHT must be 0, 1, 2, or 3");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let err = parse_local_shadow_light(Some(std::ffi::OsStr::from_bytes(&[0xff])))
                .unwrap_err();
            assert_eq!(err, "ENGINE_LOCAL_SHADOW_LIGHT must be 0, 1, 2, or 3");
        }
    }
    #[test]
    #[ignore = "requires hardware graphics adapter"]
    fn native_lod_hysteresis_and_eviction() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .canonicalize()
            .unwrap();
        let mut renderer = pollster::block_on(Renderer::new(&instance(), None, 32, 32)).unwrap();
        let mut assets = Assets::default();
        let mut verify = |distance: f32, alt: &str, expect: &str| {
            let frame = serde_json::json!({"camera":{"eye":[0,0,distance]},"entities":[{"id":"object","asset":"animated-texture.glb","lod":{"asset":alt,"distance":10,"hysteresis":0.1}}]});
            let selected = assets
                .load_frame(&mut renderer, &dir, &dir, &frame.to_string())
                .unwrap();
            assert_eq!(selected.entities[0].asset.as_deref(), Some(expect));
            assert_eq!(renderer.stats()["modelCount"], 1);
        };
        let a = "animated-texture.glb";
        let b = "./animated-texture.glb";
        for (d, path) in [(9., a), (10.5, a), (12., b), (9.5, b), (8., a)] {
            verify(d, b, path);
        }
        verify(14., "missing-alternate.glb", a);
        for (height, expected) in [(2., a), (8., b), (2., a)] {
            let screen = serde_json::json!({"camera":{"ortho_height":height},"entities":[{
                "id":"screen","asset":a,"lod":{"asset":b,"distance":10,"screen":{"diameter":1,"pixels":8}}
            }]});
            let selected = assets.load_frame(&mut renderer, &dir, &dir, &screen.to_string()).unwrap();
            assert_eq!(selected.entities[0].asset.as_deref(), Some(expected));
        }
        let usage = renderer.resource_stats();
        assert!(usage["models"][a]["vertexBytes"].as_u64().unwrap() > 0);
        assert!(usage["models"][a]["materialTextureBytes"].as_u64().unwrap() > 0);
        let input_bytes = renderer.stats()["assetInputBytesTotal"].as_u64().unwrap();
        assert!(input_bytes >= std::fs::metadata(dir.join(a)).unwrap().len());
        let hidden = serde_json::json!({"entities":[{"id":"object","asset":a,"visible":false,"lod":{"asset":b,"distance":10}}]});
        assets
            .load_frame(&mut renderer, &dir, &dir, &hidden.to_string())
            .unwrap();
        assert!(assets.loaded.is_empty() && assets.selections.is_empty());
        assert_eq!(renderer.stats()["modelCount"], 0);
        assert!(renderer.resource_stats()["models"].as_object().unwrap().is_empty());
        assert_eq!(renderer.stats()["assetInputBytesTotal"], input_bytes);
    }
}

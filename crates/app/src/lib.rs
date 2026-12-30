//! Platform-neutral frame submission for games that own their fixed-step world.
//! Only the host touches the OS or the browser. All assets are relative to the bundle.
pub use engine_render as render;
pub use engine_ui::{egui, text};
#[cfg(all(test, not(target_arch = "wasm32")))]
mod gpu_display;
pub mod actions;
mod dispatch;
pub use dispatch::AssetDispatch;
pub mod audio;
#[cfg(all(feature = "native-content", not(target_arch = "wasm32")))]
pub mod content;
pub mod benchmark;
#[cfg(target_arch = "wasm32")]
pub mod browser;
#[cfg(not(target_arch = "wasm32"))]
mod native_assets;
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub mod desktop;
pub mod effects;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(target_vendor = "apple", target_os = "android", windows))]
pub mod mobile;
#[cfg(any(target_os = "android", test))]
mod android_audio;
#[cfg(any(windows, test))]
mod windows_audio;
pub mod lod;
pub mod macos;
pub mod minimap;
pub mod packed;
pub mod pages;
pub mod quality;
mod resolution;
pub mod shadows;
pub mod spatial;
use render::{Frame, Renderer};
use std::collections::{HashMap, HashSet};

pub use engine_persistence::{scoped::SaveKind, session::SessionSaves};

pub trait Game {
    /// Stable product key. Never derived from a launch URL or asset.
    fn game_id(&self) -> &'static str;

    /// Suspend presentation, never the authoritative match worker.
    fn suspend(&mut self, _io: &mut Io) {}

    /// Optional low-latency input path. The browser also delivers the same
    /// touches to egui on the next frame for hit testing and drawing.
    fn touch_batch(&mut self, _io: &mut Io, _events: &[egui::Event], _now: f64) {}

    /// Consume host input and stage resources. A loading frame suspends stepping.
    fn prepare(
        &mut self,
        io: &mut Io,
        gfx: &mut Renderer,
        ui: &egui::Context,
    ) -> Result<Option<Frame>, String>;

    /// Advance only the active clock or consume confirmed commands, without GPU access.
    /// Return the interpolation fraction used by presentation.
    fn simulate(&mut self, io: &mut Io) -> f32;

    /// Recover CPU-side storage after presentation. The frame can also be
    /// a loading screen returned by prepare. No GPU resources are borrowed.
    fn recycle_frame(&mut self, _frame: Frame) {}

    /// Submit the prepared scene. Must not advance the simulation.
    fn draw(&mut self, io: &mut Io, gfx: &mut Renderer, alpha: f32) -> Result<Frame, String>;
}

#[derive(Default)]
pub struct Io {
    /// Physical display pixels, including the full-resolution UI.
    pub size: [u32; 2],
    /// Effective browser scale after applying the adapter limit. None on desktop.
    pub web_pixels_per_point: Option<f32>,
    pub cores: u32,
    pub memory_gb: f32,
    /// Optional web 3D budget in pixels per CSS pixel. Zero uses the full display.
    pub scene_pixel_ratio_limit: f32,
    pub now: f64,
    pub dt: f32,
    pub time: f32,
    pub held: HashSet<String>,
    pub pressed: HashSet<String>,
    pub focus_lost: bool,
    pub muted: bool,
    pub audio_active: bool,
    pub touch: bool,
    /// Last gravity vector in screen coordinates (+X right, +Y up).
    pub gravity: Option<[f32; 3]>,
    /// The game uses orientation. Hosts own subscription and authorization.
    pub motion_wanted: bool,
    pub motion_request: bool,
    pub motion_denied: bool,
    pub query: HashMap<String, String>,
    pub saves: SessionSaves,
    pub events: Vec<serde_json::Value>,
    pub files: HashMap<String, Vec<u8>>,
    /// Hosts can unpack a virtual scene root ahead of its upload. Only validated
    /// manifest ranges are tagged; normal requests retain their byte contract.
    #[cfg(any(target_vendor = "apple", target_os = "android", windows, target_arch = "wasm32"))]
    pub root_requests: HashMap<String, usize>,
    #[cfg(any(target_vendor = "apple", target_os = "android", windows))]
    pub decoded_roots: HashMap<String, engine_render::DecodedScene>,
    #[cfg(target_arch = "wasm32")]
    pub inflated_roots: HashMap<String, Vec<u8>>,
    pub dispatch: AssetDispatch,
    pub pending: HashSet<String>,
    pub requests: Vec<String>,
    pub error: Option<String>,
    pub audio: audio::Mixer,
    /// The scene has successfully presented the current installed content.
    pub confirm_content: bool,
    pub redraw: bool,
}
impl Io {
    #[cfg(not(target_arch="wasm32"))]
    pub fn flush_saves(&mut self,path:&std::path::Path)->Result<(),String>{
        if let Some(text)=self.saves.pending(){
            engine_persistence::atomic::commit(path,self.saves.committed_revision()?,text)?;
            self.saves.acknowledge();
        }
        Ok(())
    }
    fn begin_frame(&mut self, previous: &mut Option<f64>, now: f64) -> bool {
        self.dt = 0.;
        if !now.is_finite() || previous.is_some_and(|t| now <= t) {
            return false;
        }
        self.now = now;
        if let Some(last) = previous.replace(now) {
            self.dt = (now - last).min(8. / 60.) as f32;
            return true;
        }
        false
    }

    /// Unclamped monotonic host timestamp for fixed-step simulation.
    pub fn now_ns(&self) -> u64 {
        (self.now * 1e9).round() as u64
    }

    /// Scene dimensions for camera projection, LOD and the current frame's render targets.
    pub fn scene_size(&self) -> [u32; 2] {
        match self.web_pixels_per_point {
            Some(dpr) => resolution::scene_size(self.size, dpr, self.scene_pixel_ratio_limit),
            None => self.size,
        }
    }

    /// Request missing bytes once. The host resumes drawing on completion.
    pub fn need(&mut self, path: &str) -> bool {
        self.schedule(path, 2)
    }
    /// Range keys are opaque to the game. The web host maps them to HTTP byte ranges.
    pub fn range_key(path: &str, offset: usize, length: usize) -> String {
        format!("{path}#{offset}:{length}")
    }
    pub fn range(&mut self, path: &str, offset: usize, length: usize) -> Option<Vec<u8>> {
        self.prioritized_range(path, offset, length, 1)
    }
    fn prioritized_range(&mut self, path: &str, offset: usize, length: usize, priority: i32) -> Option<Vec<u8>> {
        let key = Self::range_key(path, offset, length);
        if self.schedule(&key, priority) {
            self.files.remove(&key)
        } else {
            None
        }
    }
    pub fn deliver(&mut self, path: String, data: Result<Vec<u8>, String>) {
        if !self.finish_asset(&path, data.is_ok()) { return; }
        match data {
            Ok(bytes) => {
                self.files.insert(path, bytes);
            }
            Err(e) => self.error = Some(format!("{path}: {e}")),
        }
    }
    pub fn key(&mut self, code: &str, down: bool) {
        if down {
            if self.held.insert(code.to_string()) {
                self.pressed.insert(code.to_string());
            }
        } else {
            self.held.remove(code);
        }
    }
    pub fn blur(&mut self) {
        self.focus_lost = true;
        self.audio_active = false;
        self.audio.clear();
        self.gravity = None;
        self.held.clear();
        self.pressed.clear();
    }
}

pub struct Player {
    pub io: Io,
    pub renderer: Renderer,
    pub ui: egui::Context,
    game: Box<dyn Game>,
    painter: engine_ui::Painter,
    gpu_frame: u32,
    previous: Option<f64>,
    alpha: f32,
}
impl Player {
    pub fn new(game: Box<dyn Game>, renderer: Renderer) -> Self {
        let painter = engine_ui::Painter::new(&renderer.device, renderer.format());
        Self {
            game,
            renderer,
            painter,
            gpu_frame: 0,
            ui: Default::default(),
            io: Default::default(),
            previous: None,
            alpha: 0.,
        }
    }
    /// Host identity is passed by the owner, never taken from the game's query.
    /// Replace the player on account change so no prior world state survives.
    pub fn open_saves(&mut self, owner:&str, world:&str, profile:&str, envelope:Option<&str>)->Result<(),String>{
        self.io.saves.close();
        self.io.saves=SessionSaves::open(owner,self.game.game_id(),world,profile,envelope)?;
        Ok(())
    }

    pub fn suspend(&mut self) {
        self.io.blur();
        self.io.dt = 0.;
        self.previous = None;
        self.game.suspend(&mut self.io);
    }

    /// Seconds from the host monotonic clock. Returns true for another frame.
    pub fn draw(
        &mut self,
        surface: &wgpu::Surface<'_>,
        size: [u32; 2],
        now: f64,
        mut input: egui::RawInput,
    ) -> Result<bool, String> {
        if size.contains(&0) {
            if self.previous.is_some() {
                self.suspend();
            }
            return Ok(false);
        }
        let io = &mut self.io;
        if io.size != size {
            self.renderer.configure_display(surface, size);
            io.size = size;
        }
        let advances = io.begin_frame(&mut self.previous, now);
        io.redraw = false;
        input.time = Some(io.now);
        self.gpu_frame = self.gpu_frame.wrapping_add(1);
        self.renderer.begin_player_frame(self.gpu_frame, io.now);
        self.ui.begin_pass(input);
        let result = self.game.prepare(io, &mut self.renderer, &self.ui);
        let output = self.ui.end_pass();
        let frame = match result? {
            Some(loading) => {
                self.alpha = 0.;
                loading
            }
            None => {
                if advances && io.dt > 0. {
                    self.alpha = self.game.simulate(io);
                }
                self.game.draw(io, &mut self.renderer, self.alpha)?
            }
        };
        let again = io.redraw
            || output
                .viewport_output
                .values()
                .any(|v| v.repaint_delay.is_zero());
        // Apply a quality change made by the game in this same frame.
        let [width, height] = io.scene_size();
        if self.renderer.viewport() != (width, height) {
            self.renderer.resize(width, height);
        }
        let renderer = &mut self.renderer;
        let presented = self.painter.paint_with(
            &self.ui, output, &renderer.device.clone(), &renderer.queue.clone(), size,
            |ui| {
                if ui.is_empty() && renderer.viewport() == (size[0], size[1]) {
                    if renderer.gpu_timing_enabled() {
                        renderer.tag_gpu_frame(self.gpu_frame, io.now, Some("main".into()));
                    }
                    return renderer.render_surface(surface, &frame, io.time);
                }
                renderer.render_composited(surface, size, &frame, io.time, |pass| ui.draw(pass))
            },
        );
        self.game.recycle_frame(frame);
        presented?;
        io.pressed.clear();
        io.focus_lost = false;
        Ok(again)
    }
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    #[test]
    fn stale_display_time_cannot_reopen_a_simulation_interval() {
        let mut previous = None;
        let mut io = Io::default();
        assert!(!io.begin_frame(&mut previous, 1.0));
        assert!(io.begin_frame(&mut previous, 1.1));
        for now in [1.1, 1.0, f64::NAN, 1.1] {
            assert!(!io.begin_frame(&mut previous, now));
            assert_eq!(io.dt, 0.);
            assert_eq!(io.now, 1.1);
        }
        assert!(io.begin_frame(&mut previous, 2.0));
        assert_eq!(io.dt, 8. / 60.);
        previous = None;
        assert!(!io.begin_frame(&mut previous, 50.));
        assert_eq!(io.dt, 0.);
    }
}

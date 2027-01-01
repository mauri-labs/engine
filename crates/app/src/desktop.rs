//! Native winit host. Only this module talks to the window and GPU surface.
#[cfg(windows)]
use crate::windows_audio::Output as DesktopOutput;
#[cfg(not(windows))]
use crate::macos::Output as DesktopOutput;
use crate::native_assets::Assets;
use crate::{Game, Player};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, TouchPhase, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::PhysicalKey,
    window::{Window, WindowId},
};

enum HostEvent {
    Asset {
        path: String,
        data: Result<Vec<u8>, String>,
    },
}

/// Native presentation limits chosen before the renderer starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopGraphics {
    /// `0` leaves the display uncapped. `30` and `60` pace redraws.
    pub fps: u32,
    /// Coverage samples requested from [`crate::render::Renderer::profiled`].
    pub samples: u32,
    /// Optional pixel-ratio cap. `None` keeps the window scale factor.
    pub max_dpr: Option<f32>,
}

impl Default for DesktopGraphics {
    fn default() -> Self {
        Self {
            fps: 0,
            samples: 4,
            max_dpr: None,
        }
    }
}

struct FrameClock {
    fps: u32,
    next: Option<Instant>,
}

impl FrameClock {
    fn new(fps: u32) -> Self {
        Self {
            fps: if fps == 30 || fps == 60 { fps } else { 0 },
            next: None,
        }
    }

    fn due(&self, now: Instant) -> bool {
        if self.fps == 0 {
            return true;
        }
        match self.next {
            None => true,
            Some(next) => now + Duration::from_millis(1) >= next,
        }
    }

    fn advance(&mut self, now: Instant) {
        if self.fps == 0 {
            self.next = None;
            return;
        }
        let period = Duration::from_secs_f64(1.0 / self.fps as f64);
        let mut next = self.next.unwrap_or(now);
        if now.saturating_duration_since(next) >= period {
            next = now;
        }
        self.next = Some(next + period);
    }

    fn set_fps(&mut self, fps: u32) {
        let fps = if fps == 30 || fps == 60 { fps } else { 0 };
        if self.fps != fps {
            self.fps = fps;
            self.next = None;
        }
    }
}

fn apply_live_display_limits(
    graphics: &mut DesktopGraphics,
    pace: &mut FrameClock,
    fps: u32,
    max_dpr: Option<f32>,
) -> bool {
    let fps = if fps == 30 || fps == 60 { fps } else { 0 };
    let max_dpr = match max_dpr {
        Some(dpr) if dpr.is_finite() && dpr > 0.0 => Some(dpr),
        Some(_) => return false,
        None => None,
    };
    let dpr_changed = graphics.max_dpr != max_dpr;
    graphics.fps = fps;
    graphics.max_dpr = max_dpr;
    pace.set_fps(fps);
    dpr_changed
}

struct Host {
    title: String,
    root: Assets,
    reads: usize,
    save_path: PathBuf,
    query: HashMap<String, String>,
    checkpoint: Option<String>,
    frames: Option<u32>,
    hidden: bool,
    drawn: u32,
    game: Option<Box<dyn Game>>,
    audio_out: Option<DesktopOutput>,
    egui: Option<egui_winit::State>,
    surface: Option<wgpu::Surface<'static>>,
    player: Option<Player>,
    window: Option<Arc<Window>>,
    proxy: EventLoopProxy<HostEvent>,
    clock: Instant,
    cursor: (f64, f64),
    again: bool,
    pending_input: bool,
    occluded: bool,
    error: Option<String>,
    graphics: DesktopGraphics,
    pace: FrameClock,
}

/// Open a native window and run `game` until close or `--frames=N`.
pub fn run(game: Box<dyn Game>, title: &str, id: &str, root: PathBuf) -> Result<(), String> {
    run_desktop(game, title, id, root, |_, _| Ok(DesktopGraphics::default()))
}

/// Open a native window after choosing graphics from a validated guest session.
pub fn run_with_graphics(
    game: Box<dyn Game>,
    title: &str,
    id: &str,
    root: PathBuf,
    choose: impl FnOnce(&crate::SessionSaves) -> DesktopGraphics,
) -> Result<(), String> {
    run_desktop(game, title, id, root, move |game_id, checkpoint| {
        choose_graphics(game_id, checkpoint, choose)
    })
}

fn run_desktop<F>(
    game: Box<dyn Game>,
    title: &str,
    id: &str,
    root: PathBuf,
    graphics: F,
) -> Result<(), String>
where
    F: FnOnce(&str, Option<&str>) -> Result<DesktopGraphics, String>,
{
    if id.is_empty() {
        return Err("Game id must be non-empty".into());
    }
    let root = canonical_root(&root)?;
    let (query, frames) = parse_args()?;
    let save_path = player_save_path(id)?;
    let checkpoint = engine_persistence::atomic::read(&save_path)?;
    let graphics = graphics(game.game_id(), checkpoint.as_deref())?;
    // A bounded graphics smoke run owns no keyboard focus, Dock item or audio output.
    let hidden = frames.is_some() && query.get("hidden").is_some_and(|v| v == "1");
    let mut builder = EventLoop::<HostEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    if hidden {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory)
            .with_activate_ignoring_other_apps(false)
            .with_default_menu(false);
    }
    let event_loop = builder.build()
        .map_err(|e| e.to_string())?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let mut host = Host {
        title: title.to_owned(),
        root: Assets::open(root, &save_path)?,
        reads: 0,
        save_path,
        query,
        checkpoint,
        frames,
        hidden,
        drawn: 0,
        game: Some(game),
        audio_out: None,
        egui: None,
        surface: None,
        player: None,
        window: None,
        proxy,
        clock: Instant::now(),
        cursor: (0.0, 0.0),
        again: true,
        pending_input: false,
        occluded: false,
        error: None,
        graphics,
        pace: FrameClock::new(graphics.fps),
    };
    if frames == Some(0) {
        return Ok(());
    }
    event_loop.run_app(&mut host).map_err(|e| e.to_string())?;
    host.error.map_or(Ok(()), Err)
}

fn choose_graphics<F>(
    game_id: &str,
    checkpoint: Option<&str>,
    choose: F,
) -> Result<DesktopGraphics, String>
where
    F: FnOnce(&crate::SessionSaves) -> DesktopGraphics,
{
    let saves = crate::SessionSaves::open("guest", game_id, "local", "default", checkpoint)?;
    validated_graphics(choose(&saves))
}

fn validated_graphics(graphics: DesktopGraphics) -> Result<DesktopGraphics, String> {
    if !matches!(graphics.samples, 1 | 4) {
        return Err("Expected 1 or 4 samples".into());
    }
    if !matches!(graphics.fps, 0 | 30 | 60) {
        return Err("FPS must be 0, 30, or 60".into());
    }
    if let Some(dpr) = graphics.max_dpr {
        if !(dpr.is_finite() && dpr > 0.0) {
            return Err("Invalid max DPR".into());
        }
    }
    Ok(graphics)
}

fn logical_pointer(x: f64, y: f64, native_scale: f64) -> (f64, f64) {
    let scale = if native_scale.is_finite() && native_scale > 0.0 {
        native_scale
    } else {
        1.0
    };
    (x / scale, y / scale)
}

fn wake_after_pace(again: bool, queued_input: bool) -> bool {
    again || queued_input
}

fn display_extent(physical: [u32; 2], native_scale: f64, max_dpr: Option<f32>) -> ([u32; 2], f32) {
    let native = if native_scale.is_finite() && native_scale > 0.0 {
        native_scale as f32
    } else {
        1.0
    };
    match max_dpr {
        Some(cap) if cap.is_finite() && cap > 0.0 && native > cap => {
            let logical_w = physical[0] as f32 / native;
            let logical_h = physical[1] as f32 / native;
            (
                [
                    (logical_w * cap).round().max(1.0) as u32,
                    (logical_h * cap).round().max(1.0) as u32,
                ],
                cap,
            )
        }
        _ => (physical, native),
    }
}

impl Host {
    fn stop_audio(&mut self) {
        if let Some(out) = self.audio_out.as_mut() {
            out.stop();
        }
    }

    fn teardown(&mut self) {
        self.root.cancel();
        self.again = false;
        self.audio_out = None;
        self.egui = None;
        self.surface = None;
        if let Some(player) = &mut self.player {
            if let Ok(Some(report)) = player.renderer.finish_gpu_report() {
                eprintln!("gpu {report}");
            }
        }
        self.player = None;
        self.window = None;
    }

    fn fail(&mut self, el: &ActiveEventLoop, error: String) {
        self.again = false;
        self.audio_out = None;
        self.error = Some(error);
        el.exit();
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn note_input(&mut self) {
        self.pending_input = true;
        self.again = true;
        self.request_redraw();
    }

    fn queued_input(&self) -> bool {
        self.pending_input
            || self.player.as_ref().is_some_and(|player| {
                !player.io.events.is_empty()
                    || !player.io.pressed.is_empty()
                    || player.io.focus_lost
            })
    }

    fn defer_paced_frame(&self, el: &ActiveEventLoop) {
        if let Some(deadline) = self.pace.next {
            el.set_control_flow(ControlFlow::WaitUntil(deadline));
        }
    }

    fn smoke(&self) -> bool {
        self.frames.is_some_and(|limit| self.drawn < limit)
    }

    fn paced(&self) -> bool {
        !self.smoke() && (self.graphics.fps == 30 || self.graphics.fps == 60)
    }

    fn native_scale(&self) -> f64 {
        self.window
            .as_ref()
            .map(|w| w.scale_factor())
            .unwrap_or(1.0)
    }

    fn present_extent(&self, physical: [u32; 2]) -> ([u32; 2], f32) {
        display_extent(physical, self.native_scale(), self.graphics.max_dpr)
    }

    fn pump_audio(&mut self) {
        let Some(player) = self.player.as_mut() else {
            return;
        };
        if !self.hidden && player.io.audio_active && !player.io.muted && self.again && !self.occluded {
            if self.audio_out.is_none() {
                match DesktopOutput::open() {
                    Ok(output) => self.audio_out = Some(output),
                    Err(error) => {
                        eprintln!("Audio: {error}");
                        player.io.muted = true;
                    }
                }
            }
            if let Some(out) = self.audio_out.as_mut() {
                out.pump(&mut player.io.audio, false);
            }
        } else if let Some(out) = self.audio_out.as_mut() {
            out.stop();
        }
    }

    fn open(&mut self, el: &ActiveEventLoop) -> Result<(), String> {
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_visible(!self.hidden)
                    .with_active(!self.hidden)
                    .with_title(&self.title)
                    .with_inner_size(LogicalSize::new(1280.0, 720.0)),
            )
            .map_err(|e| e.to_string())?,
        );
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: if cfg!(target_os = "macos") {
                wgpu::Backends::METAL
            } else {
                wgpu::Backends::PRIMARY
            },
            ..Default::default()
        });
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| e.to_string())?;
        let size = window.inner_size();
        let ([width, height], _) = display_extent(
            [size.width.max(1), size.height.max(1)],
            window.scale_factor(),
            self.graphics.max_dpr,
        );
        let renderer = pollster::block_on(crate::render::Renderer::profiled(
            &instance,
            Some(&surface),
            width,
            height,
            self.graphics.samples,
            std::env::var("MAURI_GPU_TRACE").as_deref() == Ok("1")
                || std::env::args().any(|arg| arg == "--gpuTrace=1"),
        ))?;
        eprintln!("wgpu backend {}", renderer.backend);
        renderer.configure(&surface);
        let mut player = Player::new(self.game.take().ok_or("Game already started")?, renderer);
        player.io.cores = std::thread::available_parallelism().map_or(0, |n| n.get() as u32);
        player.io.query = std::mem::take(&mut self.query);
        player.open_saves("guest","local","default", self.checkpoint.take().as_deref())?;
        player.io.size = [0, 0];
        let max_side = player.renderer.device.limits().max_texture_dimension_2d as usize;
        self.egui = Some(egui_winit::State::new(
            player.ui.clone(),
            crate::egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(max_side),
        ));
        self.window = Some(window);
        self.surface = Some(surface);
        self.player = Some(player);
        self.again = true;
        self.request_redraw();
        Ok(())
    }

    fn flush_save(&mut self) -> Result<(), String> {
        let Some(player) = self.player.as_mut() else {
            return Ok(());
        };
        player.io.flush_saves(&self.save_path)
    }

    fn queue_reads(&mut self) {
        let Some(player) = self.player.as_mut() else {
            return;
        };
        let n = player.io.requests.len().min(4 - self.reads);
        self.reads += n;
        for path in player.io.requests.drain(..n) {
            let root = self.root.clone();
            let proxy = self.proxy.clone();
            std::thread::spawn(move || {
                let data = root.read(&path);
                let _ = proxy.send_event(HostEvent::Asset { path, data });
            });
        }
    }

    fn pointer(&mut self, kind: &str, x: f64, y: f64, button: Option<u16>) {
        let Some(player) = self.player.as_mut() else {
            return;
        };
        let mut event = serde_json::json!({
            "kind": "pointer",
            "phase": kind,
            "x": x,
            "y": y,
        });
        if let Some(button) = button {
            event["button"] = serde_json::json!(button);
        }
        player.io.events.push(event);
    }

    fn logical_pos(&self, x: f64, y: f64) -> (f64, f64) {
        logical_pointer(x, y, self.native_scale())
    }

    fn frame(&mut self, el: &ActiveEventLoop) {
        let Some(size) = self.window.as_ref().map(|w| w.inner_size()) else {
            return;
        };
        if size.width == 0 || size.height == 0 {
            self.again = false;
            self.stop_audio();
            return;
        }
        let smoke = self.smoke();
        if self.occluded && !smoke {
            self.again = false;
            self.stop_audio();
            return;
        }
        let started = Instant::now();
        if self.paced() && !self.pace.due(started) {
            if wake_after_pace(self.again, self.queued_input()) {
                self.again = true;
            }
            self.defer_paced_frame(el);
            return;
        }
        let ([width, height], pixels_per_point) =
            self.present_extent([size.width, size.height]);
        let native = self.native_scale() as f32;
        let cap_ui = self.graphics.max_dpr.is_some() && pixels_per_point + f32::EPSILON < native;
        let (Some(window), Some(surface), Some(player), Some(egui)) = (
            self.window.as_ref(),
            self.surface.as_ref(),
            self.player.as_mut(),
            self.egui.as_mut(),
        ) else {
            return;
        };
        let mut input = egui.take_egui_input(window);
        if cap_ui {
            if let Some(viewport) = input.viewports.get_mut(&crate::egui::ViewportId::ROOT) {
                viewport.native_pixels_per_point = Some(pixels_per_point);
            }
        }
        let now = self.clock.elapsed().as_secs_f64();
        match player.draw(surface, [width, height], now, input) {
            Ok(again) => {
                self.again = again;
                if player.io.query.contains_key("trace") {
                    for event in &player.io.events {
                        eprintln!("event {event}");
                    }
                }
                if std::mem::take(&mut player.io.confirm_content) {
                    if let Err(e) = self.root.confirm() {
                        self.error = Some(e);
                        el.exit();
                        return;
                    }
                }
                player.io.events.clear();
                self.pending_input = false;
                if let Some((fps, max_dpr)) = player.io.take_display_limits() {
                    if apply_live_display_limits(&mut self.graphics, &mut self.pace, fps, max_dpr) {
                        self.again = true;
                    }
                }
                self.pump_audio();
                if let Err(error) = self.flush_save() {
                    self.fail(el, error);
                    return;
                }
                self.queue_reads();
                self.drawn = self.drawn.saturating_add(1);
                if self.paced() {
                    self.pace.advance(started);
                }
                if self.frames.is_some_and(|limit| self.drawn >= limit) {
                    self.again = false;
                    self.audio_out = None;
                    el.exit();
                    return;
                }
                if self.again && !self.occluded && !self.paced() {
                    self.request_redraw();
                }
            }
            Err(error) => self.fail(el, error),
        }
    }
}

impl ApplicationHandler<HostEvent> for Host {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_none() {
            if let Err(error) = self.open(el) {
                self.fail(el, error);
            }
        }
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, event: HostEvent) {
        match event {
            HostEvent::Asset { path, data } => {
                self.reads -= 1;
                if let Some(player) = self.player.as_mut() {
                    player.io.deliver(path, data);
                }
                self.note_input();
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let consumed = match (&mut self.egui, &self.window) {
            (Some(egui), Some(window)) => egui.on_window_event(window, &event).consumed,
            _ => false,
        };
        match event {
            WindowEvent::CloseRequested => {
                self.again = false;
                self.audio_out = None;
                if let Err(error) = self.flush_save() {
                    self.fail(el, error);
                } else {
                    el.exit();
                }
            }
            WindowEvent::Destroyed => {
                self.teardown();
            }
            WindowEvent::RedrawRequested => self.frame(el),
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    if !self.occluded {
                        self.note_input();
                    }
                } else {
                    self.again = false;
                    self.stop_audio();
                }
            }
            WindowEvent::Occluded(occluded) if !self.hidden => {
                self.occluded = occluded;
                if occluded {
                    if let Some(player) = &mut self.player {
                        player.suspend();
                    }
                    self.again = false;
                    self.stop_audio();
                } else {
                    self.note_input();
                }
            }
            WindowEvent::ScaleFactorChanged {
                mut inner_size_writer,
                ..
            } => {
                if let Some(window) = &self.window {
                    let _ = inner_size_writer.request_inner_size(window.inner_size());
                }
                self.note_input();
            }
            WindowEvent::Focused(false) if !self.hidden => {
                if let Some(player) = self.player.as_mut() {
                    player.io.blur();
                }
                self.note_input();
            }
            WindowEvent::Focused(true) => {
                self.note_input();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    let name = format!("{code:?}");
                    let down = event.state == ElementState::Pressed;
                    if let Some(player) = self.player.as_mut() {
                        if down {
                            if !consumed {
                                player.io.key(&name, true);
                            }
                        } else {
                            player.io.key(&name, false);
                        }
                    }
                    self.note_input();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (x, y) = self.logical_pos(position.x, position.y);
                self.cursor = (x, y);
                if !consumed {
                    self.pointer("move", x, y, None);
                }
                self.note_input();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if !consumed {
                    let (x, y) = self.cursor;
                    let phase = if state == ElementState::Pressed {
                        "down"
                    } else {
                        "up"
                    };
                    self.pointer(phase, x, y, Some(mouse_button(button)));
                }
                self.note_input();
            }
            WindowEvent::MouseWheel { .. } => {
                // egui-winit delivered the wheel event in RawInput.
                self.note_input();
            }
            WindowEvent::Touch(touch) => {
                if let Some(player) = self.player.as_mut() {
                    player.io.touch = true;
                }
                if !consumed {
                    let (x, y) = self.logical_pos(touch.location.x, touch.location.y);
                    let phase = match touch.phase {
                        TouchPhase::Started => "down",
                        TouchPhase::Moved => "move",
                        TouchPhase::Ended => "up",
                        TouchPhase::Cancelled => "cancel",
                    };
                    self.pointer(phase, x, y, Some(0));
                }
                self.note_input();
            }
            _ => {
                self.note_input();
            }
        }
    }

    fn suspended(&mut self, _el: &ActiveEventLoop) {
        if let Some(player) = &mut self.player {
            player.suspend();
        }
        self.again = false;
        self.stop_audio();
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.teardown();
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let smoke = self.smoke();
        let pending = wake_after_pace(self.again, self.queued_input());
        if (pending && !self.occluded) || smoke {
            if self.paced() {
                let now = Instant::now();
                if !self.pace.due(now) {
                    self.defer_paced_frame(el);
                    self.pump_audio();
                    return;
                }
                el.set_control_flow(ControlFlow::Wait);
            }
            self.request_redraw();
        } else if self.paced() {
            el.set_control_flow(ControlFlow::Wait);
        }
    }
}

fn canonical_root(root: &Path) -> Result<PathBuf, String> {
    let root = if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        root
    };
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if !root.is_dir() {
        return Err("Asset root must be a directory".into());
    }
    Ok(root)
}

fn parse_args() -> Result<(HashMap<String, String>, Option<u32>), String> {
    let mut query = HashMap::new();
    let mut frames = None;
    for arg in std::env::args().skip(1) {
        let Some(pair) = arg.strip_prefix("--") else {
            continue;
        };
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if key.is_empty() {
            return Err("Empty query key".into());
        }
        if key == "frames" {
            frames = Some(
                value
                    .parse()
                    .map_err(|_| format!("Invalid --frames={value}"))?,
            );
        }
        query.insert(key.to_owned(), value.to_owned());
    }
    Ok((query, frames))
}

fn player_save_path(id: &str) -> Result<PathBuf, String> {
    let base = if let Some(path) = std::env::var_os("ENGINE_SAVE_DIR") {
        PathBuf::from(path)
    } else if cfg!(target_os = "windows") {
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Missing LOCALAPPDATA for saves")?)
            .join("MauriApp")
    } else if cfg!(target_os = "macos") {
        PathBuf::from(std::env::var_os("HOME").ok_or("Missing HOME for saves")?)
            .join("Library/Application Support/MauriApp")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")))
            .ok_or("Missing user data directory for saves")?
            .join("mauri-app")
    };
    let encoded: String = id.bytes().map(|b| format!("{b:02x}")).collect();
    Ok(base.join(encoded).join("slots-v1.json"))
}

fn mouse_button(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
        MouseButton::Other(id) => id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SaveKind;

    #[test]
    fn desktop_graphics_default_is_uncapped_four_samples() {
        assert_eq!(
            DesktopGraphics::default(),
            DesktopGraphics {
                fps: 0,
                samples: 4,
                max_dpr: None,
            }
        );
    }

    #[test]
    fn desktop_choose_reads_validated_guest_session() {
        let graphics = choose_graphics("studio.demo", None, |saves| {
            assert_eq!(
                saves.read(SaveKind::Settings, "graphics", 1).unwrap(),
                None
            );
            DesktopGraphics {
                fps: 30,
                samples: 1,
                max_dpr: Some(1.25),
            }
        })
        .unwrap();
        assert_eq!(graphics.fps, 30);
        assert_eq!(graphics.samples, 1);
        assert_eq!(graphics.max_dpr, Some(1.25));
        assert!(choose_graphics("studio.demo", Some("not-json"), |_| {
            DesktopGraphics::default()
        })
        .is_err());
        assert!(validated_graphics(DesktopGraphics {
            fps: 0,
            samples: 2,
            max_dpr: None,
        })
        .is_err());
    }

    #[test]
    fn desktop_eco_dpr_caps_surface_and_keeps_logical_size() {
        assert_eq!(
            display_extent([2560, 1440], 2.0, None),
            ([2560, 1440], 2.0)
        );
        let (size, ppp) = display_extent([2560, 1440], 2.0, Some(1.25));
        assert_eq!(size, [1600, 900]);
        assert_eq!(ppp, 1.25);
        assert_eq!(size[0] as f32 / ppp, 1280.0);
        assert_eq!(size[1] as f32 / ppp, 720.0);
        assert_eq!(
            display_extent([1280, 720], 1.0, Some(1.25)),
            ([1280, 720], 1.0)
        );
        assert_eq!(
            display_extent([3840, 2160], 2.0, Some(1.25)).0,
            [2400, 1350]
        );
        assert_eq!(
            display_extent([1920, 1080], 1.5, Some(1.25)).0,
            [1600, 900]
        );
        let (x, y) = logical_pointer(2560.0, 1440.0, 2.0);
        assert_eq!((x, y), (1280.0, 720.0));
        assert_eq!(size[0] as f32 / ppp, x as f32);
        assert_eq!(size[1] as f32 / ppp, y as f32);
        assert_eq!(logical_pointer(1280.0, 720.0, 2.0), (640.0, 360.0));
        assert_eq!(logical_pointer(1920.0, 1080.0, 1.5), (1280.0, 720.0));
    }

    #[test]
    fn desktop_paced_idle_keeps_queued_input() {
        assert!(wake_after_pace(false, true));
        assert!(wake_after_pace(true, false));
        assert!(wake_after_pace(true, true));
        assert!(!wake_after_pace(false, false));
    }

    #[test]
    fn desktop_fps_deadline_paces_thirty_and_sixty_on_sixty_hz() {
        for fps in [30_u32, 60] {
            let mut pace = FrameClock::new(fps);
            let start = Instant::now();
            let mut draws = 0;
            for tick in 0..60 {
                let now = start + Duration::from_secs_f64(tick as f64 / 60.0);
                if pace.due(now) {
                    draws += 1;
                    pace.advance(now);
                }
            }
            assert_eq!(draws, fps, "fps {fps}");
        }
        let mut idle = FrameClock::new(0);
        assert!(idle.due(Instant::now()));
        idle.advance(Instant::now());
        assert!(idle.next.is_none());
    }

    #[test]
    fn desktop_frame_clock_advances_from_start_not_stall() {
        let period = Duration::from_secs_f64(1.0 / 60.0);
        let t0 = Instant::now();
        let started = t0 + period;
        let stalled = started + Duration::from_millis(20);
        let mut from_start = FrameClock::new(60);
        let mut after_stall = FrameClock::new(60);
        from_start.advance(t0);
        after_stall.advance(t0);
        assert!(from_start.due(started));
        from_start.advance(started);
        after_stall.advance(stalled);
        assert_eq!(from_start.next, Some(started + period));
        assert!(from_start.due(started + period));
        assert_eq!(after_stall.next, Some(stalled + period));
    }

    #[test]
    fn desktop_live_limits_apply_at_frame_boundary_and_keep_pointer() {
        let mut graphics = DesktopGraphics::default();
        let mut pace = FrameClock::new(graphics.fps);
        assert!(apply_live_display_limits(
            &mut graphics,
            &mut pace,
            30,
            Some(1.25)
        ));
        assert_eq!(graphics.fps, 30);
        assert_eq!(pace.fps, 30);
        assert_eq!(graphics.max_dpr, Some(1.25));
        let (size, ppp) = display_extent([2560, 1440], 2.0, graphics.max_dpr);
        assert_eq!(size, [1600, 900]);
        assert_eq!(ppp, 1.25);
        assert_eq!(logical_pointer(2560.0, 1440.0, 2.0), (1280.0, 720.0));
        assert!(!apply_live_display_limits(
            &mut graphics,
            &mut pace,
            60,
            Some(1.25)
        ));
        assert_eq!(graphics.fps, 60);
        assert_eq!(pace.fps, 60);
        assert!(apply_live_display_limits(&mut graphics, &mut pace, 0, None));
        assert_eq!(graphics.fps, 0);
        assert_eq!(graphics.max_dpr, None);
        assert_eq!(
            display_extent([2560, 1440], 2.0, graphics.max_dpr),
            ([2560, 1440], 2.0)
        );
        let mut io = crate::Io::default();
        io.set_display_limits(30, Some(1.25));
        assert_eq!(io.take_display_limits(), Some((30, Some(1.25))));
        assert_eq!(io.take_display_limits(), None);
    }
}

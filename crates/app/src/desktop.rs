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
    time::Instant,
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
    occluded: bool,
    error: Option<String>,
}

/// Open a native window and run `game` until close or `--frames=N`.
pub fn run(game: Box<dyn Game>, title: &str, id: &str, root: PathBuf) -> Result<(), String> {
    if id.is_empty() {
        return Err("Game id must be non-empty".into());
    }
    let root = canonical_root(&root)?;
    let (query, frames) = parse_args()?;
    let save_path = player_save_path(id)?;
    let checkpoint = engine_persistence::atomic::read(&save_path)?;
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
        occluded: false,
        error: None,
    };
    if frames == Some(0) {
        return Ok(());
    }
    event_loop.run_app(&mut host).map_err(|e| e.to_string())?;
    host.error.map_or(Ok(()), Err)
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
        let width = size.width.max(1);
        let height = size.height.max(1);
        let renderer = pollster::block_on(crate::render::Renderer::profiled(
            &instance,
            Some(&surface),
            width,
            height,
            4,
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
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor())
            .unwrap_or(1.0)
            .max(f64::EPSILON);
        (x / scale, y / scale)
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
        let smoke = self.frames.is_some_and(|limit| self.drawn < limit);
        if self.occluded && !smoke {
            self.again = false;
            self.stop_audio();
            return;
        }
        let (Some(window), Some(surface), Some(player), Some(egui)) = (
            self.window.as_ref(),
            self.surface.as_ref(),
            self.player.as_mut(),
            self.egui.as_mut(),
        ) else {
            return;
        };
        let input = egui.take_egui_input(window);
        let now = self.clock.elapsed().as_secs_f64();
        match player.draw(surface, [size.width, size.height], now, input) {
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
                if !self.hidden && player.io.audio_active && !player.io.muted && again && !self.occluded {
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
                if let Err(error) = self.flush_save() {
                    self.fail(el, error);
                    return;
                }
                self.queue_reads();
                self.drawn = self.drawn.saturating_add(1);
                if self.frames.is_some_and(|limit| self.drawn >= limit) {
                    self.again = false;
                    self.audio_out = None;
                    el.exit();
                    return;
                }
                if self.again && !self.occluded {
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
                self.again = true;
                self.request_redraw();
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
                        self.again = true;
                        self.request_redraw();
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
                    self.again = true;
                    self.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged {
                mut inner_size_writer,
                ..
            } => {
                if let Some(window) = &self.window {
                    let _ = inner_size_writer.request_inner_size(window.inner_size());
                }
                self.again = true;
                self.request_redraw();
            }
            WindowEvent::Focused(false) if !self.hidden => {
                if let Some(player) = self.player.as_mut() {
                    player.io.blur();
                }
                self.again = true;
                self.request_redraw();
            }
            WindowEvent::Focused(true) => {
                self.again = true;
                self.request_redraw();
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
                    self.again = true;
                    self.request_redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (x, y) = self.logical_pos(position.x, position.y);
                self.cursor = (x, y);
                if !consumed {
                    self.pointer("move", x, y, None);
                }
                self.again = true;
                self.request_redraw();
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
                self.again = true;
                self.request_redraw();
            }
            WindowEvent::MouseWheel { .. } => {
                // egui-winit delivered the wheel event in RawInput.
                self.again = true;
                self.request_redraw();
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
                self.again = true;
                self.request_redraw();
            }
            _ => {
                self.again = true;
                self.request_redraw();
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

    fn about_to_wait(&mut self, _el: &ActiveEventLoop) {
        let smoke = self.frames.is_some_and(|limit| self.drawn < limit);
        if (self.again && !self.occluded) || smoke {
            self.request_redraw();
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

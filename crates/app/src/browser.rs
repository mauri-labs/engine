//! Browser host for [`crate::Game`]. DOM, storage, fetch and Web Audio stay in
//! `web/app.mjs`. This module owns the wgpu surface, [`crate::Player`] and egui
//! [`RawInput`].
//!
//! # API
//!
//! Game crates export a wasm wrapper named `open` that builds the game and
//! calls [`open`]:
//!
//! ```ignore
//! #[wasm_bindgen]
//! pub async fn open(
//!     canvas: web_sys::HtmlCanvasElement,
//!     force_gl: bool,
//! ) -> Result<Browser, JsValue> {
//!     mauri_app::browser::open(Box::new(MyGame::new()), canvas, force_gl).await
//! }
//! ```
//!
//! [`open`] requests four coverage samples. `force_gl == false` selects
//! browser WebGPU; `force_gl == true` selects WebGL2. A canvas accepts only one
//! of those backends, so the JS adapter retries a failed WebGPU start on a
//! fresh canvas with `force_gl == true`.
//!
//! JS drives the returned [`Browser`]:
//!
//! - [`Browser::frame`] takes monotonic seconds (`performance.now() / 1000`)
//!   and returns whether the game or egui asked for another frame.
//! - Keyboard uses `KeyboardEvent.code` strings (`KeyW`, `Space`, …), matching
//!   the native host.
//! - Pointer, touch and scroll also append the same `io.events` objects as the
//!   native host (`kind: pointer|scroll`).
//! - [`Browser::take_requests`], [`Browser::deliver`], [`Browser::take_save`],
//!   [`Browser::take_events`] and [`Browser::take_display_limits`] move host I/O
//!   across the wasm boundary.
//! - [`crate::Io::motion_wanted`], [`crate::Io::motion_request`],
//!   [`Browser::set_gravity`], [`Browser::clear_gravity`] and
//!   [`Browser::deny_motion`] sync opt-in device tilt. Gravity is a unit vector
//!   in screen coordinates: +X right, +Y up, +Z towards the viewer. The game
//!   reads a positive `gravity[0]` when the right edge is down.
//! - [`Browser::render_audio`] fills interleaved stereo `f32` at 48 kHz through
//!   [`crate::Io::audio`].

use crate::egui::{
    self, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, Rect, TouchPhase,
    Vec2, ViewportId,
};
use crate::{render::Renderer, Game, Player};
use std::collections::{BTreeMap, HashMap};
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

/// Live browser session. Construct with [`open`].
#[wasm_bindgen]
pub struct Browser {
    player: Player,
    surface: wgpu::Surface<'static>,
    _instance: wgpu::Instance,
    canvas: HtmlCanvasElement,
    input: RawInput,
    modifiers: Modifiers,
    paused: bool,
    pointer: Pos2,
    primary_touch: Option<i32>,
    insets: [f32; 4],
    touches: BTreeMap<i32, Pos2>,
    pressed_buttons: Vec<PointerButton>,
    held_keys: Vec<Key>,
}

/// Open a wgpu surface on `canvas` and bind `game` to a [`Browser`].
///
/// Requests four samples. Pass `force_gl = true` to use WebGL2.
pub async fn open(
    game: Box<dyn Game>,
    canvas: HtmlCanvasElement,
    force_gl: bool,
) -> Result<Browser, JsValue> {
    open_with_samples(game, canvas, force_gl, 4).await
}

/// Choose the scene coverage budget when opening the surface.
pub async fn open_with_samples(
    game: Box<dyn Game>,
    canvas: HtmlCanvasElement,
    force_gl: bool,
    samples: u32,
) -> Result<Browser, JsValue> {
    console_error_panic_hook::set_once();
    let width = canvas.width().max(1);
    let height = canvas.height().max(1);
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: if force_gl {
            wgpu::Backends::GL
        } else {
            wgpu::Backends::BROWSER_WEBGPU
        },
        ..Default::default()
    });
    let surface = instance
        .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
        .map_err(|error| JsValue::from_str(&error.to_string()))?;
    let trace = web_sys::window()
        .and_then(|window| window.location().search().ok())
        .and_then(|query| web_sys::UrlSearchParams::new_with_str(&query).ok())
        .and_then(|params| params.get("gpuTrace"))
        .as_deref() == Some("1");
    let renderer = Renderer::profiled(&instance, Some(&surface), width, height, samples, trace)
        .await
        .map_err(|error| JsValue::from_str(&error))?;
    renderer.configure(&surface);
    let mut player = Player::new(game, renderer);
    player.io.size = [0, 0];
    Ok(Browser {
        player,
        surface,
        _instance: instance,
        canvas,
        input: RawInput::default(),
        modifiers: Modifiers::default(),
        paused: false,
        pointer: Pos2::ZERO,
        primary_touch: None,
        insets: [0.; 4],
        touches: BTreeMap::new(),
        pressed_buttons: Vec::new(),
        held_keys: Vec::new(),
    })
}

#[wasm_bindgen]
impl Browser {
    /// Snapshot completed GPU samples. Null when unsupported or disabled.
    pub fn gpu_report(&mut self) -> String {
        self.player.renderer.gpu_report().unwrap_or_default().to_string()
    }

    /// Replace the URL query map. `json` is a `{ [key]: string }` object.
    pub fn set_query(&mut self, json: &str) -> Result<(), JsValue> {
        let query: HashMap<String, String> =
            serde_json::from_str(json).map_err(|error| JsValue::from_str(&error.to_string()))?;
        self.player.io.query = query;
        Ok(())
    }

    pub fn open_saves(&mut self,owner:&str,world:&str,profile:&str,envelope:Option<String>)->Result<(),JsValue>{
        self.player.open_saves(owner,world,profile,envelope.as_deref()).map_err(|e|JsValue::from_str(&e))
    }

    /// Backing-store size in physical pixels and egui points scale.
    pub fn resize(&mut self, width: u32, height: u32, pixels_per_point: f32) {
        let width = width.max(1);
        let height = height.max(1);
        if self.canvas.width() != width {
            self.canvas.set_width(width);
        }
        if self.canvas.height() != height {
            self.canvas.set_height(height);
        }
        self.player.io.web_pixels_per_point = Some(pixels_per_point.max(f32::EPSILON));
    }

    pub fn set_modifiers(&mut self, alt: bool, ctrl: bool, shift: bool, mac_cmd: bool) {
        self.modifiers = Modifiers {
            alt,
            ctrl,
            shift,
            mac_cmd,
            command: ctrl || mac_cmd,
        };
        self.input.modifiers = self.modifiers;
    }

    pub fn hardware(&mut self, cores: u32, memory: f32) {
        self.player.io.cores = cores;
        self.player.io.memory_gb = memory;
    }
    pub fn max_texture_size(&self) -> u32 {
        self.player
            .renderer
            .device
            .limits()
            .max_texture_dimension_2d
    }
    pub fn set_touch(&mut self, touch: bool) {
        if touch {
            self.player.io.touch = true;
        }
    }

    pub fn mute(&mut self, muted: bool) {
        self.player.io.muted = muted;
    }

    pub fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        if paused {
            self.player.suspend();
            self.input.events.clear();
            self.cancel_active_inputs();
            self.input.events.push(Event::PointerGone);
        } else {
            self.input
                .events
                .push(Event::WindowFocused(self.input.focused));
        }
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn audio_active(&self) -> bool {
        self.player.io.audio_active
    }

    pub fn safe_area(&mut self, left: f32, top: f32, right: f32, bottom: f32) {
        self.insets = [left, top, right, bottom].map(|d| d.max(0.));
    }

    /// Store a finite gravity sample. Non-finite or near-zero vectors deny
    /// motion and clear [`crate::Io::gravity`].
    pub fn set_gravity(&mut self, x: f32, y: f32, z: f32) {
        let length_sq = x * x + y * y + z * z;
        if ![x, y, z, length_sq].into_iter().all(f32::is_finite) || length_sq <= f32::EPSILON {
            self.deny_motion();
            return;
        }
        let inv = length_sq.sqrt().recip();
        self.player.io.gravity = Some([x * inv, y * inv, z * inv]);
        self.player.io.motion_denied = false;
    }

    /// Drop the last sample without marking motion as denied.
    pub fn clear_gravity(&mut self) {
        self.player.io.gravity = None;
    }

    /// Sensors are denied, unavailable or invalid. Clears gravity and sets
    /// [`crate::Io::motion_denied`] so the game can fall back.
    pub fn deny_motion(&mut self) {
        self.player.io.gravity = None;
        self.player.io.motion_denied = true;
    }

    /// `code` is `KeyboardEvent.code`. Optional `text` is `KeyboardEvent.key`
    /// when it is a character for egui.
    pub fn key(&mut self, code: &str, down: bool, repeat: bool, text: Option<String>) {
        if self.paused {
            return;
        }
        if let Some(key) = map_key(code) {
            if down {
                if !self.held_keys.contains(&key) {
                    self.held_keys.push(key);
                }
            } else {
                self.held_keys.retain(|&k| k != key);
            }
            self.input.events.push(Event::Key {
                key,
                physical_key: Some(key),
                pressed: down,
                repeat,
                modifiers: self.modifiers,
            });
        }
        if down {
            if let Some(text) = text {
                if !text.is_empty()
                    && !self.modifiers.ctrl
                    && !self.modifiers.command
                    && !self.modifiers.alt
                    && text.chars().count() == 1
                {
                    self.input.events.push(Event::Text(text));
                }
            }
            if !self.player.ui.wants_keyboard_input() {
                self.player.io.key(code, true);
            }
        } else {
            self.player.io.key(code, false);
        }
    }

    /// CSS pixels relative to the canvas, matching the native logical pointer.
    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        if self.paused {
            return;
        }
        self.pointer = Pos2::new(x, y);
        self.input.events.push(Event::PointerMoved(self.pointer));
        if !self.player.ui.wants_pointer_input() {
            self.push_pointer("move", None);
        }
    }

    pub fn pointer_button(&mut self, x: f32, y: f32, button: i32, pressed: bool) {
        if self.paused {
            return;
        }
        self.pointer = Pos2::new(x, y);
        self.input.events.push(Event::PointerMoved(self.pointer));
        if let Some(button) = map_button(button) {
            if pressed {
                if !self.pressed_buttons.contains(&button) {
                    self.pressed_buttons.push(button);
                }
            } else {
                self.pressed_buttons.retain(|&b| b != button);
            }
            self.input.events.push(Event::PointerButton {
                pos: self.pointer,
                button,
                pressed,
                modifiers: self.modifiers,
            });
        }
        if !self.player.ui.wants_pointer_input() {
            self.push_pointer(
                if pressed { "down" } else { "up" },
                Some(button.max(0) as u16),
            );
        }
    }

    pub fn pointer_gone(&mut self) {
        if self.paused {
            return;
        }
        self.input.events.push(Event::PointerGone);
    }

    /// `phase` is `start`, `move`, `end` or `cancel`.
    pub fn touch(&mut self, id: i32, phase: &str, x: f32, y: f32, force: Option<f32>) {
        if self.paused {
            return;
        }
        self.player.io.touch = true;
        let pos = Pos2::new(x, y);
        let phase = match phase {
            "start" => TouchPhase::Start,
            "move" => TouchPhase::Move,
            "end" => TouchPhase::End,
            _ => TouchPhase::Cancel,
        };
        let is_primary = match phase {
            TouchPhase::Start => {
                self.touches.insert(id, pos);
                if self.primary_touch.is_none() {
                    self.primary_touch = Some(id);
                }
                self.primary_touch == Some(id)
            }
            TouchPhase::Move => {
                self.touches.insert(id, pos);
                self.primary_touch == Some(id)
            }
            TouchPhase::End | TouchPhase::Cancel => {
                self.touches.remove(&id);
                if self.primary_touch == Some(id) {
                    self.primary_touch = None;
                    true
                } else {
                    false
                }
            }
        };
        self.input.events.push(Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(id as u32 as u64),
            phase,
            pos,
            force,
        });
        if is_primary {
            self.pointer = pos;
            if phase == TouchPhase::Start {
                self.input.events.push(Event::PointerMoved(pos));
                self.input.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: self.modifiers,
                });
            } else if phase == TouchPhase::Move {
                self.input.events.push(Event::PointerMoved(pos));
            } else {
                self.input.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: self.modifiers,
                });
                self.input.events.push(Event::PointerGone);
            }
            if !self.player.ui.wants_pointer_input() {
                let kind = match phase {
                    TouchPhase::Start => "down",
                    TouchPhase::Move => "move",
                    TouchPhase::End => "up",
                    TouchPhase::Cancel => "cancel",
                };
                self.push_pointer(kind, Some(0));
            }
        }
    }

    pub fn scroll(&mut self, dx: f32, dy: f32, unit: &str) {
        if self.paused {
            return;
        }
        let unit = if unit == "line" {
            MouseWheelUnit::Line
        } else if unit == "page" {
            MouseWheelUnit::Page
        } else {
            MouseWheelUnit::Point
        };
        self.input.events.push(Event::MouseWheel {
            unit,
            delta: Vec2::new(dx, dy),
            modifiers: self.modifiers,
        });
        if !self.player.ui.wants_pointer_input() {
            self.player.io.events.push(serde_json::json!({
                "kind": "scroll",
                "dx": dx,
                "dy": dy,
            }));
        }
    }

    pub fn focus(&mut self) {
        self.input.focused = true;
        if !self.paused {
            self.input.events.push(Event::WindowFocused(true));
        }
    }

    pub fn blur(&mut self) {
        self.input.focused = false;
        self.player.io.blur();
        self.cancel_active_inputs();
        if !self.paused {
            self.input.events.push(Event::WindowFocused(false));
            self.input.events.push(Event::PointerGone);
        }
    }

    /// Dispatch the changes of one DOM event before the next RAF. Keep
    /// pointer events in RawInput so UI hit testing stays on the frame path.
    pub fn dispatch_touches(&mut self, count: usize, now: f64) -> bool {
        if self.paused || count == 0 || count > 32 || !now.is_finite() {
            return false;
        }
        let mut touches: Vec<_> = self
            .input
            .events
            .iter()
            .rev()
            .filter(|e| matches!(e, Event::Touch { .. }))
            .take(count)
            .cloned()
            .collect();
        touches.reverse();
        let player = &mut self.player;
        player.game.touch_batch(&mut player.io, &touches, now);
        !player.io.events.is_empty()
    }

    /// Draw one frame. `now` is monotonic seconds. Returns true when the game
    /// or egui requested another frame.
    pub fn frame(&mut self, now: f64) -> Result<bool, JsValue> {
        if self.paused {
            return Ok(false);
        }
        let size = [self.canvas.width(), self.canvas.height()];
        let input = self.take_input();
        let wanted = self.player.io.motion_wanted;
        match self.player.draw(&self.surface, size, now, input) {
            Ok(again) => {
                let io = &mut self.player.io;
                let request = std::mem::take(&mut io.motion_request);
                if request || io.motion_wanted != wanted {
                    io.events.push(serde_json::json!({"kind":"mauri-orientation","wanted":io.motion_wanted,"request":request}));
                }
                Ok(again)
            }
            Err(error) => {
                self.player.io.error = Some(error.clone());
                Err(JsValue::from_str(&error))
            }
        }
    }

    pub fn take_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.player.io.requests)
    }

    pub fn root_raw_size(&self, path: &str) -> usize {
        self.player
            .io
            .root_requests
            .get(path)
            .copied()
            .unwrap_or_default()
    }

    pub fn deliver_root(&mut self, path: String, bytes: Vec<u8>) {
        let io = &mut self.player.io;
        if io.root_requests.remove(&path) != Some(bytes.len()) {
            io.deliver(path, Err("Invalid decompressed scene length".into()));
            return;
        }
        if !io.finish_asset(&path, true) { return; }
        io.inflated_roots.insert(path, bytes);
    }

    pub fn deliver(&mut self, path: String, bytes: Option<Vec<u8>>, error: Option<String>) {
        self.player.io.root_requests.remove(&path);
        let data = match (bytes, error) {
            (_, Some(error)) => Err(error),
            (Some(bytes), None) => Ok(bytes),
            (None, None) => Err("empty asset".into()),
        };
        self.player.io.deliver(path, data);
    }

    /// Transfer ownership of this immutable batch to the browser writer.
    pub fn take_checkpoint(&mut self) -> Option<String> {
        let saves=&mut self.player.io.saves;
        let batch=saves.pending()?.to_owned();
        saves.acknowledge();
        Some(batch)
    }

    /// JSON array of [`crate::Io::events`]. Clears the queue.
    pub fn take_events(&mut self) -> String {
        let events = std::mem::take(&mut self.player.io.events);
        serde_json::to_string(&events).unwrap_or_else(|_| "[]".into())
    }

    /// Consume a pending [`crate::Io::set_display_limits`] request once.
    /// `None` when the game did not change fps or the optional DPR cap.
    pub fn take_display_limits(&mut self) -> Option<String> {
        let (fps, max_dpr) = self.player.io.take_display_limits()?;
        Some(match max_dpr {
            Some(dpr) => format!("{{\"fps\":{fps},\"max_dpr\":{dpr}}}"),
            None => format!("{{\"fps\":{fps},\"max_dpr\":null}}"),
        })
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.player.io.error.take()
    }

    /// Fill interleaved stereo samples at 48 kHz. Silence when muted or paused.
    pub fn render_audio(&mut self, output: &mut [f32]) {
        if self.paused {
            output.fill(0.0);
            return;
        }
        if self.player.io.muted {
            self.player.io.audio.render(output);
            output.fill(0.0);
            return;
        }
        self.player.io.audio.render(output);
    }
}

impl Browser {
    fn cancel_active_inputs(&mut self) {
        let keys = std::mem::take(&mut self.held_keys);
        for key in keys {
            self.input.events.push(Event::Key {
                key,
                physical_key: Some(key),
                pressed: false,
                repeat: false,
                modifiers: self.modifiers,
            });
        }
        let touches = std::mem::take(&mut self.touches);
        for (id, pos) in touches {
            self.input.events.push(Event::Touch {
                device_id: egui::TouchDeviceId(0),
                id: egui::TouchId(id as u32 as u64),
                phase: TouchPhase::Cancel,
                pos,
                force: None,
            });
        }
        if self.primary_touch.take().is_some() {
            self.input.events.push(Event::PointerButton {
                pos: self.pointer,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: self.modifiers,
            });
        }
        let buttons = std::mem::take(&mut self.pressed_buttons);
        for button in buttons {
            self.input.events.push(Event::PointerButton {
                pos: self.pointer,
                button,
                pressed: false,
                modifiers: self.modifiers,
            });
        }
    }

    fn take_input(&mut self) -> RawInput {
        let ppp = self.player.io.web_pixels_per_point.unwrap_or(1.0);
        let width = self.canvas.width() as f32 / ppp;
        let height = self.canvas.height() as f32 / ppp;
        let focused = self.input.focused;
        let mut input = std::mem::take(&mut self.input);
        input.modifiers = self.modifiers;
        input.focused = focused;
        let [l, t, r, b] = self.insets;
        input.screen_rect = Some(Rect::from_min_max(
            Pos2::new(l, t),
            Pos2::new((width - r).max(l + 1.), (height - b).max(t + 1.)),
        ));
        if let Some(viewport) = input.viewports.get_mut(&ViewportId::ROOT) {
            viewport.native_pixels_per_point = Some(ppp);
        }
        self.input.focused = focused;
        self.input.modifiers = self.modifiers;
        input
    }

    fn push_pointer(&mut self, phase: &str, button: Option<u16>) {
        let mut event = serde_json::json!({
            "kind": "pointer",
            "phase": phase,
            "x": self.pointer.x,
            "y": self.pointer.y,
        });
        if let Some(button) = button {
            event["button"] = serde_json::json!(button);
        }
        self.player.io.events.push(event);
    }
}

fn map_button(button: i32) -> Option<PointerButton> {
    match button {
        0 => Some(PointerButton::Primary),
        1 => Some(PointerButton::Middle),
        2 => Some(PointerButton::Secondary),
        3 => Some(PointerButton::Extra1),
        4 => Some(PointerButton::Extra2),
        _ => None,
    }
}

fn map_key(code: &str) -> Option<Key> {
    Some(match code {
        "ArrowDown" => Key::ArrowDown,
        "ArrowLeft" => Key::ArrowLeft,
        "ArrowRight" => Key::ArrowRight,
        "ArrowUp" => Key::ArrowUp,
        "Escape" => Key::Escape,
        "Tab" => Key::Tab,
        "Backspace" => Key::Backspace,
        "Enter" | "NumpadEnter" => Key::Enter,
        "Space" => Key::Space,
        "Insert" => Key::Insert,
        "Delete" => Key::Delete,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "Minus" | "NumpadSubtract" => Key::Minus,
        "Equal" => Key::Equals,
        "Comma" => Key::Comma,
        "Period" | "NumpadDecimal" => Key::Period,
        "Slash" | "NumpadDivide" => Key::Slash,
        "Backslash" => Key::Backslash,
        "Semicolon" => Key::Semicolon,
        "Quote" => Key::Quote,
        "Backquote" => Key::Backtick,
        "BracketLeft" => Key::OpenBracket,
        "BracketRight" => Key::CloseBracket,
        "Digit0" | "Numpad0" => Key::Num0,
        "Digit1" | "Numpad1" => Key::Num1,
        "Digit2" | "Numpad2" => Key::Num2,
        "Digit3" | "Numpad3" => Key::Num3,
        "Digit4" | "Numpad4" => Key::Num4,
        "Digit5" | "Numpad5" => Key::Num5,
        "Digit6" | "Numpad6" => Key::Num6,
        "Digit7" | "Numpad7" => Key::Num7,
        "Digit8" | "Numpad8" => Key::Num8,
        "Digit9" | "Numpad9" => Key::Num9,
        "KeyA" => Key::A,
        "KeyB" => Key::B,
        "KeyC" => Key::C,
        "KeyD" => Key::D,
        "KeyE" => Key::E,
        "KeyF" => Key::F,
        "KeyG" => Key::G,
        "KeyH" => Key::H,
        "KeyI" => Key::I,
        "KeyJ" => Key::J,
        "KeyK" => Key::K,
        "KeyL" => Key::L,
        "KeyM" => Key::M,
        "KeyN" => Key::N,
        "KeyO" => Key::O,
        "KeyP" => Key::P,
        "KeyQ" => Key::Q,
        "KeyR" => Key::R,
        "KeyS" => Key::S,
        "KeyT" => Key::T,
        "KeyU" => Key::U,
        "KeyV" => Key::V,
        "KeyW" => Key::W,
        "KeyX" => Key::X,
        "KeyY" => Key::Y,
        "KeyZ" => Key::Z,
        "F1" => Key::F1,
        "F2" => Key::F2,
        "F3" => Key::F3,
        "F4" => Key::F4,
        "F5" => Key::F5,
        "F6" => Key::F6,
        "F7" => Key::F7,
        "F8" => Key::F8,
        "F9" => Key::F9,
        "F10" => Key::F10,
        "F11" => Key::F11,
        "F12" => Key::F12,
        "F13" => Key::F13,
        "F14" => Key::F14,
        "F15" => Key::F15,
        "F16" => Key::F16,
        "F17" => Key::F17,
        "F18" => Key::F18,
        "F19" => Key::F19,
        "F20" => Key::F20,
        _ => return None,
    })
}

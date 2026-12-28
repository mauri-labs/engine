//! Standalone vehicle cameras ported from the web client.
//!
//! The host feeds already-interpolated chassis poses. This library damps follow
//! focus, chase heading, nitro burst and look/orbit returns; it never talks to
//! the DOM.
//!
//! # Pose layout
//!
//! `poses` is 41 `f32`s: body XYZ, body quaternion XYZW, four wheel poses of
//! seven floats, then chassis **forward** at `[35..38]` and **up** at `[38..41]`.
//! Local axes match the cockpit: **+X right, +Y up, −Z forward**. A local point
//! is `origin + right·x + up·y − forward·z` with `right = forward × up`.
//! Canonical rest: forward `(0,0,−1)`, up `(0,1,0)` → right `(1,0,0)`, so the
//! car faces −Z and chase sits on +Z.
//!
//! # Modes
//!
//! | `Mode` | Name | Zoom | Look |
//! |---|---|---|---|
//! | [`Mode::Follow`] | Follow | `span` 42…108, default 70 | none |
//! | [`Mode::Chase`] | Chase | `radius` 4.2…11, default 7.1 | heading-relative orbit |
//! | [`Mode::Cabin`] | Cabin | none | mouse look ±100° yaw / ±25° pitch |
//! | [`Mode::Hood`] | Hood | none | none |
//!
//! Cycle with [`next_camera`]. Cabin is skipped when [`Camera::cockpit`] is
//! false. [`Camera::default`] starts in follow, snapped, with default driver
//! settings, the default seat and no measured headroom.
//!
//! # Update
//!
//! [`Camera::update`] returns a [`View`]. Perspective modes fill `fov` in
//! degrees and set `ortho_height` to `0`. Follow is orthographic: `fov` is `0`
//! and `ortho_height` is the vertical span. Eye in follow is
//! `(focus.x, 160, focus.z + 70)`.
//!
//! `dt` is seconds. `velocity` is world m/s. `width`/`height` are the viewport
//! in pixels. `boosted` widens follow height and perspective FOV; burst rises
//! faster than it falls. Set [`Camera::snap`] to jump dampers after a mode
//! change, reset or recovery.
//!
//! # Controls (no DOM)
//!
//! Call these from the host’s pointer and wheel handlers. Pixel deltas use
//! [`Camera::look_width`] (default 840) and [`Camera::viewport_height`]
//! (default 620), matching the former canvas client size — not the render
//! `width`/`height` passed to `update`.
//!
//! - [`Camera::pointer_down`] / [`pointer_move`](Camera::pointer_move) /
//!   [`pointer_up`](Camera::pointer_up) / [`pointer_cancel`](Camera::pointer_cancel).
//!   Cabin look: primary left mouse only. Chase orbit: primary pointer, mouse
//!   left button or touch. Drag right on chase decreases yaw (`dx * 0.01`);
//!   drag down raises elevation (`dy * 0.007`) clamped to `[0.16, 1.22]`.
//!   Cabin look scale is `3 * 100° / max(1, look_width)`.
//! - Release starts a smooth return: cabin 0.4 s, chase `0.44 + 0.09·|yaw|` s.
//! - [`Camera::wheel`] ignores Ctrl/Meta. `delta_y * 0.001` (line mode ×16,
//!   page mode × viewport height) is passed to [`Camera::shift`].
//! - [`Camera::shift`] multiplies the current zoom by `exp(value)`. Positive
//!   values zoom out. [`Camera::set_scale`] writes an absolute span or radius.
//! - Keys from the former client: `=` / numpad `+` call `shift(-0.14)`,
//!   `-` / numpad `-` call `shift(0.14)`.
//! - [`Camera::reset_look`] clears look, orbit, return timers and capture.
//!
//! # Settings
//!
//! [`driver_settings`] clamps and rounds saved sliders. Defaults sit at the
//! midpoint of each range: depth 8 cm (−8…24), height 4 cm (−4…12), FOV −12°
//! (−36…12). [`driver_height`] stretches only the upper half of seat travel when
//! [`Camera::headroom`] is set. [`driver_fov`] keeps ~89° horizontal at 16:9
//! for the default offset, widens on narrow aspects, caps portrait at 75°,
//! then adds the slider offset and `3° · burst`.
//!
//! Assign [`Camera::seat`], [`Camera::headroom`] and [`Camera::driver`] when
//! the host changes vehicle or moves a driving-view slider.

use glam::Vec3;
use std::f32::consts::PI;

const MAX_YAW: f32 = 100. * PI / 180.;
const MAX_PITCH: f32 = 25. * PI / 180.;
const RETURN_SECONDS: f32 = 0.4;
const CHASE_LIFT: f32 = 3.45;
const MIN_ORBIT_ELEV: f32 = 0.16;
const MAX_ORBIT_ELEV: f32 = 1.22;
const DEFAULT_LOOK_WIDTH: f32 = 840.;
const DEFAULT_VIEWPORT_HEIGHT: f32 = 620.;

/// Follow, chase, cabin, hood — same order as the host picker.
const CAMERA_COUNT: i32 = 4;

const SEAT_HEIGHT_VALUE: f32 = 4.;
const SEAT_HEIGHT_MAX: f32 = 12.;
const FOV_MIDPOINT: f32 = -12.;
const DEFAULT_FOV: f32 = 58.;
const ASPECT_FLOOR: f32 = 1.55;
const PORTRAIT_FOV_CAP: f32 = 75.;
const BOOST_FOV: f32 = 3.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Follow = 0,
    Chase = 1,
    Cabin = 2,
    Hood = 3,
}

impl Mode {
    pub fn from_index(mode: i32) -> Option<Self> {
        match mode {
            0 => Some(Self::Follow),
            1 => Some(Self::Chase),
            2 => Some(Self::Cabin),
            3 => Some(Self::Hood),
            _ => None,
        }
    }

    pub fn index(self) -> u8 {
        self as u8
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoomSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub value: f32,
}

pub const FOLLOW_ZOOM: ZoomSpec = ZoomSpec {
    key: "span",
    label: "Span",
    min: 42.,
    max: 108.,
    step: 1.,
    value: 70.,
};

pub const CHASE_ZOOM: ZoomSpec = ZoomSpec {
    key: "radius",
    label: "Distance",
    min: 4.2,
    max: 11.,
    step: 0.1,
    value: 7.1,
};

pub fn zoom_settings(mode: Mode) -> Option<ZoomSpec> {
    match mode {
        Mode::Follow => Some(FOLLOW_ZOOM),
        Mode::Chase => Some(CHASE_ZOOM),
        Mode::Cabin | Mode::Hood => None,
    }
}

pub fn available(mode: i32, cockpit: bool) -> bool {
    Mode::from_index(mode).is_some_and(|m| m != Mode::Cabin || cockpit)
}

pub fn next_camera(mode: i32, cockpit: bool) -> i32 {
    let next = (mode + 1).rem_euclid(CAMERA_COUNT);
    if available(next, cockpit) {
        next
    } else {
        Mode::Hood.index() as i32
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Adjustment {
    pub key: &'static str,
    pub label: &'static str,
    pub min: i32,
    pub max: i32,
    pub value: i32,
    pub unit: &'static str,
}

pub const ADJUSTMENTS: [Adjustment; 3] = [
    Adjustment {
        key: "depth",
        label: "Depth",
        min: -8,
        max: 24,
        value: 8,
        unit: " cm",
    },
    Adjustment {
        key: "height",
        label: "Height",
        min: -4,
        max: 12,
        value: 4,
        unit: " cm",
    },
    Adjustment {
        key: "fov",
        label: "FOV",
        min: -36,
        max: 12,
        value: -12,
        unit: "°",
    },
];

/// Saved slider positions. Defaults are the range midpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriverSettings {
    pub depth: i32,
    pub height: i32,
    pub fov: i32,
}

impl Default for DriverSettings {
    fn default() -> Self {
        driver_settings(None)
    }
}

/// Raw host values before clamp/round. `None` or non-finite fields use defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DriverRaw {
    pub depth: Option<f32>,
    pub height: Option<f32>,
    pub fov: Option<f32>,
}

fn clamp_i(n: f32, min: i32, max: i32) -> i32 {
    (n.round() as i32).clamp(min, max)
}

fn setting_or(raw: Option<f32>, spec: Adjustment) -> i32 {
    match raw {
        Some(n) if n.is_finite() => clamp_i(n, spec.min, spec.max),
        _ => spec.value,
    }
}

pub fn driver_settings(raw: Option<DriverRaw>) -> DriverSettings {
    let raw = raw.unwrap_or_default();
    DriverSettings {
        depth: setting_or(raw.depth, ADJUSTMENTS[0]),
        height: setting_or(raw.height, ADJUSTMENTS[1]),
        fov: setting_or(raw.fov, ADJUSTMENTS[2]),
    }
}

/// Default cabin seat `[x, y, z, pitch]` in chassis metres.
pub const DEFAULT_SEAT: [f32; 4] = [-0.36, 0.43, 0.273, 0.65];

/// Seat height in centimetres. Only travel above the default scales with headroom.
pub fn driver_height(headroom: Option<f32>, setting: f32) -> f32 {
    if setting <= SEAT_HEIGHT_VALUE || headroom.is_none() {
        return setting;
    }
    let rise = headroom.unwrap();
    SEAT_HEIGHT_VALUE + (setting - SEAT_HEIGHT_VALUE) * rise / (SEAT_HEIGHT_MAX - SEAT_HEIGHT_VALUE)
}

/// Landscape 16:9 cockpit default is 58°. Narrower aspects widen from that tangent.
pub fn driver_fov(aspect: f32, offset: f32, burst: f32) -> f32 {
    let half_angle = DEFAULT_FOV * PI / 360.;
    let base = (half_angle.tan() * (ASPECT_FLOOR / aspect).max(1.)).atan() * 360. / PI;
    base.min(PORTRAIT_FOV_CAP) + (offset - FOV_MIDPOINT) + BOOST_FOV * burst
}

/// Eye, look-at and lens. Follow uses `ortho_height`; other modes use `fov`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub eye: [f32; 3],
    pub target: [f32; 3],
    pub fov: f32,
    pub ortho_height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointer {
    pub id: u32,
    pub mouse: bool,
    pub primary: bool,
    pub button: i32,
    pub buttons: u32,
    pub x: f32,
    pub y: f32,
}

impl Pointer {
    pub fn mouse(id: u32, x: f32, y: f32) -> Self {
        Self {
            id,
            mouse: true,
            primary: true,
            button: 0,
            buttons: 1,
            x,
            y,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    id: u32,
    x: f32,
    y: f32,
}

#[derive(Clone, Copy, Debug)]
struct LookReturn {
    yaw: f32,
    pitch: f32,
    elapsed: f32,
}

#[derive(Clone, Copy, Debug)]
struct OrbitReturn {
    yaw: f32,
    elev: f32,
    elapsed: f32,
    seconds: f32,
}

fn chase_radius() -> f32 {
    CHASE_ZOOM.value
}

fn chase_elev() -> f32 {
    CHASE_LIFT.atan2(chase_radius())
}

fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    v.min(hi).max(lo)
}

fn wrapped(angle: f32) -> f32 {
    angle.sin().atan2(angle.cos())
}

fn ease_back(elapsed: &mut f32, dt: f32, seconds: f32) -> f32 {
    *elapsed += dt;
    let t = (*elapsed / seconds).min(1.);
    1. - t * t * (3. - 2. * t)
}

fn arr(v: Vec3) -> [f32; 3] {
    v.to_array()
}

/// Chassis basis from `poses[35..]`. `right = forward × up`.
/// Rest pose: forward `(0,0,−1)`, up `(0,1,0)` → right `(1,0,0)`.
pub fn local_point(poses: &[f32; 41], x: f32, y: f32, z: f32) -> [f32; 3] {
    let origin = Vec3::new(poses[0], poses[1], poses[2]);
    let forward = Vec3::new(poses[35], poses[36], poses[37]);
    let up = Vec3::new(poses[38], poses[39], poses[40]);
    let right = forward.cross(up);
    arr(origin + right * x + up * y - forward * z)
}

pub struct Camera {
    pub driver: DriverSettings,
    pub mode: Mode,
    pub focus: [f32; 3],
    pub heading: f32,
    pub snap: bool,
    pub radius: f32,
    pub span: f32,
    pub pace: f32,
    pub burst: f32,
    pub leads: [f32; 2],
    pub lift: f32,
    pub look_yaw: f32,
    pub look_pitch: f32,
    pub orbit_yaw: f32,
    pub orbit_elev: f32,
    /// Seat `[x, y, z, pitch]` in chassis metres.
    pub seat: [f32; 4],
    /// Measured upward travel in centimetres. `None` keeps unscaled seat height.
    pub headroom: Option<f32>,
    /// When false, [`next_camera`] skips cabin.
    pub cockpit: bool,
    /// Canvas client width used for cabin look scale.
    pub look_width: f32,
    /// Canvas client height used for page-mode wheel deltas.
    pub viewport_height: f32,
    drag: Option<Drag>,
    look_return: Option<LookReturn>,
    orbit_return: Option<OrbitReturn>,
    captured: Option<u32>,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            driver: DriverSettings::default(),
            mode: Mode::Follow,
            focus: [0., 0., 0.],
            heading: 0.,
            snap: true,
            radius: chase_radius(),
            span: FOLLOW_ZOOM.value,
            pace: 0.,
            burst: 0.,
            leads: [0., 0.],
            lift: 0.,
            look_yaw: 0.,
            look_pitch: 0.,
            orbit_yaw: 0.,
            orbit_elev: chase_elev(),
            seat: DEFAULT_SEAT,
            headroom: None,
            cockpit: true,
            look_width: DEFAULT_LOOK_WIDTH,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            drag: None,
            look_return: None,
            orbit_return: None,
            captured: None,
        }
    }
}

impl Camera {
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn look_returning(&self) -> bool {
        self.look_return.is_some()
    }

    pub fn orbit_returning(&self) -> bool {
        self.orbit_return.is_some()
    }

    pub fn has_pointer_capture(&self, id: u32) -> bool {
        self.captured == Some(id)
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.reset_look();
        self.mode = mode;
        self.snap = true;
    }

    fn end_drag(&mut self, id: u32) {
        if self.drag.map(|d| d.id) != Some(id) {
            return;
        }
        self.drag = None;
        if self.captured == Some(id) {
            self.captured = None;
        }
        if self.mode == Mode::Cabin && (self.look_yaw != 0. || self.look_pitch != 0.) {
            self.look_return = Some(LookReturn {
                yaw: self.look_yaw,
                pitch: self.look_pitch,
                elapsed: 0.,
            });
        } else if self.mode == Mode::Chase
            && (self.orbit_yaw != 0. || self.orbit_elev != chase_elev())
        {
            self.orbit_return = Some(OrbitReturn {
                yaw: self.orbit_yaw,
                elev: self.orbit_elev,
                elapsed: 0.,
                seconds: 0.44 + 0.09 * self.orbit_yaw.abs(),
            });
        }
    }

    pub fn pointer_down(&mut self, e: Pointer) {
        if self.drag.is_some() {
            return;
        }
        if self.mode == Mode::Cabin {
            if !e.mouse || e.button != 0 || !e.primary {
                return;
            }
            self.look_return = None;
        } else if self.mode == Mode::Chase {
            if !e.primary {
                return;
            }
            if e.mouse && e.button != 0 {
                return;
            }
            self.orbit_return = None;
        } else {
            return;
        }
        self.captured = Some(e.id);
        self.drag = Some(Drag {
            id: e.id,
            x: e.x,
            y: e.y,
        });
    }

    pub fn pointer_move(&mut self, e: Pointer) {
        let Some(mut drag) = self.drag else {
            return;
        };
        if drag.id != e.id {
            return;
        }
        let dx = e.x - drag.x;
        let dy = e.y - drag.y;
        drag.x = e.x;
        drag.y = e.y;
        self.drag = Some(drag);
        if self.mode == Mode::Chase {
            if e.mouse && e.buttons & 1 == 0 {
                self.end_drag(e.id);
                return;
            }
            self.orbit_yaw = wrapped(self.orbit_yaw - dx * 0.01);
            self.orbit_elev = clamp(self.orbit_elev + dy * 0.007, MIN_ORBIT_ELEV, MAX_ORBIT_ELEV);
        } else if self.mode == Mode::Cabin {
            if e.buttons & 1 == 0 {
                self.end_drag(e.id);
                return;
            }
            let scale = (3. * MAX_YAW) / self.look_width.max(1.);
            self.look_yaw = clamp(self.look_yaw + dx * scale, -MAX_YAW, MAX_YAW);
            self.look_pitch = clamp(self.look_pitch - dy * scale, -MAX_PITCH, MAX_PITCH);
        }
    }

    pub fn pointer_up(&mut self, e: Pointer) {
        self.end_drag(e.id);
    }

    pub fn pointer_cancel(&mut self, e: Pointer) {
        self.end_drag(e.id);
    }

    pub fn lost_pointer_capture(&mut self, e: Pointer) {
        self.end_drag(e.id);
    }

    /// `delta_mode`: 0 pixels, 1 lines, 2 pages.
    pub fn wheel(&mut self, delta_y: f32, delta_mode: u32, ctrl: bool, meta: bool) -> Option<f32> {
        if zoom_settings(self.mode).is_none() || ctrl || meta {
            return None;
        }
        let pixels = delta_y
            * match delta_mode {
                1 => 16.,
                2 => self.viewport_height,
                _ => 1.,
            };
        self.shift(pixels * 0.001)
    }

    pub fn reset_look(&mut self) {
        let id = self.drag.map(|d| d.id);
        self.drag = None;
        self.look_return = None;
        self.orbit_return = None;
        self.look_yaw = 0.;
        self.look_pitch = 0.;
        self.orbit_yaw = 0.;
        self.orbit_elev = chase_elev();
        if let Some(id) = id {
            if self.captured == Some(id) {
                self.captured = None;
            }
        }
    }

    pub fn shift(&mut self, value: f32) -> Option<f32> {
        let spec = zoom_settings(self.mode)?;
        let current = if spec.key == "span" {
            self.span
        } else {
            self.radius
        };
        self.set_scale(current * value.exp())
    }

    pub fn set_scale(&mut self, value: f32) -> Option<f32> {
        let spec = zoom_settings(self.mode)?;
        if value.is_nan() {
            return None;
        }
        let next = clamp(value, spec.min, spec.max);
        if spec.key == "span" {
            self.span = next;
        } else {
            self.radius = next;
        }
        Some(next)
    }

    pub fn update(
        &mut self,
        dt: f32,
        poses: &[f32; 41],
        velocity: [f32; 3],
        width: f32,
        height: f32,
        boosted: bool,
    ) -> View {
        let a = width.max(1.) / height.max(1.);
        let mode = self.mode;
        let x = poses[0];
        let y = poses[1];
        let z = poses[2];
        let fx = poses[35];
        let fy = poses[36];
        let fz = poses[37];
        let ux = poses[38];
        let uy = poses[39];
        let uz = poses[40];
        let speed = velocity[0].hypot(velocity[2]);
        let damp = |k: f32| {
            if self.snap {
                1.
            } else {
                1. - (-k * dt).exp()
            }
        };
        self.pace += (speed - self.pace) * damp(6.);
        self.lift += (y - self.lift) * damp(8.);
        let rush = clamp((self.pace - 4.) / 24., 0., 1.);
        let target = if boosted {
            clamp(speed / 12., 0., 1.)
        } else {
            0.
        };
        self.burst += (target - self.burst) * damp(if boosted { 9. } else { 3.2 });
        if self.burst < 0.001 {
            self.burst = 0.;
        }
        let result = if mode == Mode::Follow {
            let span = clamp(self.span, FOLLOW_ZOOM.min, FOLLOW_ZOOM.max);
            let ortho = ((span + 4. * rush) * (1. + 0.095 * self.burst)) / clamp(a, 1.1, 2.35);
            for i in [0usize, 2] {
                let extent = ortho * if i == 0 { a } else { 1. };
                let edge = extent * 0.23;
                let lead = clamp(velocity[i] * (0.45 + 0.16 * rush), -edge, edge);
                let slot = if i == 0 { 0 } else { 1 };
                self.leads[slot] += (lead - self.leads[slot]) * damp(10.);
                let goal = poses[i] + self.leads[slot];
                let next = self.focus[i] + (goal - self.focus[i]) * damp(5.);
                let margin = (0.29 * extent).min(0.46 * extent - 3.2).max(0.);
                self.focus[i] = clamp(next, poses[i] - margin, poses[i] + margin);
            }
            self.focus[1] = 0.;
            View {
                eye: [self.focus[0], 160., self.focus[2] + 70.],
                target: self.focus,
                fov: 0.,
                ortho_height: ortho,
            }
        } else if mode == Mode::Chase {
            let delta = fx.atan2(-fz) - self.heading;
            self.heading += wrapped(delta) * damp(7.);
            if let Some(mut back) = self.orbit_return {
                let keep = ease_back(&mut back.elapsed, dt, back.seconds);
                self.orbit_yaw = back.yaw * keep;
                self.orbit_elev = chase_elev() + (back.elev - chase_elev()) * keep;
                if keep == 0. {
                    self.orbit_return = None;
                    self.orbit_yaw = 0.;
                    self.orbit_elev = chase_elev();
                } else {
                    self.orbit_return = Some(back);
                }
            }
            // Sphere about the moving chassis so tilting never zooms out.
            let angle = self.heading + self.orbit_yaw;
            let orbit = clamp(
                self.orbit_yaw.hypot(self.orbit_elev - chase_elev()) / 0.65,
                0.,
                1.,
            );
            let blend = orbit * orbit * (3. - 2. * orbit);
            let close = clamp(
                (chase_radius() - self.radius) / (chase_radius() - CHASE_ZOOM.min),
                0.,
                1.,
            );
            let look_ahead = 4.1 * (1. - blend) * (1. - close);
            let side = self.orbit_yaw.sin().abs();
            let clearance = clamp(1. / a - 1.32, 0., 2.) * (0.9 + 1.2 * side) * close;
            let distance = (self.radius + clearance) / chase_elev().cos();
            let planar = distance * self.orbit_elev.cos();
            let portrait = clamp(1. - a, 0., 1.);
            View {
                eye: [
                    x - planar * angle.sin(),
                    self.lift + distance * self.orbit_elev.sin(),
                    z + planar * angle.cos(),
                ],
                target: [
                    x + look_ahead * self.heading.sin(),
                    self.lift + 0.14 - 0.65 * close * (1. - blend),
                    z - look_ahead * self.heading.cos(),
                ],
                fov: 61.
                    + rush * 9.
                    + 10. * self.burst
                    + 13. * portrait
                    + blend * (clamp(44. / a, 48., 108.) - 61. - 13. * portrait),
                ortho_height: 0.,
            }
        } else if mode == Mode::Hood {
            let eye = [
                x + 0.77 * ux + 0.64 * fx,
                y + 0.77 * uy + 0.64 * fy,
                z + 0.77 * uz + 0.64 * fz,
            ];
            View {
                eye,
                target: [
                    eye[0] + 12. * poses[35] - 1.8 * poses[38],
                    eye[1] + 12. * poses[36] - 1.8 * poses[39],
                    eye[2] + 12. * poses[37] - 1.8 * poses[40],
                ],
                fov: 76. + rush * 8. + 9. * self.burst,
                ortho_height: 0.,
            }
        } else {
            let [sx, base_y, base_z, pitch] = self.seat;
            let sy = base_y + driver_height(self.headroom, self.driver.height as f32) / 100.;
            let sz = base_z - self.driver.depth as f32 / 100.;
            let eye = local_point(poses, sx, sy, sz);
            if let Some(mut back) = self.look_return {
                let keep = ease_back(&mut back.elapsed, dt, RETURN_SECONDS);
                self.look_yaw = back.yaw * keep;
                self.look_pitch = back.pitch * keep;
                if keep == 0. {
                    self.look_return = None;
                } else {
                    self.look_return = Some(back);
                }
            }
            let mut tx = sx;
            let mut ty = sy - pitch;
            let mut tz = sz - 12.;
            if self.look_yaw != 0. || self.look_pitch != 0. {
                let dist = pitch.hypot(12.);
                let tilt = (-pitch).atan2(12.) + self.look_pitch;
                let flat = tilt.cos() * dist;
                tx = sx + self.look_yaw.sin() * flat;
                ty = sy + tilt.sin() * dist;
                tz = sz - self.look_yaw.cos() * flat;
            }
            View {
                eye,
                target: local_point(poses, tx, ty, tz),
                fov: driver_fov(a, self.driver.fov as f32, self.burst),
                ortho_height: 0.,
            }
        };
        self.snap = false;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: f32 = 1280.;
    const HEIGHT: f32 = 720.;
    const VEL: [f32; 3] = [0., 0., 0.];

    fn pointer(x: f32, y: f32) -> Pointer {
        Pointer::mouse(1, x, y)
    }

    fn pose_of(pos: [f32; 3], forward: [f32; 3], up: [f32; 3]) -> [f32; 41] {
        let mut pose = [0.; 41];
        pose[0] = pos[0];
        pose[1] = pos[1];
        pose[2] = pos[2];
        pose[6] = 1.;
        pose[35..38].copy_from_slice(&forward);
        pose[38..41].copy_from_slice(&up);
        pose
    }

    fn rest_pose() -> [f32; 41] {
        pose_of([0., 0., 0.], [0., 0., -1.], [0., 1., 0.])
    }

    fn look_dir(view: View) -> [f32; 3] {
        let d = [
            view.target[0] - view.eye[0],
            view.target[1] - view.eye[1],
            view.target[2] - view.eye[2],
        ];
        let n = d[0].hypot(d[1]).hypot(d[2]).max(1e-8);
        [d[0] / n, d[1] / n, d[2] / n]
    }

    fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
        (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2])
    }

    fn close(a: f32, b: f32, eps: f32) {
        assert!((a - b).abs() <= eps, "{a} !~ {b} (eps {eps})");
    }

    fn shot(
        cam: &mut Camera,
        pose: &[f32; 41],
        dt: f32,
        vel: [f32; 3],
        w: f32,
        h: f32,
        boost: bool,
    ) -> View {
        cam.update(dt, pose, vel, w, h, boost)
    }

    fn drag(cam: &mut Camera, dx: f32, dy: f32) {
        let start = pointer(420., 310.);
        cam.pointer_down(start);
        cam.pointer_move(pointer(start.x + dx, start.y + dy));
    }

    fn follow() -> Camera {
        let mut cam = Camera::default();
        cam.mode = Mode::Follow;
        cam
    }

    fn chase() -> Camera {
        let mut cam = Camera::default();
        cam.mode = Mode::Chase;
        cam
    }

    fn cabin() -> Camera {
        let mut cam = Camera::default();
        cam.mode = Mode::Cabin;
        cam
    }

    fn expect_chase_rest(result: View, pose: &[f32; 41], radius: f32, lift: f32) {
        let heading = pose[35].atan2(-pose[37]);
        let dx = heading.sin();
        let dz = -heading.cos();
        close(result.eye[0], pose[0] - radius * dx, 1e-5);
        close(result.eye[1], lift + radius * (3.45 / 7.1), 1e-5);
        close(result.eye[2], pose[2] - radius * dz, 1e-5);
        close(result.target[0], pose[0] + 4.1 * dx, 1e-5);
        close(result.target[1], lift + 0.14, 1e-5);
        close(result.target[2], pose[2] + 4.1 * dz, 1e-5);
    }

    #[test]
    fn four_camera_modes_in_required_order() {
        assert_eq!(
            [
                Mode::Follow.index(),
                Mode::Chase.index(),
                Mode::Cabin.index(),
                Mode::Hood.index(),
            ],
            [0, 1, 2, 3]
        );
        assert_eq!(Mode::from_index(0), Some(Mode::Follow));
        assert_eq!(Mode::from_index(1), Some(Mode::Chase));
        assert_eq!(Mode::from_index(2), Some(Mode::Cabin));
        assert_eq!(Mode::from_index(3), Some(Mode::Hood));
        assert_eq!(CAMERA_COUNT, 4);
    }

    #[test]
    fn local_basis_matches_canonical_rest_pose() {
        let pose = rest_pose();
        let origin = local_point(&pose, 0., 0., 0.);
        let right = local_point(&pose, 1., 0., 0.);
        let up = local_point(&pose, 0., 1., 0.);
        let forward = local_point(&pose, 0., 0., -1.);
        assert_eq!(origin, [0., 0., 0.]);
        close(right[0] - origin[0], 1., 1e-6);
        close(up[1] - origin[1], 1., 1e-6);
        close(forward[2] - origin[2], -1., 1e-6);
    }

    #[test]
    fn follow_span_defaults_and_clamps_through_shift() {
        let mut cam = follow();
        assert_eq!(cam.span, 70.);
        let mut scales = Vec::new();
        scales.push(cam.shift(10_f32.ln()).unwrap());
        assert_eq!(cam.span, 108.);
        scales.push(cam.shift(0.01_f32.ln()).unwrap());
        assert_eq!(cam.span, 42.);
        scales.push(cam.shift(0.).unwrap());
        assert_eq!(scales, vec![108., 42., 42.]);
    }

    #[test]
    fn follow_wheel_uses_shift() {
        let mut cam = follow();
        cam.wheel(200., 0, false, false);
        close(cam.span, 70. * 0.2_f32.exp(), 1e-5);
    }

    #[test]
    fn follow_stays_on_the_car_far_from_origin() {
        let mut cam = follow();
        cam.span = 108.;
        let pose = pose_of([240., 0., -180.], [0., 0., -1.], [0., 1., 0.]);
        let frame = shot(&mut cam, &pose, 1., VEL, 390., 844., false);
        assert!(frame.ortho_height < 180.);
        assert!((cam.focus[0] - 240.).hypot(cam.focus[2] + 180.) < 1.);
        assert!((240. - cam.focus[0]).abs() < frame.ortho_height * (390. / 844.) * 0.5);
        assert!((-180. - cam.focus[2]).abs() < frame.ortho_height * 0.5);
    }

    #[test]
    fn follow_portrait_is_taller_and_keeps_the_car_framed() {
        let mut landscape = follow();
        let mut portrait = follow();
        let pose = pose_of([12., 0., -8.], [0., 0., -1.], [0., 1., 0.]);
        let wide = shot(&mut landscape, &pose, 1., VEL, 1280., 720., false);
        let tall = shot(&mut portrait, &pose, 1., VEL, 390., 844., false);
        assert!(tall.ortho_height > wide.ortho_height);
        let mut fast = follow();
        let vel = [38., 0., -46.];
        let mut frame = wide;
        for _ in 0..45 {
            frame = shot(&mut fast, &pose, 1. / 60., vel, WIDTH, HEIGHT, false);
        }
        let half_w = frame.ortho_height * (WIDTH / HEIGHT) * 0.5;
        let half_h = frame.ortho_height * 0.5;
        assert!((pose[0] - fast.focus[0]).abs() < half_w);
        assert!((pose[2] - fast.focus[2]).abs() < half_h);
    }

    #[test]
    fn nitro_widens_follow_height_and_chase_fov() {
        let pose = rest_pose();
        let mut follow = follow();
        let mut chase = chase();
        let calm_follow = shot(&mut follow, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        let calm_chase = shot(&mut chase, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        for _ in 0..30 {
            shot(
                &mut follow,
                &pose,
                1. / 60.,
                [24., 0., 0.],
                WIDTH,
                HEIGHT,
                true,
            );
            shot(
                &mut chase,
                &pose,
                1. / 60.,
                [24., 0., 0.],
                WIDTH,
                HEIGHT,
                true,
            );
        }
        let boost_follow = shot(
            &mut follow,
            &pose,
            1. / 60.,
            [24., 0., 0.],
            WIDTH,
            HEIGHT,
            true,
        );
        let boost_chase = shot(
            &mut chase,
            &pose,
            1. / 60.,
            [24., 0., 0.],
            WIDTH,
            HEIGHT,
            true,
        );
        assert!(boost_follow.ortho_height > calm_follow.ortho_height);
        assert!(boost_chase.fov > calm_chase.fov);
    }

    #[test]
    fn chase_preserves_rest_framing_at_default_radius() {
        let mut cam = chase();
        let pose = pose_of([3., 1.2, -4.], [0.6, 0., -0.8], [0., 1., 0.]);
        let frame = shot(&mut cam, &pose, 1., VEL, WIDTH, HEIGHT, false);
        expect_chase_rest(frame, &pose, 7.1, 1.2);
        close(frame.fov, 61., 1e-5);
    }

    #[test]
    fn chase_primary_drag_orbits_and_clamps_elevation() {
        let mut cam = chase();
        let pose = pose_of([0., 0., 0.], [1., 0., 0.], [0., 1., 0.]);
        shot(&mut cam, &pose, 1., VEL, WIDTH, HEIGHT, false);
        cam.pointer_down(Pointer {
            mouse: false,
            ..pointer(420., 310.)
        });
        cam.pointer_move(Pointer {
            mouse: false,
            ..pointer(520., 310.)
        });
        let yawed = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        close(cam.orbit_yaw, -1., 1e-5);
        close(
            (yawed.eye[0] - pose[0]).hypot(yawed.eye[2] - pose[2]),
            7.1,
            1e-4,
        );
        assert!((yawed.eye[2] - (pose[2] + 7.1)).abs() > 1e-3);
        cam.pointer_move(Pointer {
            mouse: false,
            ..pointer(520., 900.)
        });
        assert_eq!(cam.orbit_elev, 1.22);
        cam.pointer_move(Pointer {
            mouse: false,
            ..pointer(520., -400.)
        });
        assert_eq!(cam.orbit_elev, 0.16);
    }

    #[test]
    fn chase_ignores_non_primary_pointers() {
        let mut cam = chase();
        cam.pointer_down(Pointer {
            primary: false,
            ..pointer(420., 310.)
        });
        assert!(!cam.dragging());
    }

    #[test]
    fn chase_eases_back_after_release_cancel_and_lost_capture() {
        for end in 0..3 {
            let mut cam = chase();
            let mut pose = rest_pose();
            shot(&mut cam, &pose, 1., VEL, WIDTH, HEIGHT, false);
            drag(&mut cam, 80., 40.);
            let released = pointer(500., 350.);
            match end {
                0 => cam.pointer_up(released),
                1 => cam.pointer_cancel(released),
                _ => cam.lost_pointer_capture(released),
            }
            assert!(cam.orbit_returning());
            for i in 0..30 {
                pose = pose_of(
                    [i as f32 * 0.4, 0., -i as f32 * 0.7],
                    [0., 0., -1.],
                    [0., 1., 0.],
                );
                shot(
                    &mut cam,
                    &pose,
                    1. / 60.,
                    [8., 0., -12.],
                    WIDTH,
                    HEIGHT,
                    false,
                );
            }
            let frame = shot(
                &mut cam,
                &pose,
                1. / 60.,
                [8., 0., -12.],
                WIDTH,
                HEIGHT,
                false,
            );
            assert_eq!(cam.orbit_yaw, 0.);
            expect_chase_rest(frame, &pose, 7.1, cam.lift);
        }
    }

    #[test]
    fn chase_wheel_zoom_clamps_radius_and_notifies() {
        let mut cam = chase();
        assert_eq!(cam.radius, 7.1);
        let mut scales = Vec::new();
        scales.push(cam.shift(4_f32.ln()).unwrap());
        assert_eq!(cam.radius, 11.);
        scales.push(cam.shift(0.01_f32.ln()).unwrap());
        assert_eq!(cam.radius, 4.2);
        cam.wheel(-100., 0, false, false);
        assert_eq!(cam.radius, 4.2);
        cam.wheel(100., 0, false, false);
        close(cam.radius, 4.2 * 0.1_f32.exp(), 1e-5);
        assert_eq!(scales[0], 11.);
        assert_eq!(scales[1], 4.2);
        let pose = rest_pose();
        let frame = shot(&mut cam, &pose, 1., VEL, WIDTH, HEIGHT, false);
        close(
            (frame.eye[0] - pose[0]).hypot(frame.eye[2] - pose[2]),
            cam.radius,
            1e-5,
        );
    }

    #[test]
    fn shift_does_nothing_outside_follow_and_chase() {
        let mut cam = Camera::default();
        cam.mode = Mode::Cabin;
        cam.span = 70.;
        cam.radius = 7.1;
        assert!(cam.shift(1.).is_none());
        assert_eq!(cam.span, 70.);
        assert_eq!(cam.radius, 7.1);
    }

    #[test]
    fn reset_look_clears_cabin_look_chase_orbit_and_capture() {
        let pose = rest_pose();
        let mut salon = cabin();
        let base = shot(&mut salon, &pose, 1., VEL, WIDTH, HEIGHT, false);
        drag(&mut salon, 60., -20.);
        shot(&mut salon, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        salon.reset_look();
        let restored = shot(&mut salon, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        assert_eq!(salon.look_yaw, 0.);
        assert_eq!(salon.look_pitch, 0.);
        assert!(!salon.has_pointer_capture(1));
        assert_eq!(restored.eye, base.eye);
        close(restored.target[0], base.target[0], 1e-6);
        close(restored.target[1], base.target[1], 1e-6);
        close(restored.target[2], base.target[2], 1e-6);

        let mut cam = chase();
        shot(&mut cam, &pose, 1., VEL, WIDTH, HEIGHT, false);
        drag(&mut cam, 70., 25.);
        cam.reset_look();
        assert_eq!(cam.orbit_yaw, 0.);
        assert!(!cam.dragging());
        expect_chase_rest(
            shot(&mut cam, &pose, 1., VEL, WIDTH, HEIGHT, false),
            &pose,
            7.1,
            0.,
        );
    }

    #[test]
    fn cockpit_mouse_look_keeps_the_seat_and_eases_back() {
        let mut cam = cabin();
        let pose = rest_pose();
        let base = shot(&mut cam, &pose, 1., VEL, WIDTH, HEIGHT, false);
        cam.pointer_down(Pointer {
            mouse: false,
            ..pointer(420., 310.)
        });
        assert!(!cam.dragging());
        drag(&mut cam, 90., -30.);
        let looked = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        assert_eq!(looked.eye, base.eye);
        assert_eq!(looked.fov, base.fov);
        assert!(dist(looked.target, base.target) > 0.05);
        cam.pointer_up(pointer(510., 280.));
        for _ in 0..30 {
            shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        }
        let settled = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        assert_eq!(settled.eye, base.eye);
        close(settled.target[0], base.target[0], 1e-6);
        close(settled.target[1], base.target[1], 1e-6);
        close(settled.target[2], base.target[2], 1e-6);
    }

    #[test]
    fn cockpit_look_ignores_touch_and_returns_on_release() {
        let pose = rest_pose();
        let mut cam = cabin();
        let base = shot(&mut cam, &pose, 1. / 60., VEL, 900., 600., false);
        drag(&mut cam, 140., -90.);
        cam.pointer_up(Pointer {
            buttons: 0,
            ..pointer(560., 220.)
        });
        let released = shot(&mut cam, &pose, 1. / 60., VEL, 900., 600., false);
        assert!(dist(released.target, base.target) > 0.2);
        let early = shot(&mut cam, &pose, 0.08, VEL, 900., 600., false);
        assert_eq!(early.eye, base.eye);
        let early_off = dist(early.target, base.target);
        assert!(early_off > 0.05);
        assert!(early_off < dist(released.target, base.target) - 0.02);
        let mid = shot(&mut cam, &pose, 0.12, VEL, 900., 600., false);
        let mid_off = dist(mid.target, base.target);
        assert!(mid_off < early_off - 0.01);
        assert!(mid_off > 0.02);
        shot(&mut cam, &pose, 0.2, VEL, 900., 600., false);
        let done = shot(&mut cam, &pose, 0.25, VEL, 900., 600., false);
        assert_eq!(done.eye, base.eye);
        close(done.target[0], base.target[0], 1e-6);
        close(done.target[1], base.target[1], 1e-6);
        close(done.target[2], base.target[2], 1e-6);
    }

    #[test]
    fn hood_camera_stays_ahead_of_the_body_and_widens_with_nitro() {
        let mut cam = Camera::default();
        cam.mode = Mode::Hood;
        let pose = pose_of([1., 0.4, 2.], [0., 0., -1.], [0., 1., 0.]);
        let calm = shot(&mut cam, &pose, 1., VEL, WIDTH, HEIGHT, false);
        let eye = local_point(&pose, 0., 0.77, -0.64);
        close(calm.eye[0], eye[0], 1e-5);
        close(calm.eye[1], eye[1], 1e-5);
        close(calm.eye[2], eye[2], 1e-5);
        close(calm.fov, 76., 1e-5);
        for _ in 0..24 {
            shot(
                &mut cam,
                &pose,
                1. / 60.,
                [20., 0., 0.],
                WIDTH,
                HEIGHT,
                true,
            );
        }
        assert!(
            shot(
                &mut cam,
                &pose,
                1. / 60.,
                [20., 0., 0.],
                WIDTH,
                HEIGHT,
                true
            )
            .fov > 76.
        );
        assert!(look_dir(calm)[2] < 0.);
    }

    #[test]
    fn cycling_skips_a_missing_seat() {
        assert_eq!([0, 1, 2, 3].map(|m| next_camera(m, true)), [1, 2, 3, 0]);
        assert_eq!(next_camera(1, false), 3);
        for m in [-1, 4, 5] {
            assert!(!available(m, true));
        }
    }

    #[test]
    fn after_a_full_orbit_the_camera_returns_behind_the_turning_car() {
        let mut cam = chase();
        let mut control = chase();
        cam.set_scale(5.5);
        control.set_scale(5.5);
        shot(&mut cam, &rest_pose(), 1. / 60., VEL, WIDTH, HEIGHT, false);
        shot(
            &mut control,
            &rest_pose(),
            1. / 60.,
            VEL,
            WIDTH,
            HEIGHT,
            false,
        );
        drag(&mut cam, 790., 30.);
        cam.pointer_up(Pointer {
            buttons: 0,
            ..pointer(1210., 340.)
        });
        let mut actual = View {
            eye: [0.; 3],
            target: [0.; 3],
            fov: 0.,
            ortho_height: 0.,
        };
        let mut expected = actual;
        for i in 1..=60 {
            let yaw = i as f32 * PI / 120.;
            let pose = pose_of(
                [i as f32 / 4., 0., -i as f32 / 5.],
                [yaw.sin(), 0., -yaw.cos()],
                [0., 1., 0.],
            );
            actual = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
            expected = shot(&mut control, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
            if i == 1 {
                assert!(dist(actual.eye, expected.eye) > 3.);
            }
        }
        assert_eq!(actual, expected);
        assert_eq!(cam.radius, 5.5);
    }

    #[test]
    fn driver_offsets_stay_bounded_and_preserve_the_horizon() {
        assert_eq!(
            ADJUSTMENTS.map(|a| (a.key, a.min, a.max, a.value)),
            [
                ("depth", -8, 24, 8),
                ("height", -4, 12, 4),
                ("fov", -36, 12, -12),
            ]
        );
        for spec in ADJUSTMENTS {
            assert_eq!(spec.value, (spec.min + spec.max) / 2);
        }
        assert_eq!(
            driver_settings(Some(DriverRaw {
                depth: Some(999.),
                height: Some(-9.),
                fov: Some(f32::NAN),
            })),
            DriverSettings {
                depth: 24,
                height: -4,
                fov: -12
            }
        );
        assert_eq!(
            driver_settings(Some(DriverRaw {
                depth: Some(-999.),
                height: Some(999.),
                fov: Some(-999.),
            })),
            DriverSettings {
                depth: -8,
                height: 12,
                fov: -36
            }
        );
        assert_eq!(driver_settings(None), DriverSettings::default());
        assert_eq!(
            driver_settings(Some(DriverRaw {
                depth: Some(0.),
                height: Some(0.),
                fov: Some(0.),
            })),
            DriverSettings {
                depth: 0,
                height: 0,
                fov: 0
            }
        );

        let mut pose = [0.; 41];
        pose[6] = 1.;
        pose[39] = 1.;
        pose[37] = -1.;
        let mut cam = cabin();
        let d = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        cam.driver = driver_settings(Some(DriverRaw {
            depth: Some(0.),
            height: Some(0.),
            fov: Some(0.),
        }));
        let a = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        cam.driver = driver_settings(Some(DriverRaw {
            depth: Some(7.),
            height: Some(3.),
            fov: Some(9.),
        }));
        let b = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        cam.driver = driver_settings(Some(DriverRaw {
            depth: Some(24.),
            height: Some(12.),
            fov: Some(-36.),
        }));
        let close_shot = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        close(close_shot.eye[2] - d.eye[2], -0.16, 1e-4);
        assert!(close_shot.eye[1] > d.eye[1]);
        close(close_shot.eye[1] - d.eye[1], 0.08, 1e-4);
        close(close_shot.fov, 34., 1e-3);
        cam.driver = driver_settings(None);
        let reset = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        close(a.eye[1] - d.eye[1], -0.04, 1e-4);
        close(a.eye[2] - d.eye[2], 0.08, 1e-4);
        assert!(d.eye[2] < a.eye[2]);
        close(b.eye[1] - a.eye[1], 0.03, 1e-4);
        close(b.eye[2] - a.eye[2], -0.07, 1e-4);
        close(b.target[1] - a.target[1], 0.03, 1e-4);
        assert_eq!(reset.eye, d.eye);
        close(reset.fov, d.fov, 1e-4);
        close(d.fov, 58., 1e-3);
        close(a.fov, 70., 1e-3);
        close(b.fov, 79., 1e-3);
        cam.headroom = Some(4.);
        cam.driver = driver_settings(Some(DriverRaw {
            depth: Some(8.),
            height: Some(12.),
            fov: Some(-12.),
        }));
        let scaled = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
        close(scaled.eye[1] - d.eye[1], 0.04, 1e-4);
        for aspect in [0.45, 1., 1.33, 1.77, 2.4] {
            assert!(driver_fov(aspect, 0., 0.) > driver_fov(aspect, -12., 0.));
            assert!(driver_fov(aspect, -12., 0.) > driver_fov(aspect, -36., 0.));
            assert!(driver_fov(aspect, 12., 1.) < 103.);
        }
    }

    fn horizontal_fov(vfov: f32, aspect: f32) -> f32 {
        2. * ((vfov * PI / 360.).tan() * aspect).atan() * 180. / PI
    }

    #[test]
    fn cockpit_fov_keeps_horizontal_cap_and_boost() {
        let landscape = 16. / 9.;
        let portrait = 9. / 16.;
        let mut pose = [0.; 41];
        pose[6] = 1.;
        pose[39] = 1.;
        pose[37] = -1.;
        close(driver_fov(landscape, -12., 0.), 58., 1e-3);
        assert!((horizontal_fov(driver_fov(landscape, -12., 0.), landscape) - 89.).abs() < 1.);
        close(driver_fov(1.55, -12., 0.), 58., 1e-3);
        assert!(driver_fov(1.33, -12., 0.) > 58.);
        close(driver_fov(portrait, -12., 0.), 75., 1e-3);
        close(driver_fov(0.45, -12., 0.), 75., 1e-3);
        close(driver_fov(landscape, -12., 1.), 61., 1e-3);
        close(driver_fov(portrait, -12., 1.), 78., 1e-3);
        close(driver_fov(landscape, 0., 0.), 70., 1e-3);

        let seats = [(8, 4), (0, 0), (24, 12), (-8, -4)];
        for (depth, height) in seats {
            let mut cam = cabin();
            cam.driver = driver_settings(Some(DriverRaw {
                depth: Some(depth as f32),
                height: Some(height as f32),
                fov: Some(-12.),
            }));
            let land = shot(&mut cam, &pose, 1. / 60., VEL, WIDTH, HEIGHT, false);
            let drop = land.eye[1] - land.target[1];
            let distance = land.eye[2] - land.target[2];
            let horizon = 0.5 - drop / (2. * distance * (land.fov * PI / 360.).tan());
            assert!(horizon > 0.42, "horizon {horizon}");
            assert!(horizon < 0.48, "horizon {horizon}");
            close(land.fov, 58., 1e-3);
            let port = shot(&mut cam, &pose, 1. / 60., VEL, 720., 1280., false);
            close(port.fov, 75., 1e-3);
            cam.snap = true;
            let boost = shot(
                &mut cam,
                &pose,
                1. / 60.,
                [0., 0., -12.],
                WIDTH,
                HEIGHT,
                true,
            );
            close(boost.fov, 61., 1e-3);
        }
    }

    #[test]
    fn burst_widens_driving_cameras_and_holds_on_zero_dt() {
        let mut poses = [0.; 41];
        poses[37] = -1.;
        poses[39] = 1.;
        for mode in [Mode::Follow, Mode::Chase, Mode::Cabin, Mode::Hood] {
            let mut cam = Camera::default();
            cam.mode = mode;
            let sample = |cam: &mut Camera, boost: bool, dt: f32| {
                let view = cam.update(dt, &poses, [0., 0., -32.], WIDTH, HEIGHT, boost);
                if view.ortho_height > 0. {
                    view.ortho_height
                } else {
                    view.fov
                }
            };
            let base = sample(&mut cam, false, 1. / 60.);
            let start = sample(&mut cam, true, 1. / 60.);
            for _ in 0..60 {
                sample(&mut cam, true, 1. / 60.);
            }
            let peak = sample(&mut cam, true, 1. / 60.);
            assert!(start > base);
            assert!(peak > start);
            assert_eq!(sample(&mut cam, false, 0.), peak);
            assert!(sample(&mut cam, false, 1. / 60.) > base);
        }
    }

    #[test]
    fn default_camera_starts_in_follow() {
        let cam = Camera::default();
        assert_eq!(cam.mode, Mode::Follow);
        assert!(cam.snap);
        assert_eq!(cam.span, 70.);
        assert_eq!(cam.radius, 7.1);
        assert_eq!(cam.seat, DEFAULT_SEAT);
        assert_eq!(cam.headroom, None);
        assert_eq!(cam.driver, DriverSettings::default());
    }
}

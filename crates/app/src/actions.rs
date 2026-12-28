//! Standalone input action router for the app host.
//!
//! Hosts feed physical events from any platform. Games sample named holds,
//! analog movement, driving axes, pointer gestures, and back targets. The
//! module uses only the standard library: no OS, GPU, or crate dependencies.
//!
//! Gameplay input is accepted while the router is focused and not paused.
//! Keyboard sources are also gated while a text field or IME composition owns
//! the keyboard. Focus loss and lifecycle pause clear holds, axes, pointers,
//! and queued events so a later resume cannot revive a stuck control.
//!
//! # Sampling
//!
//! 1. Bind sources with [`Router::bind_hold`], [`Router::bind_steer`],
//!    [`Router::bind_throttle`], [`Router::bind_brake`], or [`Router::bind_stick`].
//! 2. Deliver [`Router::digital`], [`Router::axis`], [`Router::stick`], and
//!    pointer methods as the host receives them.
//! 3. Read [`Router::held`], [`Router::value`], [`Router::stick_xy`],
//!    [`Router::steer`], [`Router::throttle`], [`Router::brake`], and
//!    [`Router::take_gesture_delta`].
//! 4. Drain [`Router::drain`] for press, release, pointer, and clear events.
//!    [`Router::dispatch_back`] reports the top back target without popping it.
//!
//! Hold state is the union of every bound source. Releasing one source leaves
//! the action held while another source still contributes. Event and hold
//! lists use registration order, never hash iteration. Source, pointer, event,
//! action, and back-target counts are capped by the `MAX_*` constants.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Maximum distinct sources that may contribute at once.
pub const MAX_SOURCES: usize = 64;
/// Maximum simultaneous captured pointers.
pub const MAX_POINTERS: usize = 16;
/// Maximum queued events retained for [`Router::drain`].
pub const MAX_EVENTS: usize = 128;
/// Maximum named hold actions.
pub const MAX_ACTIONS: usize = 64;
/// Maximum LIFO back-dispatch targets.
pub const MAX_BACK: usize = 16;
/// Default radial stick and signed-axis deadzone in `0.0..1.0`.
pub const DEFAULT_DEADZONE: f32 = 0.15;
/// Analog magnitude at or above this value counts as a digital hold.
pub const HOLD_THRESHOLD: f32 = 0.5;

/// Identifies one physical or virtual control.
///
/// Ordering is kind, then identity, and is used only for stable merges.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// Keyboard or host key code, for example `"KeyA"` or `"ArrowLeft"`.
    Key(String),
    /// Gamepad or other button. `device` is the pad index.
    Button { device: u8, index: u8 },
    /// One-dimensional axis. Signed sticks use this for a single channel.
    Axis { device: u8, index: u8 },
    /// Captured pointer or contact identifier.
    Pointer(u64),
    /// On-screen or scripted control name.
    Virtual(String),
}

impl Source {
    fn is_keyboard(&self) -> bool {
        matches!(self, Self::Key(_))
    }
}

/// Role a source plays after it is bound.
#[derive(Clone, Debug, PartialEq)]
enum Role {
    Hold(String),
    Steer(f32),
    Throttle,
    Brake,
    Stick,
}

/// Event emitted in arrival order for the current session.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Named action became held. Later sources joining do not repeat this.
    Pressed { action: String },
    /// Named action lost its last contributing source.
    Released { action: String },
    /// Pointer was captured.
    PointerDown { id: u64 },
    /// Pointer ended with a release. `inside` is false after a drag-out.
    PointerUp { id: u64, inside: bool },
    /// Pointer was cancelled. Other pointers keep their capture.
    PointerCancel { id: u64 },
    /// Focus loss or lifecycle pause cleared live input.
    Cleared,
}

#[derive(Clone, Debug)]
struct Pointer {
    x: f32,
    y: f32,
    inside: bool,
    action: Option<String>,
    dx: f32,
    dy: f32,
}

/// Host-neutral action router.
///
/// Create with [`Router::new`] or [`Router::with_deadzone`]. Bind before play,
/// then feed host events. Query methods never mutate hold state except
/// [`Router::take_gesture_delta`] and [`Router::drain`].
#[derive(Clone, Debug)]
pub struct Router {
    deadzone: f32,
    focused: bool,
    paused: bool,
    text_capture: bool,
    ime: bool,
    binds: BTreeMap<Source, Vec<Role>>,
    action_order: Vec<String>,
    digital: BTreeSet<Source>,
    axes: BTreeMap<Source, f32>,
    sticks: BTreeMap<Source, [f32; 2]>,
    pointers: BTreeMap<u64, Pointer>,
    pointer_order: Vec<u64>,
    held: BTreeSet<String>,
    pressed: BTreeSet<String>,
    back: Vec<String>,
    events: VecDeque<Event>,
}

impl Default for Router {
    fn default() -> Self {
        Self::new()
    }
}

impl Router {
    /// Router with [`DEFAULT_DEADZONE`], focused, and not paused.
    pub fn new() -> Self {
        Self::with_deadzone(DEFAULT_DEADZONE)
    }

    /// Router with a custom deadzone. Values outside `0.0..1.0` use the default.
    pub fn with_deadzone(deadzone: f32) -> Self {
        let deadzone = if deadzone.is_finite() && (0.0..1.0).contains(&deadzone) {
            deadzone
        } else {
            DEFAULT_DEADZONE
        };
        Self {
            deadzone,
            focused: true,
            paused: false,
            text_capture: false,
            ime: false,
            binds: BTreeMap::new(),
            action_order: Vec::new(),
            digital: BTreeSet::new(),
            axes: BTreeMap::new(),
            sticks: BTreeMap::new(),
            pointers: BTreeMap::new(),
            pointer_order: Vec::new(),
            held: BTreeSet::new(),
            pressed: BTreeSet::new(),
            back: Vec::new(),
            events: VecDeque::new(),
        }
    }

    /// Bind `source` so a digital press or analog hold drives `action`.
    ///
    /// Returns `false` when the name is empty or a capacity limit is reached.
    /// Rebinding the same pair is a no-op success.
    pub fn bind_hold(&mut self, source: Source, action: &str) -> bool {
        self.bind(source, Role::Hold(action.to_owned()), Some(action))
    }

    /// Bind `source` as a steering contribution scaled by `scale`.
    ///
    /// Digital sources use `scale` while held, typically `-1.0` or `1.0`.
    /// Analog sources multiply the deadzoned axis by `scale`.
    pub fn bind_steer(&mut self, source: Source, scale: f32) -> bool {
        if !scale.is_finite() {
            return false;
        }
        self.bind(source, Role::Steer(scale), None)
    }

    /// Bind `source` as a throttle contribution in `0.0..=1.0`.
    pub fn bind_throttle(&mut self, source: Source) -> bool {
        self.bind(source, Role::Throttle, None)
    }

    /// Bind `source` as a brake contribution in `0.0..=1.0`.
    pub fn bind_brake(&mut self, source: Source) -> bool {
        self.bind(source, Role::Brake, None)
    }

    /// Bind `source` as a two-axis stick. Feed it with [`Router::stick`].
    pub fn bind_stick(&mut self, source: Source) -> bool {
        self.bind(source, Role::Stick, None)
    }

    /// Press or release a digital source.
    ///
    /// Returns `false` when the event is ignored because the router is
    /// unfocused or paused, a key press arrives during text or IME capture, or
    /// the live source cap is full. Releases still apply during text capture so
    /// a key cannot stick after the field takes focus.
    pub fn digital(&mut self, source: Source, down: bool) -> bool {
        if !self.accepts_gameplay() {
            return false;
        }
        if down && source.is_keyboard() && self.captures_text() {
            return false;
        }
        if down {
            if !self.digital.contains(&source) && self.live_source_count() >= MAX_SOURCES {
                return false;
            }
            self.digital.insert(source);
        } else {
            self.digital.remove(&source);
        }
        self.recompute();
        true
    }

    /// Apply one complete frame of bound keys, buttons and virtual switches.
    /// An alias handoff never creates a false release or press. Steady holds
    /// reuse the registered keys and require no allocation.
    pub fn sample_buttons(&mut self, mut pressed: impl FnMut(&Source) -> bool) {
        if !self.accepts_gameplay() {
            return;
        }
        let capture = self.captures_text();
        let mut changed = false;
        let mut additions = [None; MAX_SOURCES];
        let mut n = 0;
        for source in self.binds.keys() {
            if !matches!(
                source,
                Source::Key(_) | Source::Button { .. } | Source::Virtual(_)
            ) {
                continue;
            }
            if (!capture || !source.is_keyboard()) && pressed(source) {
                if !self.digital.contains(source) {
                    additions[n] = Some(source);
                    n += 1;
                }
            } else {
                changed |= self.digital.remove(source);
            }
        }
        // Retire released sources before enforcing capacity on new presses.
        if n != 0 {
            let mut count = self.live_source_count();
            for source in additions[..n].iter().flatten().copied() {
                if !self.axes.contains_key(source) && !self.sticks.contains_key(source) {
                    if count >= MAX_SOURCES {
                        continue;
                    }
                    count += 1;
                }
                self.digital.insert(source.clone());
                changed = true;
            }
        }
        if changed {
            self.recompute();
        }
    }

    /// Set a one-dimensional analog value for `source`.
    ///
    /// Non-finite values become `0.0`. Values are stored even at rest so the
    /// next sample can drop a hold. Keyboard gating does not apply.
    pub fn axis(&mut self, source: Source, value: f32) -> bool {
        if !self.accepts_gameplay() {
            return false;
        }
        if !self.axes.contains_key(&source)
            && !self.digital.contains(&source)
            && !self.sticks.contains_key(&source)
            && self.live_source_count() >= MAX_SOURCES
        {
            return false;
        }
        let value = if value.is_finite() {
            value.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        self.axes.insert(source, value);
        self.recompute();
        true
    }

    /// Set a two-axis stick sample for `source`.
    ///
    /// The pair is clamped to the unit disk, then a radial deadzone is applied.
    /// A non-finite component zeros the whole sample.
    pub fn stick(&mut self, source: Source, x: f32, y: f32) -> bool {
        if !self.accepts_gameplay() {
            return false;
        }
        if !self.sticks.contains_key(&source)
            && !self.digital.contains(&source)
            && !self.axes.contains_key(&source)
            && self.live_source_count() >= MAX_SOURCES
        {
            return false;
        }
        let sample = if x.is_finite() && y.is_finite() {
            deadzone_stick(x, y, self.deadzone)
        } else {
            [0.0, 0.0]
        };
        self.sticks.insert(source, sample);
        self.recompute();
        true
    }

    /// Capture `id` at `(x, y)`. `action` names a virtual hold, if any.
    ///
    /// A second down for a live id is ignored. Extra pointers past
    /// [`MAX_POINTERS`] are ignored. Gameplay gating applies.
    pub fn pointer_down(&mut self, id: u64, x: f32, y: f32, action: Option<&str>) -> bool {
        if !self.accepts_gameplay() {
            return false;
        }
        if self.pointers.contains_key(&id) || self.pointers.len() >= MAX_POINTERS {
            return false;
        }
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        let action = action.filter(|name| !name.is_empty()).map(str::to_owned);
        if let Some(name) = action.as_deref() {
            if !self.ensure_action(name) {
                return false;
            }
        }
        self.pointers.insert(
            id,
            Pointer {
                x,
                y,
                inside: true,
                action: action.clone(),
                dx: 0.0,
                dy: 0.0,
            },
        );
        self.pointer_order.push(id);
        if let Some(name) = action {
            self.digital.insert(Source::Virtual(name));
        }
        self.push_event(Event::PointerDown { id });
        self.recompute();
        true
    }

    /// Move a captured pointer. Motion continues after the contact leaves.
    ///
    /// `inside` records whether the contact is still over the original target.
    /// Delta accumulates until [`Router::take_gesture_delta`].
    pub fn pointer_move(&mut self, id: u64, x: f32, y: f32, inside: bool) -> bool {
        if !self.accepts_gameplay() {
            return false;
        }
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        let Some(pointer) = self.pointers.get_mut(&id) else {
            return false;
        };
        // A secondary contact must not inject an old drag when promoted.
        if self.pointer_order.first() == Some(&id) {
            let dx = pointer.dx + (x - pointer.x);
            let dy = pointer.dy + (y - pointer.y);
            if !dx.is_finite() || !dy.is_finite() {
                return false;
            }
            pointer.dx = dx;
            pointer.dy = dy;
        }
        pointer.x = x;
        pointer.y = y;
        pointer.inside = inside;
        true
    }

    /// Release `id`. The hold ends even when `inside` is false.
    ///
    /// A release outside still ends capture. It does not keep the action held.
    /// Unknown ids are ignored.
    pub fn pointer_up(&mut self, id: u64, inside: bool) -> bool {
        self.end_pointer(id, false, inside)
    }

    /// Cancel `id` only. Other captured pointers keep their holds.
    pub fn pointer_cancel(&mut self, id: u64) -> bool {
        self.end_pointer(id, true, false)
    }

    /// True when `id` is currently captured.
    pub fn pointer_captured(&self, id: u64) -> bool {
        self.pointers.contains_key(&id)
    }

    /// Number of captured pointers.
    pub fn pointer_count(&self) -> usize {
        self.pointers.len()
    }

    /// Last reported inside flag for a captured pointer.
    pub fn pointer_inside(&self, id: u64) -> Option<bool> {
        self.pointers.get(&id).map(|pointer| pointer.inside)
    }

    /// Route keyboard gameplay only when this is false.
    ///
    /// Enabling capture clears current keyboard holds so a key cannot stick
    /// inside a text field. Pointers, pads, and sticks stay live.
    pub fn set_text_capture(&mut self, capture: bool) {
        if capture == self.text_capture {
            return;
        }
        self.text_capture = capture;
        if capture {
            self.release_keyboard();
        }
    }

    /// IME composition uses the same keyboard gate as [`Router::set_text_capture`].
    pub fn set_ime(&mut self, composing: bool) {
        if composing == self.ime {
            return;
        }
        self.ime = composing;
        if composing {
            self.release_keyboard();
        }
    }

    /// True while a text field or IME composition owns the keyboard.
    pub fn captures_text(&self) -> bool {
        self.text_capture || self.ime
    }

    /// Window or view focus change.
    ///
    /// Losing focus clears live input. Gaining focus does not restore holds.
    pub fn focus_changed(&mut self, focused: bool) {
        if focused == self.focused {
            if !focused {
                self.clear_live();
            }
            return;
        }
        self.focused = focused;
        if !focused {
            self.clear_live();
        }
    }

    /// True while the host reports focus.
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Lifecycle pause. Clears live input and ignores later gameplay until
    /// [`Router::resume`]. Back targets are kept so a pause menu can still pop.
    pub fn pause(&mut self) {
        if self.paused {
            self.clear_live();
            return;
        }
        self.paused = true;
        self.clear_live();
    }

    /// Leave lifecycle pause. Holds stay cleared until sources press again.
    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// True while lifecycle pause is active.
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Push a back-dispatch target. Later pushes sit above earlier ones.
    ///
    /// Returns `false` for an empty name, a duplicate top, or a full stack.
    pub fn push_back(&mut self, target: &str) -> bool {
        if target.is_empty() || self.back.len() >= MAX_BACK {
            return false;
        }
        if self.back.last().map(String::as_str) == Some(target) {
            return false;
        }
        self.back.push(target.to_owned());
        true
    }

    /// Remove `target` if it is the current top. Returns whether it was popped.
    pub fn pop_back(&mut self, target: &str) -> bool {
        if self.back.last().map(String::as_str) == Some(target) {
            self.back.pop();
            true
        } else {
            false
        }
    }

    /// Current back target, if any.
    pub fn back_target(&self) -> Option<&str> {
        self.back.last().map(String::as_str)
    }

    /// Deliver a back press to the top target.
    ///
    /// Returns `None` when unfocused or the stack is empty. The target stays
    /// until the consumer calls [`Router::pop_back`]. Pause does not block back.
    pub fn dispatch_back(&mut self) -> Option<String> {
        if !self.focused {
            return None;
        }
        self.back.last().cloned()
    }

    /// True while any bound source holds `action`.
    pub fn held(&self, action: &str) -> bool {
        self.held.contains(action)
    }

    /// Analog hold strength in `0.0..=1.0` for `action`.
    ///
    /// Digital holds report `1.0`. Analog holds report the strongest source.
    pub fn value(&self, action: &str) -> f32 {
        self.raw_value(action)
    }

    /// True if `action` became held since the last [`Router::end_frame`].
    pub fn pressed(&self, action: &str) -> bool {
        self.pressed.contains(action)
    }

    /// Held action names in registration order.
    pub fn held_actions(&self) -> Vec<&str> {
        self.action_order
            .iter()
            .filter(|name| self.held.contains(*name))
            .map(String::as_str)
            .collect()
    }

    /// Combined movement stick. The live stick with the largest magnitude wins.
    /// Ties keep the earlier [`Source`] order.
    pub fn stick_xy(&self) -> [f32; 2] {
        if !self.accepts_gameplay() {
            return [0.0, 0.0];
        }
        let mut best = [0.0, 0.0];
        let mut best_mag = 0.0;
        for (source, roles) in &self.binds {
            if !roles.iter().any(|role| matches!(role, Role::Stick)) {
                continue;
            }
            let sample = self.sticks.get(source).copied().unwrap_or([0.0, 0.0]);
            let mag = (sample[0] * sample[0] + sample[1] * sample[1]).sqrt();
            if mag > best_mag {
                best = sample;
                best_mag = mag;
            }
        }
        best
    }

    /// Steering in `-1.0..=1.0`. Contributions sum, then clamp.
    pub fn steer(&self) -> f32 {
        self.drive_sum(
            |role| matches!(role, Role::Steer(_)),
            |source, role| {
                let Role::Steer(scale) = role else {
                    return 0.0;
                };
                self.source_axis_or_digital(source) * *scale
            },
        )
        .clamp(-1.0, 1.0)
    }

    /// Throttle in `0.0..=1.0`. The strongest contribution wins.
    pub fn throttle(&self) -> f32 {
        self.drive_max(Role::Throttle)
    }

    /// Brake in `0.0..=1.0`. The strongest contribution wins.
    pub fn brake(&self) -> f32 {
        self.drive_max(Role::Brake)
    }

    /// Consume gesture delta from the oldest live pointer.
    ///
    /// Returns `[0.0, 0.0]` when no pointer is captured. A promoted pointer starts at its current location.
    pub fn take_gesture_delta(&mut self) -> [f32; 2] {
        let Some(id) = self.pointer_order.first().copied() else {
            return [0.0, 0.0];
        };
        let Some(pointer) = self.pointers.get_mut(&id) else {
            return [0.0, 0.0];
        };
        let delta = [pointer.dx, pointer.dy];
        pointer.dx = 0.0;
        pointer.dy = 0.0;
        delta
    }

    /// Drain queued events in arrival order, oldest first.
    pub fn drain(&mut self) -> Vec<Event> {
        self.events.drain(..).collect()
    }

    /// Clear press edges after the game has sampled them.
    pub fn end_frame(&mut self) {
        self.pressed.clear();
    }

    fn bind(&mut self, source: Source, role: Role, action: Option<&str>) -> bool {
        if let Some(action) = action {
            if !self.ensure_action(action) {
                return false;
            }
        }
        if !self.binds.contains_key(&source) && self.binds.len() >= MAX_SOURCES {
            return false;
        }
        let roles = self.binds.entry(source).or_default();
        if roles.iter().any(|existing| existing == &role) {
            return true;
        }
        roles.push(role);
        true
    }

    fn ensure_action(&mut self, action: &str) -> bool {
        if action.is_empty() || action.len() > 128 {
            return false;
        }
        if self.action_order.iter().any(|name| name == action) {
            return true;
        }
        if self.action_order.len() >= MAX_ACTIONS {
            return false;
        }
        self.action_order.push(action.to_owned());
        true
    }

    fn accepts_gameplay(&self) -> bool {
        self.focused && !self.paused
    }

    fn live_source_count(&self) -> usize {
        self.digital.len()
            + self
                .axes
                .keys()
                .filter(|s| !self.digital.contains(*s))
                .count()
            + self
                .sticks
                .keys()
                .filter(|s| !self.digital.contains(*s) && !self.axes.contains_key(*s))
                .count()
    }

    fn source_hold_value(&self, source: &Source) -> f32 {
        if self.digital.contains(source) {
            return 1.0;
        }
        if let Some(value) = self.axes.get(source) {
            let mag = deadzone_axis(*value, self.deadzone).abs();
            return if mag >= HOLD_THRESHOLD { mag } else { 0.0 };
        }
        0.0
    }

    fn source_axis_or_digital(&self, source: &Source) -> f32 {
        if let Some(value) = self.axes.get(source) {
            return deadzone_axis(*value, self.deadzone);
        }
        if let Some(sample) = self.sticks.get(source) {
            return sample[0];
        }
        if self.digital.contains(source) {
            1.0
        } else {
            0.0
        }
    }

    fn source_unit(&self, source: &Source) -> f32 {
        if self.digital.contains(source) {
            return 1.0;
        }
        if let Some(value) = self.axes.get(source) {
            return deadzone_axis(*value, self.deadzone).max(0.0);
        }
        0.0
    }

    fn drive_sum(
        &self,
        pred: impl Fn(&Role) -> bool,
        contrib: impl Fn(&Source, &Role) -> f32,
    ) -> f32 {
        if !self.accepts_gameplay() {
            return 0.0;
        }
        let mut sum = 0.0;
        for (source, roles) in &self.binds {
            for role in roles {
                if pred(role) {
                    sum += contrib(source, role);
                }
            }
        }
        sum
    }

    fn drive_max(&self, want: Role) -> f32 {
        if !self.accepts_gameplay() {
            return 0.0;
        }
        let mut best: f32 = 0.0;
        for (source, roles) in &self.binds {
            if roles.iter().any(|role| role == &want) {
                best = best.max(self.source_unit(source));
            }
        }
        best
    }

    fn end_pointer(&mut self, id: u64, cancel: bool, inside: bool) -> bool {
        let Some(pointer) = self.pointers.remove(&id) else {
            return false;
        };
        self.pointer_order.retain(|live| *live != id);
        if let Some(name) = pointer.action {
            let still = self
                .pointers
                .values()
                .any(|other| other.action.as_deref() == Some(name.as_str()));
            if !still {
                self.digital.remove(&Source::Virtual(name));
            }
        }
        if cancel {
            self.push_event(Event::PointerCancel { id });
        } else {
            self.push_event(Event::PointerUp { id, inside });
        }
        self.recompute();
        true
    }

    fn release_keyboard(&mut self) {
        self.digital.retain(|source| !source.is_keyboard());
        self.recompute();
    }

    fn clear_live(&mut self) {
        let had_live = !self.digital.is_empty()
            || !self.axes.is_empty()
            || !self.sticks.is_empty()
            || !self.pointers.is_empty()
            || !self.held.is_empty();
        self.digital.clear();
        self.axes.clear();
        self.sticks.clear();
        self.pointers.clear();
        self.pointer_order.clear();
        self.pressed.clear();
        self.held.clear();
        self.events.clear();
        if had_live {
            self.push_event(Event::Cleared);
        }
        self.recompute();
    }

    fn recompute(&mut self) {
        let mut next = BTreeSet::new();
        for action in &self.action_order {
            if self.raw_value(action) > 0.0 {
                next.insert(action.clone());
            }
        }
        for index in 0..self.action_order.len() {
            let action = &self.action_order[index];
            let was = self.held.contains(action);
            let now = next.contains(action);
            if !was && now {
                self.pressed.insert(action.clone());
                self.push_event(Event::Pressed {
                    action: action.clone(),
                });
            } else if was && !now {
                self.push_event(Event::Released {
                    action: action.clone(),
                });
            }
        }
        self.held = next;
    }

    fn raw_value(&self, action: &str) -> f32 {
        if !self.accepts_gameplay() {
            return 0.0;
        }
        let mut best: f32 = 0.0;
        for (source, roles) in &self.binds {
            if !roles
                .iter()
                .any(|role| matches!(role, Role::Hold(name) if name == action))
            {
                continue;
            }
            best = best.max(self.source_hold_value(source));
        }
        for pointer in self.pointers.values() {
            if pointer.action.as_deref() == Some(action) {
                best = best.max(1.0);
            }
        }
        best
    }

    fn push_event(&mut self, event: Event) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

fn deadzone_axis(value: f32, deadzone: f32) -> f32 {
    let value = finite_or_zero(value).clamp(-1.0, 1.0);
    let mag = value.abs();
    if mag <= deadzone {
        0.0
    } else {
        value.signum() * ((mag - deadzone) / (1.0 - deadzone)).min(1.0)
    }
}

fn deadzone_stick(x: f32, y: f32, deadzone: f32) -> [f32; 2] {
    let mut x = finite_or_zero(x);
    let mut y = finite_or_zero(y);
    let mag = (x * x + y * y).sqrt();
    if mag > 1.0 {
        x /= mag;
        y /= mag;
    }
    let mag = (x * x + y * y).sqrt();
    if mag <= deadzone || mag == 0.0 {
        [0.0, 0.0]
    } else {
        let scaled = ((mag - deadzone) / (1.0 - deadzone)).min(1.0);
        [x / mag * scaled, y / mag * scaled]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: &str) -> Source {
        Source::Key(code.into())
    }

    fn almost(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-5, "{a} != {b}");
    }

    #[test]
    fn simultaneous_sources_keep_a_hold_until_the_last_release() {
        let mut router = Router::new();
        assert!(router.bind_hold(key("KeyA"), "left"));
        assert!(router.bind_hold(
            Source::Button {
                device: 0,
                index: 14
            },
            "left"
        ));
        assert!(router.digital(key("KeyA"), true));
        assert!(router.digital(
            Source::Button {
                device: 0,
                index: 14
            },
            true
        ));
        assert!(router.held("left"));
        assert!(router.digital(key("KeyA"), false));
        assert!(router.held("left"));
        almost(router.value("left"), 1.0);
        assert!(router.digital(
            Source::Button {
                device: 0,
                index: 14
            },
            false
        ));
        assert!(!router.held("left"));
    }

    #[test]
    fn analog_stick_applies_deadzone_and_unit_clamp() {
        let mut router = Router::with_deadzone(0.2);
        let stick = Source::Virtual("move".into());
        assert!(router.bind_stick(stick.clone()));
        assert!(router.stick(stick.clone(), 0.1, 0.0));
        assert_eq!(router.stick_xy(), [0.0, 0.0]);
        assert!(router.stick(stick.clone(), 0.6, 0.0));
        let sample = router.stick_xy();
        assert!(sample[0] > 0.4 && sample[0] < 0.6);
        almost(sample[1], 0.0);
        assert!(router.stick(stick, 3.0, 4.0));
        let sample = router.stick_xy();
        let mag = (sample[0] * sample[0] + sample[1] * sample[1]).sqrt();
        almost(mag, 1.0);
        assert!(router.stick(Source::Virtual("move".into()), f32::NAN, 1.0));
        assert_eq!(router.stick_xy(), [0.0, 0.0]);
    }

    #[test]
    fn steering_throttle_and_brake_merge_digital_and_analog() {
        let mut router = Router::with_deadzone(0.0);
        assert!(router.bind_steer(key("KeyA"), -1.0));
        assert!(router.bind_steer(key("KeyD"), 1.0));
        assert!(router.bind_steer(
            Source::Axis {
                device: 0,
                index: 0
            },
            1.0
        ));
        assert!(router.bind_throttle(key("KeyW")));
        assert!(router.bind_throttle(Source::Axis {
            device: 0,
            index: 5
        }));
        assert!(router.bind_brake(key("KeyS")));
        assert!(router.bind_brake(Source::Axis {
            device: 0,
            index: 4
        }));

        assert!(router.digital(key("KeyA"), true));
        almost(router.steer(), -1.0);
        assert!(router.digital(key("KeyD"), true));
        almost(router.steer(), 0.0);
        assert!(router.digital(key("KeyA"), false));
        assert!(router.digital(key("KeyD"), false));
        assert!(router.axis(
            Source::Axis {
                device: 0,
                index: 0
            },
            0.4
        ));
        almost(router.steer(), 0.4);

        assert!(router.digital(key("KeyW"), true));
        almost(router.throttle(), 1.0);
        assert!(router.digital(key("KeyW"), false));
        assert!(router.axis(
            Source::Axis {
                device: 0,
                index: 5
            },
            0.7
        ));
        almost(router.throttle(), 0.7);
        assert!(router.axis(
            Source::Axis {
                device: 0,
                index: 5
            },
            0.2
        ));
        almost(router.throttle(), 0.2);

        assert!(router.digital(key("KeyS"), true));
        almost(router.brake(), 1.0);
        assert!(router.digital(key("KeyS"), false));
        assert!(router.axis(
            Source::Axis {
                device: 0,
                index: 4
            },
            0.55
        ));
        almost(router.brake(), 0.55);
    }

    #[test]
    fn gesture_delta_accumulates_on_the_oldest_pointer() {
        let mut router = Router::new();
        assert!(router.pointer_down(1, 10.0, 10.0, None));
        assert!(router.pointer_down(2, 40.0, 8.0, None));
        assert!(router.pointer_move(1, 13.0, 14.0, true));
        assert!(router.pointer_move(2, 41.0, 8.0, true));
        assert_eq!(router.take_gesture_delta(), [3.0, 4.0]);
        assert_eq!(router.take_gesture_delta(), [0.0, 0.0]);
        assert!(router.pointer_cancel(1));
        assert!(router.pointer_move(2, 46.0, 11.0, true));
        assert_eq!(router.take_gesture_delta(), [5.0, 3.0]);
    }

    #[test]
    fn pointer_cancel_releases_only_that_contact() {
        let mut router = Router::new();
        assert!(router.pointer_down(1, 0.0, 0.0, Some("jump")));
        assert!(router.pointer_down(2, 8.0, 0.0, Some("fire")));
        assert!(router.held("jump"));
        assert!(router.held("fire"));
        assert!(router.pointer_cancel(1));
        assert!(!router.pointer_captured(1));
        assert!(router.pointer_captured(2));
        assert!(!router.held("jump"));
        assert!(router.held("fire"));
        let events = router.drain();
        assert!(events.contains(&Event::PointerCancel { id: 1 }));
        assert!(!events
            .iter()
            .any(|event| matches!(event, Event::PointerCancel { id: 2 })));
    }

    #[test]
    fn release_outside_ends_the_hold_without_keeping_capture() {
        let mut router = Router::new();
        assert!(router.pointer_down(7, 4.0, 4.0, Some("use")));
        assert!(router.pointer_move(7, 80.0, 4.0, false));
        assert_eq!(router.pointer_inside(7), Some(false));
        assert!(router.held("use"));
        assert!(router.pointer_up(7, false));
        assert!(!router.held("use"));
        assert!(!router.pointer_captured(7));
        let events = router.drain();
        assert!(events.contains(&Event::PointerUp {
            id: 7,
            inside: false
        }));
        assert!(events.contains(&Event::Released {
            action: "use".into()
        }));
    }

    #[test]
    fn text_and_ime_capture_block_keys_and_clear_keyboard_holds() {
        let mut router = Router::new();
        assert!(router.bind_hold(key("KeyW"), "up"));
        assert!(router.bind_hold(
            Source::Button {
                device: 0,
                index: 0
            },
            "up"
        ));
        assert!(router.digital(key("KeyW"), true));
        assert!(router.held("up"));
        router.set_text_capture(true);
        assert!(router.captures_text());
        assert!(!router.held("up"));
        assert!(!router.digital(key("KeyW"), true));
        assert!(router.digital(
            Source::Button {
                device: 0,
                index: 0
            },
            true
        ));
        assert!(router.held("up"));
        router.set_text_capture(false);
        router.set_ime(true);
        assert!(!router.digital(key("Space"), true));
        assert!(router.digital(key("KeyW"), false));
        router.set_ime(false);
        assert!(router.digital(key("KeyW"), true));
        assert!(router.held("up"));
    }

    #[test]
    fn focus_change_and_lifecycle_pause_clear_live_input() {
        let mut router = Router::new();
        assert!(router.bind_hold(key("KeyA"), "left"));
        assert!(router.bind_stick(Source::Virtual("move".into())));
        assert!(router.digital(key("KeyA"), true));
        assert!(router.stick(Source::Virtual("move".into()), 1.0, 0.0));
        assert!(router.pointer_down(3, 1.0, 2.0, Some("jump")));
        router.focus_changed(false);
        assert!(!router.focused());
        assert!(!router.held("left"));
        assert_eq!(router.stick_xy(), [0.0, 0.0]);
        assert_eq!(router.pointer_count(), 0);
        assert!(!router.digital(key("KeyA"), true));
        router.focus_changed(true);
        assert!(!router.held("left"));
        assert!(router.digital(key("KeyA"), true));
        router.pause();
        assert!(router.paused());
        assert!(!router.held("left"));
        assert!(!router.digital(key("KeyA"), true));
        router.resume();
        assert!(!router.paused());
        assert!(!router.held("left"));
        assert!(router.digital(key("KeyA"), true));
        assert!(router.held("left"));
    }

    #[test]
    fn back_dispatch_uses_lifo_and_survives_pause() {
        let mut router = Router::new();
        assert!(router.push_back("hud"));
        assert!(router.push_back("pause"));
        assert_eq!(router.dispatch_back().as_deref(), Some("pause"));
        assert_eq!(router.back_target(), Some("pause"));
        router.pause();
        assert_eq!(router.dispatch_back().as_deref(), Some("pause"));
        assert!(router.pop_back("pause"));
        assert_eq!(router.dispatch_back().as_deref(), Some("hud"));
        router.focus_changed(false);
        assert_eq!(router.dispatch_back(), None);
        router.focus_changed(true);
        assert!(router.pop_back("hud"));
        assert_eq!(router.dispatch_back(), None);
        assert!(!router.push_back(""));
    }

    #[test]
    fn events_and_holds_keep_registration_order_and_stay_bounded() {
        let mut router = Router::new();
        assert!(router.bind_hold(key("KeyA"), "left"));
        assert!(router.bind_hold(key("KeyD"), "right"));
        assert!(router.bind_hold(key("Space"), "jump"));
        assert!(router.digital(key("Space"), true));
        assert!(router.digital(key("KeyA"), true));
        assert!(router.digital(key("KeyD"), true));
        assert_eq!(router.held_actions(), vec!["left", "right", "jump"]);
        let events = router.drain();
        assert_eq!(
            events,
            vec![
                Event::Pressed {
                    action: "jump".into()
                },
                Event::Pressed {
                    action: "left".into()
                },
                Event::Pressed {
                    action: "right".into()
                },
            ]
        );

        let mut filler = Router::new();
        for i in 0..(MAX_EVENTS + 6) {
            assert!(filler.pointer_down(1, i as f32, 0.0, None));
            assert!(filler.pointer_up(1, true));
        }
        let drained = filler.drain();
        assert_eq!(drained.len(), MAX_EVENTS);
        assert_eq!(drained.first(), Some(&Event::PointerDown { id: 1 }));
        assert_eq!(
            drained.last(),
            Some(&Event::PointerUp {
                id: 1,
                inside: true
            })
        );
    }

    #[test]
    fn extra_sources_and_pointers_past_the_cap_are_ignored() {
        let mut router = Router::new();
        for i in 0..MAX_SOURCES {
            let source = Source::Virtual(format!("v{i}"));
            assert!(router.bind_hold(source.clone(), "cap"));
            assert!(router.digital(source, true));
        }
        assert!(!router.digital(Source::Virtual("overflow".into()), true));
        assert!(router.held("cap"));

        let mut pointers = Router::new();
        for i in 0..MAX_POINTERS {
            assert!(pointers.pointer_down(i as u64, 0.0, 0.0, None));
        }
        assert!(!pointers.pointer_down(99, 0.0, 0.0, None));
        assert_eq!(pointers.pointer_count(), MAX_POINTERS);
    }
}

#[test]
fn changing_input_aliases_has_no_false_edges() {
    let mut router = Router::new();
    let key = Source::Key("A".into());
    let alternate = Source::Key("Left".into());
    for s in [&key, &alternate] {
        assert!(router.bind_hold(s.clone(), "left"));
    }
    router.sample_buttons(|s| s == &key);
    assert_eq!(router.drain().len(), 1);
    router.end_frame();
    router.sample_buttons(|s| s == &alternate);
    assert!(router.held("left") && !router.pressed("left") && router.drain().is_empty());
    router.set_ime(true);
    router.sample_buttons(|_| true);
    assert!(!router.held("left"));
    assert_eq!(router.drain().len(), 1);
}

//! Shared version-one HUD. Hosts provide input, a state snapshot and a final
//! colour target. Game commands are returned to the host, never executed here.
pub use egui;
pub mod text;
use egui::{Align2, Color32, Context, RichText, Ui, Vec2};
use egui_wgpu_backend::{RenderPass, ScreenDescriptor};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
#[derive(Deserialize)]
pub struct Layout {
    #[serde(skip)]
    disabled: HashMap<String, String>,
    version: u32,
    panels: Vec<Panel>,
    #[serde(default)]
    defaults: HashMap<String, bool>,
    #[serde(default)]
    theme: HashMap<String, String>,
    #[serde(default)]
    messages: HashMap<String, String>,
}
#[derive(Deserialize)]
struct Panel {
    id: String,
    anchor: String,
    layout: Option<String>,
    when: Option<Condition>,
    items: Vec<Widget>,
}
#[derive(Deserialize)]
struct Condition {
    path: String,
    equals: Value,
}
#[derive(Deserialize)]
struct Widget {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
    label: Option<String>,
    variant: Option<String>,
    action: Option<String>,
    slot: Option<String>,
    when: Option<Condition>,
    value: Option<String>,
    max: Option<Value>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Action {
    pub name: String,
    pub slot: String,
}
impl Action {
    pub fn new(name: &str, slot: Option<&str>) -> Self {
        Self {
            name: name.to_string(),
            slot: slot.unwrap_or("quick").to_string(),
        }
    }
}
fn value<'a>(root: &'a Value, path: &str, item: Option<&'a Value>) -> Option<&'a Value> {
    let mut keys = path.split('.');
    let first = keys.next()?;
    let mut result = if first == "item" {
        item?
    } else {
        root.get(first)?
    };
    for key in keys {
        result = result.get(key)?;
    }
    Some(result)
}
fn show(when: Option<&Condition>, root: &Value) -> bool {
    when.is_none_or(|rule| value(root, &rule.path, None) == Some(&rule.equals))
}
fn interpolate(format: &str, root: &Value, item: Option<&Value>) -> String {
    let mut remaining = format;
    let mut output = String::with_capacity(format.len());
    while let Some((prefix, rest)) = remaining.split_once('{') {
        let Some((key, suffix)) = rest.split_once('}') else {
            break;
        };
        output.push_str(prefix);
        match value(root, key, item) {
            Some(Value::String(text)) => output.push_str(text),
            Some(v @ (Value::Bool(_) | Value::Number(_))) => output.push_str(&v.to_string()),
            _ => {}
        }
        remaining = suffix;
    }
    output.push_str(remaining);
    output
}
fn anchor(name: &str) -> (Align2, Vec2) {
    let a = match name {
        "top-left" => Align2::LEFT_TOP,
        "top-center" => Align2::CENTER_TOP,
        "top-right" => Align2::RIGHT_TOP,
        "center-left" => Align2::LEFT_CENTER,
        "center" => Align2::CENTER_CENTER,
        "center-right" => Align2::RIGHT_CENTER,
        "bottom-left" => Align2::LEFT_BOTTOM,
        "bottom-center" => Align2::CENTER_BOTTOM,
        _ => Align2::RIGHT_BOTTOM,
    };
    let x = match a.x() {
        egui::Align::Min => 12.,
        egui::Align::Center => 0.,
        egui::Align::Max => -12.,
    };
    let y = match a.y() {
        egui::Align::Min => 12.,
        egui::Align::Center => 0.,
        egui::Align::Max => -12.,
    };
    (a, egui::vec2(x, y))
}
fn color(hex: &str) -> Option<Color32> {
    let raw = hex.strip_prefix('#')?;
    if !raw.is_ascii() {
        return None;
    }
    let expanded = if raw.len() == 3 || raw.len() == 4 {
        raw.chars().flat_map(|ch| [ch, ch]).collect()
    } else {
        raw.to_string()
    };
    if !matches!(expanded.len(), 6 | 8) {
        return None;
    }
    let byte = |i| u8::from_str_radix(&expanded[i..i + 2], 16).ok();
    Some(Color32::from_rgba_unmultiplied(
        byte(0)?,
        byte(2)?,
        byte(4)?,
        if expanded.len() == 8 { byte(6)? } else { 255 },
    ))
}

impl Layout {
    pub fn flag(&self, key: &str, default: bool) -> bool {
        self.defaults.get(key).copied().unwrap_or(default)
    }
    fn tint(&self, key: &str, fallback: Color32) -> Color32 {
        self.theme
            .get(key)
            .and_then(|v| color(v))
            .unwrap_or(fallback)
    }
    pub fn button(
        &self,
        ui: &mut Ui,
        text: String,
        name: &str,
        slot: Option<&str>,
        actions: &mut Vec<Action>,
    ) {
        let button =
            egui::Button::new(RichText::new(text).color(self.tint("buttonText", Color32::WHITE)))
                .fill(self.tint("button", Color32::from_rgb(33, 53, 73)))
                .min_size(egui::vec2(48., 36.));
        let reason = self.disabled.get(name);
        let enabled = reason.is_none();
        let response = ui.add_enabled(enabled, button);
        if let Some(reason) = reason {
            response.on_disabled_hover_text(reason);
        } else if response.clicked() {
            actions.push(Action::new(name, slot));
        }
    }
    fn widgets(&self, ui: &mut Ui, panel: &Panel, root: &Value, actions: &mut Vec<Action>) {
        for item in &panel.items {
            if !show(item.when.as_ref(), root) {
                continue;
            }
            ui.push_id(&item.id, |ui| {
                let label = interpolate(item.label.as_deref().unwrap_or(""), root, None);
                match item.kind.as_str() {
                    "text" => {
                        let t = interpolate(item.text.as_deref().unwrap_or(""), root, None);
                        match item.variant.as_deref() {
                            Some("title") => {
                                ui.strong(t);
                            }
                            Some("muted") => {
                                ui.weak(t);
                            }
                            _ => {
                                ui.label(t);
                            }
                        }
                    }
                    "button" => self.button(
                        ui,
                        label,
                        item.action.as_deref().unwrap_or(""),
                        item.slot.as_deref(),
                        actions,
                    ),
                    "meter" => {
                        let v = item
                            .value
                            .as_ref()
                            .and_then(|p| value(root, p, None))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.);
                        let max = item
                            .max
                            .as_ref()
                            .and_then(|m| match m {
                                Value::String(p) => value(root, p, None)?.as_f64(),
                                _ => m.as_f64(),
                            })
                            .filter(|n| *n > 0.)
                            .unwrap_or(1.);
                        ui.label(label);
                        ui.add(
                            egui::ProgressBar::new((v / max).clamp(0., 1.) as f32)
                                .desired_width(150.)
                                .fill(self.tint("accent", Color32::LIGHT_BLUE)),
                        );
                    }
                    "list" => {
                        ui.label(label);
                        if let Some(rows) = item
                            .value
                            .as_ref()
                            .and_then(|p| value(root, p, None))
                            .and_then(Value::as_array)
                        {
                            for row in rows {
                                ui.label(interpolate(
                                    item.text.as_deref().unwrap_or(""),
                                    root,
                                    Some(row),
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            });
        }
    }

    /// Load a validated project asset. The authoring CLI validates the full schema.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let layout: Self = serde_json::from_slice(bytes).map_err(|e| format!("ui.json: {e}"))?;
        if layout.version != 1 {
            return Err(format!("Unsupported UI version {}", layout.version));
        }
        Ok(layout)
    }
    pub fn set_disabled(&mut self, action: &str, reason: Option<&str>) {
        if let Some(reason) = reason {
            self.disabled.insert(action.into(), reason.into());
        } else {
            self.disabled.remove(action);
        }
    }
    pub fn message(&self, key: &str) -> Option<&str> {
        self.messages.get(key).map(String::as_str)
    }
    pub fn configure(&self, context: &Context) {
        context
            .style_mut(|s| s.visuals.override_text_color = Some(self.tint("text", Color32::WHITE)));
    }
    /// Call inside Context::run. Set RawInput.screen_rect to the usable
    /// rectangle in logical points, including its non-zero origin.
    pub fn show(&self, ctx: &Context, root: &Value) -> Vec<Action> {
        self.show_with(ctx, root, |_| false, |_, _, _| {})
    }
    /// Append host controls at the same anchors without duplicating layout.
    pub fn show_with(
        &self,
        ctx: &Context,
        root: &Value,
        visible_extra: impl Fn(&str) -> bool,
        mut extra: impl FnMut(&str, &mut Ui, &mut Vec<Action>),
    ) -> Vec<Action> {
        let mut actions = vec![];
        let panel_color = self.tint("panel", Color32::from_rgba_unmultiplied(20, 32, 44, 232));
        let frame = egui::Frame::new()
            .fill(panel_color)
            .corner_radius(8)
            .inner_margin(8);
        let locations = [
            "top-left",
            "top-center",
            "top-right",
            "center-left",
            "center",
            "center-right",
            "bottom-left",
            "bottom-center",
            "bottom-right",
        ];
        // Collapse competing anchors into one vertical flow on narrow surfaces.
        // Keep a lone panel at its authored anchor, including bottom-centre.
        let compact = ctx.screen_rect().width() < 640.;
        let mut groups: Vec<Vec<(&str, Vec<&Panel>, bool)>> = Vec::new();
        for row in locations.chunks(3) {
            let mut group = Vec::new();
            for &pos in row {
                let builtin = visible_extra(pos);
                let panels: Vec<_> = self
                    .panels
                    .iter()
                    .filter(|p| p.anchor == pos && show(p.when.as_ref(), root))
                    .collect();
                if !builtin && panels.is_empty() {
                    continue;
                }
                if compact {
                    group.push((pos, panels, builtin))
                } else {
                    groups.push(vec![(pos, panels, builtin)])
                }
            }
            if !group.is_empty() {
                groups.push(group)
            }
        }
        for group in groups {
            let pos = group[0].0;
            let (corner, offset) = anchor(pos);
            egui::Area::new(egui::Id::new(("sdk-ui", pos)))
                .anchor(corner, offset)
                .movable(false)
                .show(ctx, |ui| {
                    ui.set_max_width((ctx.screen_rect().width() - 24.).min(400.).max(40.));
                    for (pos, panels, builtin) in group {
                        for panel in panels {
                            ui.push_id(&panel.id, |ui| {
                                frame.show(ui, |ui| {
                                    if panel.layout.as_deref() == Some("row") {
                                        ui.horizontal_wrapped(|ui| {
                                            self.widgets(ui, panel, root, &mut actions)
                                        });
                                    } else {
                                        self.widgets(ui, panel, root, &mut actions);
                                    }
                                });
                            });
                        }
                        if builtin {
                            ui.push_id(("builtin", pos), |ui| {
                                frame.show(ui, |ui| extra(pos, ui, &mut actions))
                            });
                        }
                    }
                });
        }
        actions
    }
}

/// Composite after the scene, before presentation, using the same device.
/// Keep one painter per output format. The target must be single-sampled.
pub struct Painter(RenderPass);

/// Uploaded UI geometry, borrowed until the display submission completes.
pub struct Prepared<'a> {
    backend: &'a RenderPass,
    meshes: &'a [egui::epaint::ClippedPrimitive],
    screen: &'a ScreenDescriptor,
}
impl Prepared<'_> {
    pub fn is_empty(&self) -> bool {
        self.meshes.is_empty()
    }
    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) -> Result<(), String> {
        self.backend.execute_with_renderpass(pass, self.meshes, self.screen)
            .map_err(|e| e.to_string())
    }
}

impl Painter {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        Self(RenderPass::new(device, format, 1))
    }
    /// Register an overlay icon once per painter. Zero means no icon in Item.
    pub fn register_icon(&mut self, device: &wgpu::Device, texture: &wgpu::TextureView) -> u32 {
        let egui::TextureId::User(id) =
            self.0
                .egui_texture_from_wgpu_texture(device, texture, wgpu::FilterMode::Linear)
        else {
            unreachable!()
        };
        u32::try_from(id + 1).expect("overlay icon limit")
    }
    pub fn paint(
        &mut self,
        context: &Context,
        output: egui::FullOutput,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        size: [u32; 2],
    ) -> Result<egui::PlatformOutput, String> {
        self.paint_with(context, output, device, queue, size, |ui| {
            if !size.contains(&0) && !ui.is_empty() {
                let mut encoder = device.create_command_encoder(&Default::default());
                ui.backend.execute(&mut encoder, target, ui.meshes, ui.screen, None)
                    .map_err(|e| e.to_string())?;
                queue.submit(Some(encoder.finish()));
            }
            Ok(())
        })
    }

    /// Submit UI in the host's pass. Texture releases must follow submission,
    /// including when the host skips a surface frame during recovery.
    pub fn paint_with(
        &mut self,
        context: &Context,
        output: egui::FullOutput,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: [u32; 2],
        submit: impl FnOnce(&Prepared<'_>) -> Result<(), String>,
    ) -> Result<egui::PlatformOutput, String> {
        let meshes = context.tessellate(output.shapes, output.pixels_per_point);
        let screen = ScreenDescriptor {
            physical_width: size[0],
            physical_height: size[1],
            scale_factor: output.pixels_per_point,
        };
        self.0
            .add_textures(device, queue, &output.textures_delta)
            .map_err(|e| e.to_string())?;
        if !size.contains(&0) && !meshes.is_empty() {
            self.0.update_buffers(device, queue, &meshes, &screen);
        }
        let result = submit(&Prepared { backend: &self.0, meshes: &meshes, screen: &screen });
        self.0
            .remove_textures(output.textures_delta)
            .map_err(|e| e.to_string())?;
        result?;
        Ok(output.platform_output)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn responsive_anchors_respect_the_usable_rect() {
        let layout = Layout::parse(include_bytes!("../../../examples/relay/ui.json")).unwrap();
        let state = json!({"hud":{"status":"playing"}});
        for (width, compact) in [(390., true), (1280., false)] {
            let ctx = Context::default();
            let safe = egui::Rect::from_min_size(egui::pos2(18., 44.), egui::vec2(width, 660.));
            for _ in 0..4 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(safe),
                        ..Default::default()
                    },
                    |ctx| {
                        layout.show(ctx, &state);
                    },
                );
            }
            let rect = |pos: &str| ctx.memory(|m| m.area_rect(egui::Id::new(("sdk-ui", pos))));
            let left = rect("top-left").unwrap();
            assert!(safe.contains_rect(left));
            assert!(safe.contains_rect(rect("bottom-center").unwrap()));
            if compact {
                assert!(rect("top-right").is_none());
                assert!(left.height() > 75.);
            } else {
                let right = rect("top-right").unwrap();
                assert!(safe.contains_rect(right) && !left.intersects(right));
            }
        }
    }
    #[test]
    fn unsupported_versions_are_rejected() {
        assert!(Layout::parse(br#"{"version":2,"panels":[]}"#).is_err());
    }
    #[test]
    fn relay_layout_and_bindings() {
        let layout: Layout =
            serde_json::from_str(include_str!("../../../examples/relay/ui.json")).unwrap();
        let data =
            json!({"hud":{"values":{"count":2},"status":"playing"},"player":{"paused":false}});
        assert_eq!(
            interpolate(
                "Count {hud.values.count}, {item.name}",
                &data,
                Some(&json!({"name":"lamp"}))
            ),
            "Count 2, lamp"
        );
        assert_eq!(interpolate("{hud.values.missing}", &data, None), "");
        let radio = layout.panels.iter().find(|p| p.id == "radio").unwrap();
        assert!(show(radio.when.as_ref(), &data));
        assert!(!show(radio.when.as_ref(), &json!({"hud":{"status":"won"}})));
        assert_eq!(
            color("#abc8"),
            Some(Color32::from_rgba_unmultiplied(170, 187, 204, 136))
        );
    }
    #[test]
    fn shared_widgets_accept_pointer_and_keyboard() {
        let layout: Layout = serde_json::from_value(json!({
            "version":1,"defaults":{"menu":false,"result":false},
            "panels":[{"id":"menu","anchor":"top-left","layout":"row","items":[
                {"id":"scan","type":"button","label":"Scan","action":"command:scan"},
                {"id":"store","type":"button","label":"Save","action":"save","slot":"mission"}
            ]}]
        }))
        .unwrap();
        let context = Context::default();
        let data = json!({"hud":{"status":"playing"},"player":{"paused":false}});

        let mut time = 0.;
        let mut input = |events| {
            time += 1. / 60.;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800., 600.),
                )),
                time: Some(time),
                events,
                focused: true,
                ..Default::default()
            };
            let mut actions = Vec::new();
            let _ = context.run(raw, |ctx| actions = layout.show(ctx, &data));
            actions
        };
        input(vec![]);
        input(vec![]);
        let pos = egui::pos2(45., 35.);
        let pointer = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        input(vec![egui::Event::PointerMoved(pos), pointer(true)]);
        let clicks = input(vec![pointer(false)]);
        assert_eq!(
            clicks.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["command:scan"]
        );
        let key = |key, pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Default::default(),
        };
        let mut activated = Vec::new();
        // Tab moves through native focusable controls, including the area itself.
        for _ in 0..6 {
            input(vec![key(egui::Key::Tab, true)]);
            input(vec![key(egui::Key::Tab, false)]);
            activated.extend(input(vec![key(egui::Key::Enter, true)]));
            activated.extend(input(vec![key(egui::Key::Enter, false)]));
            if activated.iter().any(|a| a.name == "save") {
                break;
            }
        }
        assert!(activated
            .iter()
            .any(|a| a.name == "save" && a.slot == "mission"));
    }
}
pub mod overlay;

//! Offscreen color target for [`crate::Renderer::draw`].
//!
//! Color usage is `TEXTURE_BINDING | RENDER_ATTACHMENT | COPY_SRC`. Depth and
//! MSAA attachments stay on the target; each render swaps them (and exposure)
//! onto the renderer, draws, then restores the main size and attachments.

use crate::asset::AnimationLayer;
use crate::lighting::Lighting;
use crate::{Camera, Entity, Frame, Lod, Renderer, ScreenLod};
use engine_embedded::environment::Exposure;
use std::collections::HashMap;
use std::fmt;
use std::mem;
use wgpu::*;

/// Failures creating, resizing, or rendering into a [`ViewTarget`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidSize,
    IncompatibleDevice,
    IncompatibleFormat,
    IncompatibleSamples,
    DepthNotReadable,
    Draw(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize => f.write_str("view target size must be at least 1x1"),
            Self::IncompatibleDevice => {
                f.write_str("view target was created on a different device")
            }
            Self::IncompatibleFormat => {
                f.write_str("view target format does not match the renderer")
            }
            Self::IncompatibleSamples => {
                f.write_str("view target sample count does not match the renderer")
            }
            Self::DepthNotReadable => {
                f.write_str("view target depth is not allocated for texture sampling")
            }
            Self::Draw(message) => f.write_str(message),
        }
    }
}

/// wgpu 26 offscreen color target with matching depth / MSAA attachments.
pub struct ViewTarget {
    device: Device,
    format: TextureFormat,
    samples: u32,
    width: u32,
    height: u32,
    color: Texture,
    view: TextureView,
    depth: TextureView,
    multisampled: Option<TextureView>,
    exposure: Exposure,
    depth_sample_readable: bool,
}

impl ViewTarget {
    /// Allocate a color target plus depth (and MSAA when the renderer uses it).
    pub fn create(renderer: &Renderer, width: u32, height: u32) -> Result<Self, Error> {
        Self::create_inner(renderer, width, height, false)
    }

    /// Like [`Self::create`], but depth keeps `TEXTURE_BINDING` and the forward pass stores depth.
    ///
    /// Rejects MSAA renderers because AO and depth sampling require a single-sampled depth target.
    pub fn create_with_depth(renderer: &Renderer, width: u32, height: u32) -> Result<Self, Error> {
        Self::create_inner(renderer, width, height, true)
    }

    fn create_inner(
        renderer: &Renderer,
        width: u32,
        height: u32,
        depth_sample_readable: bool,
    ) -> Result<Self, Error> {
        if depth_sample_readable && renderer.samples > 1 {
            return Err(Error::IncompatibleSamples);
        }
        let (width, height) = clamp_size(renderer, width, height)?;
        let (color, view, depth, multisampled) =
            allocate(renderer, width, height, depth_sample_readable);
        Ok(Self {
            device: renderer.device.clone(),
            format: renderer.format,
            samples: renderer.samples,
            width,
            height,
            color,
            view,
            depth,
            multisampled,
            exposure: Exposure::default(),
            depth_sample_readable,
        })
    }

    pub fn depth_sample_readable(&self) -> bool {
        self.depth_sample_readable
    }

    /// Single-sampled depth view for passes such as [`crate::ambient_occlusion::AmbientOcclusion`].
    pub fn depth_view(&self) -> Result<&TextureView, Error> {
        if self.depth_sample_readable {
            Ok(&self.depth)
        } else {
            Err(Error::DepthNotReadable)
        }
    }

    /// Recreate GPU attachments when the requested size changes.
    pub fn resize(&mut self, renderer: &Renderer, width: u32, height: u32) -> Result<(), Error> {
        self.ensure_compatible(renderer)?;
        let (width, height) = clamp_size(renderer, width, height)?;
        if (width, height) == (self.width, self.height) {
            return Ok(());
        }
        let (color, view, depth, multisampled) =
            allocate(renderer, width, height, self.depth_sample_readable);
        self.color = color;
        self.view = view;
        self.depth = depth;
        self.multisampled = multisampled;
        self.width = width;
        self.height = height;
        Ok(())
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn format(&self) -> TextureFormat {
        self.format
    }

    pub fn samples(&self) -> u32 {
        self.samples
    }

    /// Color texture (`TEXTURE_BINDING | RENDER_ATTACHMENT | COPY_SRC`).
    pub fn texture(&self) -> &Texture {
        &self.color
    }

    /// Color view passed to [`Renderer::draw`].
    pub fn view(&self) -> &TextureView {
        &self.view
    }

    /// Draw into this target with the existing forward pipelines.
    ///
    /// When `layer_mask` is set, entities are filtered with
    /// [`filter_entities_by_layer`] (order preserved). Missing ids in
    /// `entity_layers` default to layer bit `0` (`1`). Main viewport size,
    /// depth / MSAA attachments, depth store flag, and exposure are restored
    /// on success or error.
    pub fn render(
        &mut self,
        renderer: &mut Renderer,
        frame: &Frame,
        time: f32,
        layer_mask: Option<u32>,
        entity_layers: Option<&HashMap<String, u32>>,
    ) -> Result<(), Error> {
        self.ensure_compatible(renderer)?;
        let filtered;
        let frame = match layer_mask {
            Some(mask) => {
                filtered = filter_frame(frame, mask, entity_layers);
                &filtered
            }
            None => frame,
        };

        let view = self.view.clone();
        let guard = RenderStateGuard::enter(renderer, self, false);
        guard.renderer.draw(&view, frame, time).map_err(Error::Draw)
    }

    /// Draw into this target keeping linear output on non-sRGB formats so a subsequent
    /// unlit sample in the main forward pass does not double-encode gamma.
    pub(crate) fn render_linear(
        &mut self,
        renderer: &mut Renderer,
        frame: &Frame,
        time: f32,
    ) -> Result<(), Error> {
        self.ensure_compatible(renderer)?;
        let view = self.view.clone();
        let guard = RenderStateGuard::enter(renderer, self, true);
        guard.renderer.draw(&view, frame, time).map_err(Error::Draw)
    }

    fn ensure_compatible(&self, renderer: &Renderer) -> Result<(), Error> {
        if self.device != renderer.device {
            return Err(Error::IncompatibleDevice);
        }
        if self.format != renderer.format {
            return Err(Error::IncompatibleFormat);
        }
        if self.samples != renderer.samples {
            return Err(Error::IncompatibleSamples);
        }
        Ok(())
    }
}

struct RenderStateGuard<'a> {
    renderer: &'a mut Renderer,
    target: &'a mut ViewTarget,
    saved_w: u32,
    saved_h: u32,
    saved_depth_store: bool,
    saved_linear_output: bool,
    saved_clear_color: Color,
}

impl<'a> RenderStateGuard<'a> {
    fn enter(renderer: &'a mut Renderer, target: &'a mut ViewTarget, linear_output: bool) -> Self {
        let saved_w = renderer.width;
        let saved_h = renderer.height;
        let saved_depth_store = renderer.depth_attachment_store;
        let saved_linear_output = renderer.linear_output;
        let saved_clear_color = renderer.clear_color;
        mem::swap(&mut renderer.depth, &mut target.depth);
        mem::swap(&mut renderer.multisampled, &mut target.multisampled);
        mem::swap(&mut renderer.exposure, &mut target.exposure);
        renderer.width = target.width;
        renderer.height = target.height;
        renderer.depth_attachment_store = target.depth_sample_readable;
        if linear_output {
            renderer.linear_output = true;
            renderer.clear_color = crate::clear_color_for(renderer.format, true);
        }
        Self {
            renderer,
            target,
            saved_w,
            saved_h,
            saved_depth_store,
            saved_linear_output,
            saved_clear_color,
        }
    }
}

impl Drop for RenderStateGuard<'_> {
    fn drop(&mut self) {
        self.renderer.linear_output = self.saved_linear_output;
        self.renderer.clear_color = self.saved_clear_color;
        self.renderer.depth_attachment_store = self.saved_depth_store;
        mem::swap(&mut self.renderer.depth, &mut self.target.depth);
        mem::swap(
            &mut self.renderer.multisampled,
            &mut self.target.multisampled,
        );
        mem::swap(&mut self.renderer.exposure, &mut self.target.exposure);
        self.renderer.width = self.saved_w;
        self.renderer.height = self.saved_h;
    }
}

/// Keep entities whose layer bits intersect `layer_mask`.
///
/// `entity_layers` maps entity id → layer bits. Ids absent from the map use
/// bit `0` (`1`). Relative order of kept entities matches `entities`.
pub fn filter_entities_by_layer(
    entities: &[Entity],
    layer_mask: u32,
    entity_layers: Option<&HashMap<String, u32>>,
) -> Vec<Entity> {
    entities
        .iter()
        .filter(|entity| {
            let bits = entity_layers
                .and_then(|map| map.get(&entity.id).copied())
                .unwrap_or(1);
            bits & layer_mask != 0
        })
        .map(clone_entity)
        .collect()
}

fn filter_frame(
    frame: &Frame,
    layer_mask: u32,
    entity_layers: Option<&HashMap<String, u32>>,
) -> Frame {
    Frame {
        camera: clone_camera(&frame.camera),
        lighting: clone_lighting(&frame.lighting),
        entities: filter_entities_by_layer(&frame.entities, layer_mask, entity_layers),
    }
}

fn clamp_size(renderer: &Renderer, width: u32, height: u32) -> Result<(u32, u32), Error> {
    if width == 0 || height == 0 {
        return Err(Error::InvalidSize);
    }
    let lim = renderer.device.limits().max_texture_dimension_2d;
    Ok((width.min(lim).max(1), height.min(lim).max(1)))
}

fn allocate(
    renderer: &Renderer,
    width: u32,
    height: u32,
    depth_sample_readable: bool,
) -> (Texture, TextureView, TextureView, Option<TextureView>) {
    let color = renderer.device.create_texture(&TextureDescriptor {
        label: Some("ViewTarget color"),
        size: Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: renderer.format,
        usage: TextureUsages::TEXTURE_BINDING
            | TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = color.create_view(&TextureViewDescriptor::default());
    let depth = depth_attachment(
        &renderer.device,
        width,
        height,
        TextureFormat::Depth24Plus,
        renderer.samples,
        depth_sample_readable,
    );
    let multisampled = (renderer.samples > 1).then(|| {
        crate::attachment(
            &renderer.device,
            width,
            height,
            renderer.format,
            renderer.samples,
        )
    });
    (color, view, depth, multisampled)
}

fn depth_attachment(
    device: &Device,
    width: u32,
    height: u32,
    format: TextureFormat,
    samples: u32,
    sample_readable: bool,
) -> TextureView {
    let mut usage = TextureUsages::RENDER_ATTACHMENT;
    if sample_readable {
        usage |= TextureUsages::TEXTURE_BINDING;
    }
    device
        .create_texture(&TextureDescriptor {
            label: Some("ViewTarget depth"),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
        .create_view(&TextureViewDescriptor::default())
}

fn clone_camera(camera: &Camera) -> Camera {
    Camera {
        eye: camera.eye,
        target: camera.target,
        fov: camera.fov,
        ortho_height: camera.ortho_height,
        ortho_min_width: camera.ortho_min_width,
    }
}

fn clone_lighting(lighting: &Lighting) -> Lighting {
    Lighting {
        direction: lighting.direction,
        intensity: lighting.intensity,
        ambient: lighting.ambient,
        shadows: lighting.shadows,
        shadow_bounds: lighting.shadow_bounds,
        environment: lighting.environment.clone(),
        points: lighting.points.clone(),
    }
}

fn clone_entity(entity: &Entity) -> Entity {
    Entity {
        id: entity.id.clone(),
        lod: entity.lod.as_ref().map(|lod| Lod {
            screen: lod.screen.as_ref().map(|screen| ScreenLod {
                diameter: screen.diameter,
                pixels: screen.pixels,
            }),
            asset: lod.asset.clone(),
            distance: lod.distance,
            hysteresis: lod.hysteresis,
        }),
        shape: entity.shape.clone(),
        asset: entity.asset.clone(),
        position: entity.position,
        scale: entity.scale,
        rotation: entity.rotation,
        color: entity.color,
        visible: entity.visible,
        animation: entity.animation.clone(),
        animation_layers: entity
            .animation_layers
            .iter()
            .map(|layer| AnimationLayer {
                clip: layer.clip.clone(),
                time: layer.time,
                weight: layer.weight,
                looping: layer.looping,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity(id: &str) -> Entity {
        Entity {
            id: id.into(),
            lod: None,
            shape: None,
            asset: None,
            position: [0.; 3],
            scale: [1.; 3],
            rotation: [0., 0., 0., 1.],
            color: [1.; 4],
            visible: true,
            animation: None,
            animation_layers: Vec::new(),
        }
    }

    #[test]
    fn filter_preserves_order_and_applies_mask() {
        let entities = vec![entity("a"), entity("b"), entity("c"), entity("d")];
        let mut layers = HashMap::new();
        layers.insert("a".into(), 0b001);
        layers.insert("b".into(), 0b010);
        layers.insert("c".into(), 0b100);
        // "d" missing → default bit 0 (1)
        let kept = filter_entities_by_layer(&entities, 0b101, Some(&layers));
        assert_eq!(
            kept.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "c", "d"]
        );
    }

    #[test]
    fn filter_without_map_keeps_all_when_bit0_set() {
        let entities = vec![entity("x"), entity("y")];
        let kept = filter_entities_by_layer(&entities, 0b001, None);
        assert_eq!(kept.len(), 2);
        let none = filter_entities_by_layer(&entities, 0b010, None);
        assert!(none.is_empty());
    }

    #[test]
    fn error_display_covers_validation_cases() {
        assert_eq!(
            Error::InvalidSize.to_string(),
            "view target size must be at least 1x1"
        );
        assert_eq!(
            Error::IncompatibleDevice.to_string(),
            "view target was created on a different device"
        );
        assert_eq!(
            Error::IncompatibleFormat.to_string(),
            "view target format does not match the renderer"
        );
        assert_eq!(
            Error::IncompatibleSamples.to_string(),
            "view target sample count does not match the renderer"
        );
        assert_eq!(
            Error::Draw("missing mesh".into()).to_string(),
            "missing mesh"
        );
        assert_eq!(
            Error::DepthNotReadable.to_string(),
            "view target depth is not allocated for texture sampling"
        );
    }

    #[test]
    fn filter_frame_copies_camera_and_lighting() {
        let frame = Frame {
            camera: Camera {
                eye: [1., 2., 3.],
                target: [4., 5., 6.],
                fov: 42.,
                ortho_height: Some(2.),
                ortho_min_width: Some(3.),
            },
            lighting: Lighting {
                intensity: 1.5,
                ambient: 0.2,
                shadows: true,
                ..Lighting::default()
            },
            entities: vec![entity("keep"), entity("drop")],
        };
        let mut layers = HashMap::new();
        layers.insert("keep".into(), 1);
        layers.insert("drop".into(), 2);
        let filtered = filter_frame(&frame, 1, Some(&layers));
        assert_eq!(filtered.camera.fov, 42.);
        assert_eq!(filtered.camera.eye, [1., 2., 3.]);
        assert!(filtered.lighting.shadows);
        assert_eq!(filtered.entities.len(), 1);
        assert_eq!(filtered.entities[0].id, "keep");
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn test_instance() -> Instance {
        Instance::new(&InstanceDescriptor {
            backends: Backends::PRIMARY,
            ..Default::default()
        })
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    #[ignore = "requires GPU"]
    fn gpu_create_and_create_with_depth_and_errors() {
        let instance = test_instance();
        let Ok(renderer) = pollster::block_on(Renderer::new(&instance, None, 64, 48)) else {
            return;
        };

        assert_eq!(
            ViewTarget::create(&renderer, 0, 24).err(),
            Some(Error::InvalidSize)
        );
        assert_eq!(
            ViewTarget::create_with_depth(&renderer, 32, 0).err(),
            Some(Error::InvalidSize)
        );

        let mut plain = ViewTarget::create(&renderer, 32, 24).expect("plain view target");
        assert!(!plain.depth_sample_readable());
        assert_eq!(plain.depth_view().err(), Some(Error::DepthNotReadable));
        assert_eq!(plain.resize(&renderer, 0, 24), Err(Error::InvalidSize));

        let depth = ViewTarget::create_with_depth(&renderer, 32, 24).expect("depth view target");
        assert!(depth.depth_sample_readable());
        assert!(depth.depth_view().is_ok());

        if let Ok(other_renderer) = pollster::block_on(Renderer::new(&instance, None, 64, 48)) {
            assert_eq!(
                plain.resize(&other_renderer, 16, 16),
                Err(Error::IncompatibleDevice)
            );
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    #[ignore = "requires GPU"]
    fn gpu_create_with_depth_rejects_msaa_renderer() {
        let instance = test_instance();
        let Ok(renderer) = pollster::block_on(Renderer::with_samples(&instance, None, 64, 48, 4))
        else {
            return;
        };
        if renderer.samples <= 1 {
            return;
        }
        assert!(ViewTarget::create(&renderer, 32, 24).is_ok());
        assert_eq!(
            ViewTarget::create_with_depth(&renderer, 32, 24).err(),
            Some(Error::IncompatibleSamples)
        );
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    #[ignore = "requires GPU"]
    fn gpu_render_restores_depth_state_and_viewport_on_draw_error() {
        let instance = test_instance();
        let Ok(mut renderer) = pollster::block_on(Renderer::new(&instance, None, 64, 48)) else {
            return;
        };
        let mut plain = ViewTarget::create(&renderer, 20, 16).expect("plain target");
        let mut depth = ViewTarget::create_with_depth(&renderer, 32, 24).expect("depth target");

        let mut missing = entity("missing");
        missing.asset = Some("missing-renderable-error-test.glb".into());
        let bad_frame = Frame {
            entities: vec![missing],
            ..Frame::default()
        };

        assert!(!renderer.depth_attachment_store);
        assert_eq!(renderer.viewport(), (64, 48));

        let err = depth
            .render(&mut renderer, &bad_frame, 0.0, None, None)
            .expect_err("missing renderable must fail draw");
        assert!(matches!(err, Error::Draw(_)));
        assert!(!renderer.depth_attachment_store);
        assert_eq!(renderer.viewport(), (64, 48));
        assert!(depth.depth_view().is_ok());

        // Plain target also restores an active depth_attachment_store flag on draw error.
        renderer.depth_attachment_store = true;
        let err = plain
            .render(&mut renderer, &bad_frame, 0.0, None, None)
            .expect_err("missing renderable must fail draw");
        assert!(matches!(err, Error::Draw(_)));
        assert!(renderer.depth_attachment_store);
        assert_eq!(renderer.viewport(), (64, 48));

        renderer.depth_attachment_store = false;
        depth
            .render(&mut renderer, &Frame::default(), 0.0, None, None)
            .expect("depth target renders cleanly after draw error");
        assert!(!renderer.depth_attachment_store);
        assert_eq!(renderer.viewport(), (64, 48));
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    #[ignore = "requires GPU"]
    fn gpu_render_linear_restores_color_state_on_draw_error() {
        let instance = test_instance();
        let Ok(mut renderer) = pollster::block_on(Renderer::new(&instance, None, 64, 48)) else {
            return;
        };
        let mut target = ViewTarget::create(&renderer, 20, 16).expect("target");
        let saved_clear = (
            renderer.clear_color.r,
            renderer.clear_color.g,
            renderer.clear_color.b,
            renderer.clear_color.a,
        );
        let mut missing = entity("missing");
        missing.asset = Some("missing-linear-error-test.glb".into());
        let bad_frame = Frame {
            entities: vec![missing],
            ..Frame::default()
        };
        let err = target
            .render_linear(&mut renderer, &bad_frame, 0.0)
            .expect_err("missing renderable must fail draw");
        assert!(matches!(err, Error::Draw(_)));
        assert!(!renderer.linear_output);
        assert_eq!(
            (
                renderer.clear_color.r,
                renderer.clear_color.g,
                renderer.clear_color.b,
                renderer.clear_color.a,
            ),
            saved_clear
        );
        assert_eq!(renderer.viewport(), (64, 48));
    }
}

impl Renderer {
    /// Render only texels sampled by a known subregion of a model's UVs.
    /// The viewport, projection, LOD, texture size, MSAA and refresh rate are
    /// unchanged. The remaining pixels are cleared. Use the full pass for
    /// wrapped or animated UVs. Region = [left, top, width, height], in pixels
    /// including a guard for the sampler's footprint.
    pub fn render_to_asset_region(
        &mut self,
        key: &str,
        width: u32,
        height: u32,
        frame: &Frame,
        time: f32,
        region: [u32; 4],
    ) -> Result<(), String> {
        let [x, y, w, h] = region;
        if w == 0
            || h == 0
            || x.checked_add(w).is_none_or(|v| v > width)
            || y.checked_add(h).is_none_or(|v| v > height)
        {
            return Err(Error::InvalidSize.to_string());
        }
        let saved = self.target_scissor.replace(region);
        let result = self.render_to_asset(key, width, height, frame, time);
        self.target_scissor = saved;
        result
    }
}

/// Narrow the CPU culling volume only. The GPU projection remains identical.
pub(super) fn cull_planes(
    clip: glam::Mat4,
    region: Option<[u32; 4]>,
    width: u32,
    height: u32,
) -> [glam::Vec4; 6] {
    let mut planes = crate::scene_buffer::planes(clip);
    if let Some([x, y, w, h]) = region {
        let w_axis = clip.transpose().w_axis;
        planes[0] -= w_axis * (2. * x as f32 / width as f32);
        planes[1] -= w_axis * (2. * (width - x - w) as f32 / width as f32);
        planes[2] -= w_axis * (2. * (height - y - h) as f32 / height as f32);
        planes[3] -= w_axis * (2. * y as f32 / height as f32);
    }
    planes
}

#[test]
fn top_left_region_rejects_bottom_right_without_changing_depth() {
    let clip = glam::Mat4::IDENTITY;
    let full = cull_planes(clip, None, 100, 80);
    let cropped = cull_planes(clip, Some([10, 8, 40, 32]), 100, 80);
    assert_eq!(&cropped[4..], &full[4..]);
    let inside = |x, y| {
        cropped
            .iter()
            .all(|p| p.dot(glam::vec4(x, y, 0.5, 1.)) >= -1e-6)
    };
    assert!(inside(-0.8, 0.8) && inside(0., 0.));
    assert!(!inside(-0.81, 0.4) && !inside(-0.4, 0.81));
    assert!(!inside(0.01, 0.4) && !inside(-0.4, -0.01));
}

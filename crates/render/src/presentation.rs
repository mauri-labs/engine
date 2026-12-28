//! Map the 3D scene onto the display attachment before UI.

/// Cached scene target and linear blitter used when display size differs from the scene.
#[derive(Default)]
pub(super) struct Presentation {
    scene: Option<SceneTarget>,
    blitter: Option<wgpu::util::TextureBlitter>,
}

struct SceneTarget {
    size: [u32; 2],
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl crate::Renderer {
    pub(super) fn draw_display(
        &mut self,
        view: &wgpu::TextureView,
        frame: &crate::Frame,
        time: f32,
        display: [u32; 2],
    ) -> Result<(), String> {
        let scene = [self.width, self.height];
        if scene == display {
            self.presentation.scene = None;
            return self.draw(view, frame, time);
        }

        let cache = &mut self.presentation.scene;
        if cache.as_ref().is_some_and(|target| target.size != scene) {
            *cache = None;
        }
        // draw resolves MSAA into this single-sample view at scene resolution.
        let source = cache
            .get_or_insert_with(|| SceneTarget::new(&self.device, self.format, scene))
            .view
            .clone();
        self.draw(&source, frame, time)?;
        let blitter = self.presentation.blitter.get_or_insert_with(|| {
            wgpu::util::TextureBlitterBuilder::new(&self.device, self.format)
                .sample_type(wgpu::FilterMode::Linear)
                .build()
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Presentation blit"),
            });
        blitter.copy(&self.device, &mut encoder, &source, view);
        self.queue.submit(Some(encoder.finish()));
        Ok(())
    }
}

impl SceneTarget {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, size: [u32; 2]) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Presentation scene"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            size,
            _texture: texture,
            view,
        }
    }
}

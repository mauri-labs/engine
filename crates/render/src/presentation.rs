//! Resolve scene MSAA at its own resolution. At display resolution, draw a
//! fullscreen triangle (only when scaling) and native-resolution UI together.
use wgpu::*;

#[derive(Default)]
pub(super) struct Presentation {
    scene: Option<SceneTarget>,
    pipeline: Option<RenderPipeline>,
}

struct SceneTarget {
    size: [u32; 2],
    view: TextureView,
    binding: BindGroup,
}

impl crate::Renderer {
    pub(super) fn draw_display(
        &mut self,
        view: &TextureView,
        frame: &crate::Frame,
        time: f32,
        display: [u32; 2],
    ) -> Result<(), String> {
        if display == [self.width, self.height] {
            self.presentation.scene = None;
            return self.draw(view, frame, time);
        }
        self.draw_composited(view, display, frame, time, |_| Ok(()))
    }

    /// Present with a single-sampled, display-resolution overlay. No surface
    /// is held while waiting on GPU readback, including in profiling mode.
    pub fn render_composited<'ui>(
        &mut self,
        surface: &Surface<'_>,
        display: [u32; 2],
        frame: &crate::Frame,
        time: f32,
        overlay: impl FnOnce(&mut RenderPass<'ui>) -> Result<(), String>,
    ) -> Result<(), String> {
        let size =
            engine_embedded::gpu::surface_extent(display[0], display[1], self.surface_cap).into();
        let Some(output) =
            engine_embedded::gpu::acquire(surface, || self.configure_display(surface, size))?
        else {
            if let Some(timer) = &mut self.timer {
                timer.end_scene();
            }
            return Ok(());
        };
        let view = output.texture.create_view(&Default::default());
        self.draw_composited(&view, size, frame, time, overlay)?;
        output.present();
        Ok(())
    }

    /// Offscreen equivalent of [Self::render_composited]. The output view
    /// must match the renderer's display format and be single-sampled.
    pub fn draw_composited<'ui>(
        &mut self,
        view: &TextureView,
        display: [u32; 2],
        frame: &crate::Frame,
        time: f32,
        overlay: impl FnOnce(&mut RenderPass<'ui>) -> Result<(), String>,
    ) -> Result<(), String> {
        let scene = [self.width, self.height];
        let source = if scene == display {
            self.presentation.scene = None;
            view.clone()
        } else {
            let pipeline = self
                .presentation
                .pipeline
                .get_or_insert_with(|| pipeline(&self.device, self.format));
            let cache = &mut self.presentation.scene;
            if cache.as_ref().is_some_and(|target| target.size != scene) {
                *cache = None;
            }
            cache
                .get_or_insert_with(|| SceneTarget::new(&self.device, self.format, scene, pipeline))
                .view
                .clone()
        };
        if let Some(timer) = &mut self.timer {
            timer.start_display();
        }
        let drawn = self.draw(&source, frame, time);
        let timing = self
            .timer
            .as_mut()
            .and_then(super::gpu_time::Timer::end_scene);
        let mut encoder = self
            .device
            .create_command_encoder(&CommandEncoderDescriptor {
                label: Some("Presentation"),
            });
        let result = drawn.and_then(|_| {
            let mut pass = encoder
                .begin_render_pass(&RenderPassDescriptor {
                    label: Some("Presentation + HUD"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations {
                            load: if scene == display {
                                LoadOp::Load
                            } else {
                                LoadOp::Clear(Color::TRANSPARENT)
                            },
                            store: StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: timing.map(|_| self.timer.as_ref().unwrap().writes(4)),
                    occlusion_query_set: None,
                    // egui ties its own borrow to the pass. Keep the encoder inaccessible
                    // until the callback returns and the pass is dropped here.
                })
                .forget_lifetime();
            if let Some(target) = &self.presentation.scene {
                pass.set_pipeline(self.presentation.pipeline.as_ref().unwrap());
                pass.set_bind_group(0, &target.binding, &[]);
                pass.draw(0..3, 0..1);
            }
            overlay(&mut pass)
        });
        if let Some(i) = timing {
            let timer = self.timer.as_mut().unwrap();
            if result.is_err() {
                timer.cancel(i);
            } else {
                timer.encode(i, &mut encoder, 6);
            }
        }
        result?;
        self.queue.submit(Some(encoder.finish()));
        if let Some(i) = timing {
            self.timer.as_ref().unwrap().submitted(i);
        }
        Ok(())
    }
}

fn pipeline(device: &Device, format: TextureFormat) -> RenderPipeline {
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("Presentation"),
        source: ShaderSource::Wgsl(
            r#"
struct Out {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
}
@vertex fn fullscreen(@builtin(vertex_index) i: u32) -> Out {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return Out(vec4f(p * 2.0 - 1.0, 0.0, 1.0), vec2f(p.x, 1.0 - p.y));
}
@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@fragment fn upscale(v: Out) -> @location(0) vec4f {
    return textureSample(scene, linear_sampler, v.uv);
}
"#
            .into(),
        ),
    });
    device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some("Presentation"),
        layout: None,
        vertex: VertexState {
            module: &shader,
            entry_point: Some("fullscreen"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(FragmentState {
            module: &shader,
            entry_point: Some("upscale"),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        multiview: None,
        cache: None,
    })
}
impl SceneTarget {
    fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        size: [u32; 2],
        pipeline: &RenderPipeline,
    ) -> Self {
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
            binding: device.create_bind_group(&BindGroupDescriptor {
                label: Some("Presentation scene"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::TextureView(&view),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(&device.create_sampler(
                            &SamplerDescriptor {
                                mag_filter: FilterMode::Linear,
                                ..Default::default()
                            },
                        )),
                    },
                ],
            }),
            view,
        }
    }
}

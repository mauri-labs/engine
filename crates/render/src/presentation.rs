//! Resolve scene MSAA at its own resolution. At display resolution, draw a
//! fullscreen triangle (only when scaling) and native-resolution UI together.
use wgpu::*;

const PRESENTATION_WGSL: &str = r#"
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
fn luma(c: vec3f) -> f32 {
    return dot(c, vec3f(0.299, 0.587, 0.114));
}
@fragment fn upscale_aa(v: Out) -> @location(0) vec4f {
    let dim = vec2f(textureDimensions(scene));
    let scene_px = 1.0 / dim;
    let display_px = vec2f(abs(dpdx(v.uv.x)), abs(dpdy(v.uv.y)));
    let px = max(scene_px, display_px);
    let mid = textureSample(scene, linear_sampler, v.uv);
    let n = textureSample(scene, linear_sampler, v.uv + vec2f(0.0, -px.y));
    let s = textureSample(scene, linear_sampler, v.uv + vec2f(0.0, px.y));
    let w = textureSample(scene, linear_sampler, v.uv + vec2f(-px.x, 0.0));
    let e = textureSample(scene, linear_sampler, v.uv + vec2f(px.x, 0.0));
    let lM = luma(mid.rgb);
    let lN = luma(n.rgb);
    let lS = luma(s.rgb);
    let lW = luma(w.rgb);
    let lE = luma(e.rgb);
    let lMin = min(lM, min(min(lN, lS), min(lW, lE)));
    let lMax = max(lM, max(max(lN, lS), max(lW, lE)));
    let range = lMax - lMin;
    if (range < max(0.0833, lMax * 0.166)) {
        return mid;
    }
    let lNW = luma(textureSampleLevel(scene, linear_sampler, v.uv + vec2f(-px.x, -px.y), 0.0).rgb);
    let lNE = luma(textureSampleLevel(scene, linear_sampler, v.uv + vec2f(px.x, -px.y), 0.0).rgb);
    let lSW = luma(textureSampleLevel(scene, linear_sampler, v.uv + vec2f(-px.x, px.y), 0.0).rgb);
    let lSE = luma(textureSampleLevel(scene, linear_sampler, v.uv + vec2f(px.x, px.y), 0.0).rgb);
    let edge_h = abs(-2.0 * lW + lNW + lSW) + abs(-2.0 * lM + lN + lS) * 2.0 + abs(-2.0 * lE + lNE + lSE);
    let edge_v = abs(-2.0 * lN + lNW + lNE) + abs(-2.0 * lM + lW + lE) * 2.0 + abs(-2.0 * lS + lSW + lSE);
    let horiz = edge_h >= edge_v;
    let lNeg = select(lW, lN, horiz);
    let lPos = select(lE, lS, horiz);
    let cNeg = select(w.rgb, n.rgb, horiz);
    let cPos = select(e.rgb, s.rgb, horiz);
    let gNeg = abs(lNeg - lM);
    let gPos = abs(lPos - lM);
    let useNeg = gNeg >= gPos;
    let cEdge = select(cPos, cNeg, useNeg);
    let step = select(vec2f(px.x, 0.0), vec2f(0.0, px.y), horiz);
    let off = select(step, -step, useNeg);
    let rgb = mix(mid.rgb, cEdge, 0.5);
    let t1 = textureSampleLevel(scene, linear_sampler, v.uv + off * 0.5, 0.0).rgb;
    let t2 = textureSampleLevel(scene, linear_sampler, v.uv - off * 0.5, 0.0).rgb;
    return vec4f(mix(rgb, 0.5 * (t1 + t2), 0.25), mid.a);
}
"#;

#[derive(Default)]
pub(super) struct Presentation {
    scene: Option<SceneTarget>,
    pipeline: Option<RenderPipeline>,
    edge_pipeline: Option<RenderPipeline>,
    edge_smoothing: bool,
}

struct SceneTarget {
    size: [u32; 2],
    view: TextureView,
    binding: BindGroup,
    edge: bool,
}

impl crate::Renderer {
    /// Opt-in lightweight spatial edge AA for a 1× scene, applied at display
    /// composite before the overlay. Disabled by default.
    pub fn set_edge_smoothing(&mut self, enabled: bool) {
        if self.presentation.edge_smoothing != enabled {
            self.presentation.edge_smoothing = enabled;
            self.presentation.scene = None;
        }
    }

    fn edge_aa(&self) -> bool {
        self.presentation.edge_smoothing && self.samples == 1
    }

    pub(super) fn draw_display(
        &mut self,
        view: &TextureView,
        frame: &crate::Frame,
        time: f32,
        display: [u32; 2],
    ) -> Result<(), String> {
        if display == [self.width, self.height] && !self.edge_aa() {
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
        let aa = self.edge_aa();
        let blit = scene != display || aa;
        let source = if !blit {
            self.presentation.scene = None;
            view.clone()
        } else {
            let pipeline = if aa {
                self.presentation
                    .edge_pipeline
                    .get_or_insert_with(|| edge_pipeline(&self.device, self.format))
            } else {
                self.presentation
                    .pipeline
                    .get_or_insert_with(|| pipeline(&self.device, self.format))
            };
            let cache = &mut self.presentation.scene;
            if cache
                .as_ref()
                .is_some_and(|target| target.size != scene || target.edge != aa)
            {
                *cache = None;
            }
            cache
                .get_or_insert_with(|| {
                    SceneTarget::new(&self.device, self.format, scene, pipeline, aa)
                })
                .view
                .clone()
        };
        if let Some(timer) = &mut self.timer {
            timer.start_display();
        }
        let drawn = self.encode_draw(&source, frame, time, None);
        if drawn.is_ok() {
            self.points.finish();
        }
        let timing = self
            .timer
            .as_mut()
            .and_then(super::gpu_time::Timer::end_scene);
        match drawn {
            Err(err) => {
                if let Some(i) = timing {
                    self.timer.as_mut().unwrap().cancel(i);
                }
                Err(err)
            }
            Ok((scene_encoder, _)) => {
                // Scene uploads and static-shadow cache state commit during encode.
                // Finish that work separately so an overlay error can still submit
                // the scene, matching previous standalone draw behavior.
                let scene_commands = scene_encoder.finish();
                let mut encoder = self
                    .device
                    .create_command_encoder(&CommandEncoderDescriptor {
                        label: Some("Presentation"),
                    });
                let result = {
                    let mut pass = encoder
                        .begin_render_pass(&RenderPassDescriptor {
                            label: Some("Presentation + HUD"),
                            color_attachments: &[Some(RenderPassColorAttachment {
                                view,
                                depth_slice: None,
                                resolve_target: None,
                                ops: Operations {
                                    load: if blit {
                                        LoadOp::Clear(Color::TRANSPARENT)
                                    } else {
                                        LoadOp::Load
                                    },
                                    store: StoreOp::Store,
                                },
                            })],
                            depth_stencil_attachment: None,
                            timestamp_writes: timing
                                .map(|_| self.timer.as_ref().unwrap().writes(4)),
                            occlusion_query_set: None,
                            // egui ties its own borrow to the pass. Keep the encoder inaccessible
                            // until the callback returns and the pass is dropped here.
                        })
                        .forget_lifetime();
                    if let Some(target) = &self.presentation.scene {
                        pass.set_pipeline(if aa {
                            self.presentation.edge_pipeline.as_ref().unwrap()
                        } else {
                            self.presentation.pipeline.as_ref().unwrap()
                        });
                        pass.set_bind_group(0, &target.binding, &[]);
                        pass.draw(0..3, 0..1);
                    }
                    overlay(&mut pass)
                };
                if let Some(i) = timing {
                    let timer = self.timer.as_mut().unwrap();
                    if result.is_err() {
                        timer.cancel(i);
                    } else {
                        // Scene timestamps were written in the previous command
                        // buffer; resolve them here after presentation writes.
                        timer.encode(i, &mut encoder, 6);
                    }
                }
                if let Err(err) = result {
                    self.queue.submit(Some(scene_commands));
                    return Err(err);
                }
                self.queue.submit([scene_commands, encoder.finish()]);
                if let Some(i) = timing {
                    self.timer.as_ref().unwrap().submitted(i);
                }
                Ok(())
            }
        }
    }
}

fn shader_module(device: &Device) -> ShaderModule {
    device.create_shader_module(ShaderModuleDescriptor {
        label: Some("Presentation"),
        source: ShaderSource::Wgsl(PRESENTATION_WGSL.into()),
    })
}

fn pipeline_with(device: &Device, format: TextureFormat, entry: &str, label: &str) -> RenderPipeline {
    let shader = shader_module(device);
    device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some(label),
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
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        multiview: None,
        cache: None,
    })
}

fn pipeline(device: &Device, format: TextureFormat) -> RenderPipeline {
    pipeline_with(device, format, "upscale", "Presentation")
}

fn edge_pipeline(device: &Device, format: TextureFormat) -> RenderPipeline {
    pipeline_with(device, format, "upscale_aa", "Presentation edge")
}

impl SceneTarget {
    fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        size: [u32; 2],
        pipeline: &RenderPipeline,
        edge: bool,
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
            edge,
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
                            &if edge {
                                SamplerDescriptor {
                                    mag_filter: FilterMode::Linear,
                                    min_filter: FilterMode::Linear,
                                    ..Default::default()
                                }
                            } else {
                                SamplerDescriptor {
                                    mag_filter: FilterMode::Linear,
                                    ..Default::default()
                                }
                            },
                        )),
                    },
                ],
            }),
            view,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    fn try_renderer() -> Option<crate::Renderer> {
        pollster::block_on(crate::Renderer::new(
            &Instance::new(&InstanceDescriptor {
                backends: Backends::PRIMARY,
                ..Default::default()
            }),
            None,
            64,
            48,
        ))
        .ok()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn display_texture(r: &crate::Renderer, width: u32, height: u32) -> Texture {
        r.device.create_texture(&TextureDescriptor {
            label: Some("composited display"),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: r.format(),
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn shadow_frame() -> crate::Frame {
        serde_json::from_value(serde_json::json!({
            "camera": {"eye":[0.,1.4,4.2]},
            "lighting": {"shadows":true, "shadow_bounds":[[-8.,-2.,-8.],[8.,6.,8.]]},
            "entities": [
                {"id":"floor","shape":"box","position":[0.,-0.6,0.],"scale":[6.,0.15,6.]},
                {"id":"body","shape":"sphere","position":[0.,0.2,0.]}
            ]
        }))
        .unwrap()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn prepare_shadowed(r: &mut crate::Renderer) {
        r.set_static_shadow_entities(["floor".into(), "body".into()]);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn composited_success_draws_scene_and_keeps_static_shadow_cache() {
        let Some(mut r) = try_renderer() else {
            return;
        };
        prepare_shadowed(&mut r);
        let frame = shadow_frame();
        let display = display_texture(&r, 80, 60);
        let view = display.create_view(&TextureViewDescriptor::default());
        r.draw_composited(&view, [80, 60], &frame, 0., |_| Ok(()))
            .unwrap();
        assert!(!r.static_shadow.hit);
        r.draw_composited(&view, [80, 60], &frame, 0., |_| Ok(()))
            .unwrap();
        assert!(r.static_shadow.hit);
        let pixels = readback(&r.device, &r.queue, &display, 80, 60);
        assert!(
            pixels
                .chunks_exact(4)
                .any(|px| px[0] > 8 || px[1] > 8 || px[2] > 8),
            "composited success should submit the scene"
        );
        let scene = display_texture(&r, 64, 48);
        let scene_view = scene.create_view(&TextureViewDescriptor::default());
        r.draw(&scene_view, &frame, 0.).unwrap();
        let standalone = readback(&r.device, &r.queue, &scene, 64, 48);
        assert!(
            standalone
                .chunks_exact(4)
                .any(|px| px[0] > 8 || px[1] > 8 || px[2] > 8),
            "standalone draw should still submit after queue writes"
        );
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn composited_overlay_error_submits_scene_and_retry_matches() {
        let Some(mut failed) = try_renderer() else {
            return;
        };
        let Some(mut clean) = try_renderer() else {
            return;
        };
        prepare_shadowed(&mut failed);
        prepare_shadowed(&mut clean);
        let frame = shadow_frame();
        let failed_display = display_texture(&failed, 64, 48);
        let clean_display = display_texture(&clean, 64, 48);
        let failed_view = failed_display.create_view(&TextureViewDescriptor::default());
        let clean_view = clean_display.create_view(&TextureViewDescriptor::default());
        let err = failed
            .draw_composited(&failed_view, [64, 48], &frame, 0., |_| {
                Err("overlay failed".into())
            })
            .unwrap_err();
        assert_eq!(err, "overlay failed");
        let after_error = readback(&failed.device, &failed.queue, &failed_display, 64, 48);
        assert!(
            after_error
                .chunks_exact(4)
                .any(|px| px[0] > 8 || px[1] > 8 || px[2] > 8),
            "overlay error must still submit the encoded scene"
        );
        failed
            .draw_composited(&failed_view, [64, 48], &frame, 0., |_| Ok(()))
            .unwrap();
        assert!(failed.static_shadow.hit);
        clean
            .draw_composited(&clean_view, [64, 48], &frame, 0., |_| Ok(()))
            .unwrap();
        clean
            .draw_composited(&clean_view, [64, 48], &frame, 0., |_| Ok(()))
            .unwrap();
        assert!(clean.static_shadow.hit);
        let retry = readback(&failed.device, &failed.queue, &failed_display, 64, 48);
        let baseline = readback(&clean.device, &clean.queue, &clean_display, 64, 48);
        assert_eq!(
            retry, baseline,
            "overlay retry should reuse the submitted shadow cache"
        );
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn composited_timestamps_resolve_across_command_buffers() {
        let Ok(mut r) = pollster::block_on(crate::Renderer::profiled(
            &Instance::default(),
            None,
            64,
            48,
            1,
            true,
        )) else {
            return;
        };
        if !r.gpu_timing_enabled() {
            return;
        }
        let frame: crate::Frame =
            serde_json::from_str(r#"{"entities":[{"shape":"box"}]}"#).unwrap();
        let display = display_texture(&r, 80, 60);
        let view = display.create_view(&TextureViewDescriptor::default());
        r.tag_gpu_frame(1, 0., Some("main".into()));
        r.draw_composited(&view, [80, 60], &frame, 0., |_| Ok(()))
            .unwrap();
        let report = r.finish_gpu_report().unwrap().unwrap();
        assert_eq!(report["pending"], 0, "{report}");
        assert_eq!(report["invalid"], 0, "{report}");
        let samples = report["samples"].as_array().unwrap();
        assert_eq!(samples.len(), 1, "{report}");
        assert!(samples[0]["presentationMs"].is_number(), "{report}");
        assert!(
            samples[0]["ms"].as_f64().unwrap() + 1e-9 >= samples[0]["sceneMs"].as_f64().unwrap(),
            "{report}"
        );
    }

    #[test]
    fn presentation_shader_keeps_passthrough_and_runtime_texel() {
        assert!(PRESENTATION_WGSL.contains("@fragment fn upscale(v: Out)"));
        assert!(PRESENTATION_WGSL.contains("return textureSample(scene, linear_sampler, v.uv);"));
        assert!(PRESENTATION_WGSL.contains("@fragment fn upscale_aa(v: Out)"));
        assert!(PRESENTATION_WGSL.contains("textureDimensions(scene)"));
        assert!(!PRESENTATION_WGSL.contains("1920"));
        assert!(!PRESENTATION_WGSL.contains("1080"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn metal_device() -> Option<(Device, Queue)> {
        let instance = Instance::new(&InstanceDescriptor {
            backends: Backends::METAL,
            ..Default::default()
        });
        let adapter = instance
            .request_adapter(&RequestAdapterOptions {
                power_preference: PowerPreference::default(),
                compatible_surface: None,
                force_fallback_adapter: false,
            })
            .await
            .ok()?;
        if adapter.get_info().backend != Backend::Metal {
            return None;
        }
        adapter
            .request_device(&DeviceDescriptor {
                label: Some("presentation edge test"),
                required_features: Features::empty(),
                required_limits: Limits::downlevel_webgl2_defaults()
                    .using_resolution(adapter.limits()),
                ..Default::default()
            })
            .await
            .ok()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn readback(
        device: &Device,
        queue: &Queue,
        texture: &Texture,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let row_bytes = width * 4;
        let pitch = row_bytes.div_ceil(COPY_BYTES_PER_ROW_ALIGNMENT) * COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("presentation readback"),
            size: u64::from(pitch) * u64::from(height),
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor {
            label: Some("presentation readback"),
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch),
                    rows_per_image: None,
                },
            },
            Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(Some(encoder.finish()));
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(MapMode::Read, move |res| tx.send(res).unwrap());
        device.poll(PollType::Wait).unwrap();
        rx.recv().unwrap().unwrap();
        let mapped = buffer.slice(..).get_mapped_range();
        let mut out = Vec::with_capacity((row_bytes * height) as usize);
        for row in mapped.chunks_exact(pitch as usize) {
            out.extend_from_slice(&row[..row_bytes as usize]);
        }
        drop(mapped);
        buffer.unmap();
        out
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn blit(
        device: &Device,
        queue: &Queue,
        pipeline: &RenderPipeline,
        source: &TextureView,
        output: &TextureView,
        linear_min: bool,
    ) {
        let sampler = device.create_sampler(&if linear_min {
            SamplerDescriptor {
                mag_filter: FilterMode::Linear,
                min_filter: FilterMode::Linear,
                ..Default::default()
            }
        } else {
            SamplerDescriptor {
                mag_filter: FilterMode::Linear,
                ..Default::default()
            }
        });
        let bind = device.create_bind_group(&BindGroupDescriptor {
            label: Some("presentation test"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(source),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(&sampler),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor {
            label: Some("presentation test"),
        });
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("presentation test"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: output,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::TRANSPARENT),
                        store: StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn presentation_edge_pipeline_softens_offscreen_on_metal() {
        pollster::block_on(async {
            let Some((device, queue)) = metal_device().await else {
                return;
            };
            device.push_error_scope(ErrorFilter::Validation);
            let format = TextureFormat::Rgba8Unorm;
            let plain = pipeline(&device, format);
            let edge = edge_pipeline(&device, format);
            const W: u32 = 30;
            const H: u32 = 18;
            let size = Extent3d {
                width: W,
                height: H,
                depth_or_array_layers: 1,
            };
            let source = device.create_texture(&TextureDescriptor {
                label: Some("presentation source"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let mut pixels = Vec::with_capacity((W * H * 4) as usize);
            for y in 0..H {
                for x in 0..W {
                    let on = x + y >= W;
                    let v = if on { 255 } else { 0 };
                    pixels.extend_from_slice(&[v, v, v, 255]);
                }
            }
            queue.write_texture(
                TexelCopyTextureInfo {
                    texture: &source,
                    mip_level: 0,
                    origin: Origin3d::ZERO,
                    aspect: TextureAspect::All,
                },
                &pixels,
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(W * 4),
                    rows_per_image: None,
                },
                size,
            );
            let make_out = |label: &'static str| {
                device.create_texture(&TextureDescriptor {
                    label: Some(label),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
            };
            let scaled = device.create_texture(&TextureDescriptor {
                label: Some("presentation scaled"),
                size: Extent3d {
                    width: W * 2,
                    height: H * 2,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let src_view = source.create_view(&TextureViewDescriptor::default());
            let passthrough = make_out("presentation passthrough");
            let smoothed = make_out("presentation smoothed");
            blit(
                &device,
                &queue,
                &plain,
                &src_view,
                &passthrough.create_view(&TextureViewDescriptor::default()),
                false,
            );
            blit(
                &device,
                &queue,
                &edge,
                &src_view,
                &smoothed.create_view(&TextureViewDescriptor::default()),
                true,
            );
            blit(
                &device,
                &queue,
                &edge,
                &src_view,
                &scaled.create_view(&TextureViewDescriptor::default()),
                true,
            );
            let a = readback(&device, &queue, &passthrough, W, H);
            let b = readback(&device, &queue, &smoothed, W, H);
            let c = readback(&device, &queue, &scaled, W * 2, H * 2);
            if let Some(err) = device.pop_error_scope().await {
                panic!("presentation pipeline validation: {err}");
            }
            let mut mid = 0u32;
            let mut changed = 0u32;
            for i in (0..a.len()).step_by(4) {
                if a[i] > 8 && a[i] < 247 {
                    mid += 1;
                }
                if a[i].abs_diff(b[i]) > 8 {
                    changed += 1;
                }
            }
            assert!(
                changed > 0,
                "FXAA-style composite should alter diagonal-edge pixels"
            );
            let mut scaled_mid = 0u32;
            for px in c.chunks_exact(4) {
                if px[0] > 8 && px[0] < 247 {
                    scaled_mid += 1;
                }
            }
            assert!(
                scaled_mid > mid,
                "equal-size and scaled display composites should both resolve"
            );
            let corner = (H as usize / 4 * W as usize + W as usize / 8) * 4;
            assert!(a[corner] < 8 && b[corner] < 16);
        });
    }
}

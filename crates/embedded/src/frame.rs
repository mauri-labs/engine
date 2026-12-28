//! Shared surface frame lifecycle for games with custom materials.
//! Counters describe submitted render passes, independent of draw-call totals.
use crate::{
    gpu::{surface_config, surface_extent as extent},
    planar::{Footprint, Targets},
    sunlight::ShadowMaps,
};
use wgpu::*;
mod static_layer;
mod static_policy;
pub use static_layer::{PACK_DEPTH_WGSL, StaticLayer};
pub use static_policy::StaticWork;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassCounts {
    pub scenery_shadow: u32,
    pub actor_shadow: u32,
    pub reflections: u32,
    pub early_depth: u32,
    pub main: u32,
}
impl PassCounts {
    pub fn as_array(self) -> [u32; 5] {
        [
            self.scenery_shadow,
            self.actor_shadow,
            self.reflections,
            self.early_depth,
            self.main,
        ]
    }
}

pub struct MainTargets {
    color: Option<TextureView>,
    pub depth: TextureView,
    samples: u32,
    sample_depth: bool,
}
impl MainTargets {
    pub fn configure(
        surface: &Surface<'_>,
        adapter: &Adapter,
        device: &Device,
        format: TextureFormat,
        width: u32,
        height: u32,
    ) -> Result<SurfaceConfiguration, String> {
        let capabilities = surface.get_capabilities(adapter);
        if !capabilities.formats.contains(&format)
            || !capabilities.present_modes.contains(&PresentMode::Fifo)
        {
            return Err("Unsupported surface".into());
        }
        let config = surface_config(
            format,
            width,
            height,
            device.limits().max_texture_dimension_2d,
            CompositeAlphaMode::Auto,
        );
        surface.configure(device, &config);
        Ok(config)
    }
    pub fn new(
        device: &Device,
        config: &SurfaceConfiguration,
        samples: u32,
        sample_depth: bool,
    ) -> Self {
        let (color, depth) = Self::main_targets(device, config, samples, sample_depth);
        Self {
            color,
            depth,
            samples,
            sample_depth,
        }
    }
    pub fn resize(
        &mut self,
        surface: &Surface<'_>,
        device: &Device,
        config: &mut SurfaceConfiguration,
        width: u32,
        height: u32,
    ) -> bool {
        let size = extent(width, height, device.limits().max_texture_dimension_2d);
        if (config.width, config.height) == size {
            return false;
        }
        (config.width, config.height) = size;
        surface.configure(device, config);
        *self = Self::new(device, config, self.samples, self.sample_depth);
        true
    }
    fn main_pass<'a>(
        enc: &'a mut wgpu::CommandEncoder,
        color: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        resolve: Option<&wgpu::TextureView>,
        clear: wgpu::Color,
        early: bool,
        resume: bool,
    ) -> wgpu::RenderPass<'a> {
        enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(if early {
                "Scene occluders"
            } else {
                "Scene main"
            }),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color,
                depth_slice: None,
                resolve_target: if early { None } else { resolve },
                ops: wgpu::Operations {
                    load: if resume {
                        wgpu::LoadOp::Load
                    } else {
                        wgpu::LoadOp::Clear(clear)
                    },
                    store: if early || resolve.is_none() {
                        wgpu::StoreOp::Store
                    } else {
                        wgpu::StoreOp::Discard
                    },
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: if resume {
                        wgpu::LoadOp::Load
                    } else {
                        wgpu::LoadOp::Clear(1.)
                    },
                    store: if early {
                        wgpu::StoreOp::Store
                    } else {
                        wgpu::StoreOp::Discard
                    },
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        })
    }
    fn main_targets(
        device: &wgpu::Device,
        config: &wgpu::SurfaceConfiguration,
        samples: u32,
        sample_depth: bool,
    ) -> (Option<wgpu::TextureView>, wgpu::TextureView) {
        let target = |label, format| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: config.width,
                        height: config.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: if sample_depth && format == wgpu::TextureFormat::Depth24Plus {
                        wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING
                    } else {
                        wgpu::TextureUsages::RENDER_ATTACHMENT
                    },
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let color = (samples > 1).then(|| target("Multisampled scene color", config.format));
        (
            color,
            target("Scene depth", wgpu::TextureFormat::Depth24Plus),
        )
    }

    pub fn early<'a>(
        &self,
        encoder: &'a mut CommandEncoder,
        output: &TextureView,
        clear: Color,
        counts: &mut PassCounts,
    ) -> RenderPass<'a> {
        counts.early_depth += 1;
        Self::main_pass(
            encoder,
            self.color.as_ref().unwrap_or(output),
            &self.depth,
            None,
            clear,
            true,
            false,
        )
    }
}

/// Acquire before consuming any dirty flags. Dropped or timed-out surface
/// acquisitions leave all pass caches untouched.
pub struct Frame {
    surface: SurfaceTexture,
    pub output: TextureView,
    pub encoder: CommandEncoder,
    pub counts: PassCounts,
}
impl Frame {
    pub fn acquire(
        surface: &Surface<'_>,
        device: &Device,
        config: &SurfaceConfiguration,
    ) -> Result<Option<Self>, String> {
        Ok(
            crate::gpu::acquire(surface, || surface.configure(device, config))?.map(|surface| {
                let output = surface.texture.create_view(&Default::default());
                Self {
                    surface,
                    output,
                    encoder: device.create_command_encoder(&Default::default()),
                    counts: PassCounts::default(),
                }
            }),
        )
    }
    /// Call after selecting resident casters. A disabled pass retains its
    /// dirty flag until a projection and pipeline are available again.
    pub fn scenery_shadow(
        &mut self,
        maps: &mut ShadowMaps,
        pipeline: Option<&RenderPipeline>,
        bind: &BindGroup,
    ) -> Option<RenderPass<'_>> {
        let pipeline = pipeline.filter(|_| maps.dirty)?;
        maps.dirty = false;
        self.counts.scenery_shadow += 1;
        Some(self.depth("Scenery sunlight", &maps.view, pipeline, bind))
    }
    /// Supply one active prefix per slot, including empty slots for removals.
    pub fn actor_shadow<'p>(
        &mut self,
        maps: &ShadowMaps,
        pipeline: &RenderPipeline,
        bind: &BindGroup,
        cache: &mut crate::sunlight::CasterCache,
        view: glam::Mat4,
        poses: impl IntoIterator<Item = &'p [u8]>,
    ) -> Option<RenderPass<'_>> {
        if !cache.needs_pass(view, poses) {
            return None;
        }
        self.counts.actor_shadow += 1;
        Some(self.depth("Animated sunlight", &maps.actors, pipeline, bind))
    }
    fn depth(
        &mut self,
        label: &str,
        view: &TextureView,
        pipeline: &RenderPipeline,
        bind: &BindGroup,
    ) -> RenderPass<'_> {
        let mut pass = self.encoder.begin_render_pass(&RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[],
            depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                view,
                depth_ops: Some(Operations {
                    load: LoadOp::Clear(1.),
                    store: StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass
    }
    pub fn reflection(
        &mut self,
        targets: &Targets,
        index: usize,
        clear: Color,
        footprint: &Footprint,
    ) -> RenderPass<'_> {
        self.counts.reflections += 1;
        let mut pass = targets.begin(&mut self.encoder, index, clear);
        let [x, y, w, h] = footprint.scissor;
        pass.set_scissor_rect(x, y, w, h);
        pass
    }
    pub fn main(&mut self, targets: &MainTargets, clear: Color, resume: bool) -> RenderPass<'_> {
        self.counts.main += 1;
        MainTargets::main_pass(
            &mut self.encoder,
            targets.color.as_ref().unwrap_or(&self.output),
            &targets.depth,
            targets.color.as_ref().map(|_| &self.output),
            clear,
            false,
            resume,
        )
    }
    pub fn present(self, queue: &Queue, after_submit: impl FnOnce()) -> PassCounts {
        queue.submit([self.encoder.finish()]);
        after_submit();
        self.surface.present();
        self.counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn surface_limits_and_counter_order() {
        assert_eq!(extent(0, 9000, 4096), (1, 4096));
        assert_eq!(extent(720, 1280, 4096), (720, 1280));
        assert_eq!(
            PassCounts {
                scenery_shadow: 1,
                actor_shadow: 0,
                reflections: 2,
                early_depth: 1,
                main: 1
            }
            .as_array(),
            [1, 0, 2, 1, 1]
        );
    }
}

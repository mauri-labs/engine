//! Shared indexed forward renderer used by browser and native hosts.
pub mod asset;
pub mod procedural;
pub mod decal;
pub mod solid_grid;
pub mod view_target;
pub mod post_process;
pub mod ambient_occlusion;
pub mod screen_effect;
pub mod morph;
pub mod compressed_texture;
mod crowd_quality;
mod pose_points;
mod reach;
pub use reach::Reach;
pub use pose_points::PosePoint;
mod model_cost;
mod compact_vertices;
mod rigid_bounds;
use model_cost::ModelCost;
mod cascades;
mod local_shadow;
mod gpu_time;
mod lighting;
mod reflection;
pub use engine_embedded::pose_quality::PoseProfile;
mod physics_lines;
mod shape;
mod texture;
use asset::{Asset, Material, Primitive, Skeleton, Vertex};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec3};
pub use lighting::{Lighting, PointLight};
pub use texture::upload_material_image;
pub use engine_embedded::gpu::texture_compression_features;
use lighting::Shadow;
use serde::Deserialize;
use std::{collections::HashMap, mem::size_of};
use wgpu::util::DeviceExt;
use wgpu::*;
fn unit() -> [f32; 3] {
    [1.; 3]
}
fn white() -> [f32; 4] {
    [1.; 4]
}
fn identity() -> [f32; 4] {
    [0., 0., 0., 1.]
}
fn yes() -> bool {
    true
}
fn fov() -> f32 {
    50.
}
fn eye() -> [f32; 3] {
    [0., 5., 9.]
}
#[derive(Deserialize, Default)]
pub struct Frame {
    #[serde(default)]
    pub camera: Camera,
    #[serde(default)]
    pub lighting: Lighting,
    #[serde(default)]
    pub entities: Vec<Entity>,
}
#[derive(Deserialize)]
pub struct Camera {
    #[serde(default = "eye")]
    pub eye: [f32; 3],
    #[serde(default)]
    pub target: [f32; 3],
    #[serde(default = "fov")]
    pub fov: f32,
    #[serde(default)]
    pub ortho_height: Option<f32>,
    /// Preserve this much horizontal world space on narrow displays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ortho_min_width: Option<f32>,
}
impl Default for Camera {
    fn default() -> Self {
        Self {
            eye: eye(),
            target: [0.; 3],
            fov: fov(),
            ortho_height: None,
            ortho_min_width: None,
        }
    }
}

impl Camera {
    /// Perspective or orthographic projection for `aspect` (`width / height`), matching [`Renderer::draw`].
    pub fn projection_matrix(&self, aspect: f32) -> Mat4 {
        if let Some(h) = self.ortho_height.filter(|h| *h > 0.) {
            let h = h.max(self.ortho_min_width.unwrap_or(0.) / aspect) / 2.;
            Mat4::orthographic_rh(-aspect * h, aspect * h, -h, h, 0.03, 1000.)
        } else {
            Mat4::perspective_rh(self.fov.clamp(5., 160.).to_radians(), aspect, 0.03, 1000.)
        }
    }
}
#[derive(Deserialize)]
pub struct ScreenLod {
    pub diameter: f32,
    pub pixels: f32,
}
#[derive(Deserialize)]
pub struct Lod {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<ScreenLod>,
    pub asset: String,
    pub distance: f32,
    #[serde(default = "default_hysteresis")]
    pub hysteresis: f32,
}
fn default_hysteresis() -> f32 {
    0.1
}
#[derive(Deserialize)]
pub struct Entity {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub lod: Option<Lod>,
    #[serde(default)]
    pub shape: Option<String>,
    #[serde(default)]
    pub asset: Option<String>,
    #[serde(default)]
    pub position: [f32; 3],
    #[serde(default = "unit")]
    pub scale: [f32; 3],
    #[serde(default = "identity")]
    pub rotation: [f32; 4],
    #[serde(default = "white")]
    pub color: [f32; 4],
    #[serde(default = "yes")]
    pub visible: bool,
    #[serde(default)]
    pub animation: Option<String>,
    #[serde(default)]
    pub animation_layers: Vec<asset::AnimationLayer>,
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct InstanceData {
    model: [[f32; 4]; 4],
    norm: [[f32; 4]; 3],
    color: [f32; 4],
}
impl InstanceData {
    fn new(m: Mat4, color: [f32; 4]) -> Self {
        let n = m.inverse().transpose();
        Self {
            model: m.to_cols_array_2d(),
            norm: [
                n.x_axis.to_array(),
                n.y_axis.to_array(),
                n.z_axis.to_array(),
            ],
            color,
        }
    }
}
struct Mesh {
    v: Buffer,
    i: Buffer,
    fmt: IndexFormat,
    n: u32,
    mat: usize,
    center: Vec3,
    radius: f32,
}
struct SurfaceMaterial {
    bind: BindGroup,
    mode: usize,
}
struct Model {
    rigid_bounds: rigid_bounds::Bounds,
    cost_slot: usize,
    texture_bytes: u64,
    meshes: Vec<Mesh>,
    mats: Vec<SurfaceMaterial>,
    skeleton: Option<Skeleton>,
}
type Palette = [[f32; 4]; 4];

/// Per-entity direct lighting receiver mask bit for `Lighting.points` index `0` (first point lamp each frame).
pub const DIRECT_LIGHT_RECEIVER_POINT0: u8 = 1 << 0;
/// Point lamp at `Lighting.points` index `1`.
pub const DIRECT_LIGHT_RECEIVER_POINT1: u8 = 1 << 1;
/// Point lamp at `Lighting.points` index `2`.
pub const DIRECT_LIGHT_RECEIVER_POINT2: u8 = 1 << 2;
/// Point lamp at `Lighting.points` index `3` (fourth slot).
pub const DIRECT_LIGHT_RECEIVER_POINT3: u8 = 1 << 3;
/// Directional sunlight from `Lighting.direction` / `Lighting.intensity`.
pub const DIRECT_LIGHT_RECEIVER_SUN: u8 = 1 << 4;
/// All direct receivers enabled; used when no per-entity override is stored.
pub const DIRECT_LIGHT_RECEIVER_MASK_ALL: u8 = 0x1F;
struct Draw<'a> {
    atlas:f32,
    direct_light_mask: f32,
    model: &'a Model,
    mesh: usize,
    matrix: Mat4,
    color: [f32; 4],
    depth: f32,
    palette: usize,
    visible: bool,
    casts_shadow: bool,
}
pub struct Renderer {
    timer: Option<gpu_time::Timer>,
    pub device: Device,
    pub queue: Queue,
    pub backend: String,
    format: TextureFormat,
    clear_color: Color,
    camera: (Buffer, BindGroup),
    reflections: bool,
    lightmap_enabled: bool,
    lightmap: Vec<engine_embedded::environment::PlanarLightmap>,
    camera_layout: BindGroupLayout,
    debug_lines: physics_lines::PhysicsLines,
    mats: BindGroupLayout,
    skin_layout: BindGroupLayout,
    palettes: Vec<(Buffer, BindGroup)>,
    sampler: Sampler,
    white: TextureView,
    pipelines: Vec<RenderPipeline>,
    models: HashMap<String, Model>,
    costs: Vec<ModelCost>,
    shadow: Shadow,
    near_shadow_radius: Option<f32>,
    near_shadow_extent: Option<f32>,
    near_shadow_globals: Option<(Buffer, BindGroup)>,
    shadow_cascade_tiles: u32,
    local_shadow_light: Option<usize>,
    local_shadow_globals: Option<[(Buffer, BindGroup); 6]>,
    exposure: engine_embedded::environment::Exposure,
    crowd: crowd_quality::CrowdQuality,
    points:pose_points::Points,
    reaches:reach::Reaches,
    palette_cache: Vec<Vec<Palette>>,
    palette_upload_bytes: usize,
    pose_scratch: asset::PoseScratch,
    last_draws: usize,
    last_instances: usize,
    last_triangles: u64,
    instances: Buffer,
    cap: usize,
    instance_cache: Vec<InstanceData>,
    direct_light_receiver_overrides: HashMap<String, u8>,
    incremental_uploads: bool,
    upload_bytes: usize,
    asset_input_total: u64,
    asset_geometry_texture_total: u64,
    depth: TextureView,
    /// When true, the forward pass stores depth for depth-texture sampling (offscreen probes).
    pub(crate) depth_attachment_store: bool,
    samples: u32,
    multisampled: Option<TextureView>,
    width: u32,
    height: u32,
}
fn vertex_layouts() -> [VertexBufferLayout<'static>; 2] {
    const ATTR: [VertexAttribute; 7] = vertex_attr_array![0=>Float32x3,1=>Float32x3,2=>Float32x2,3=>Float32x4,4=>Uint16x4,5=>Float32x4,14=>Float32x2];
    const INST: [VertexAttribute; 8] = vertex_attr_array![6=>Float32x4,7=>Float32x4,8=>Float32x4,9=>Float32x4,10=>Float32x4,11=>Float32x4,12=>Float32x4,13=>Float32x4];
    [
        VertexBufferLayout {
            array_stride: size_of::<Vertex>() as u64,
            step_mode: VertexStepMode::Vertex,
            attributes: &ATTR,
        },
        VertexBufferLayout {
            array_stride: size_of::<InstanceData>() as u64,
            step_mode: VertexStepMode::Instance,
            attributes: &INST,
        },
    ]
}
fn uniform(device: &Device, label: &str, size: u64) -> Buffer {
    device.create_buffer(&BufferDescriptor {
        label: Some(label),
        size,
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
fn block(binding: u32, visibility: ShaderStages) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}
fn bind_block(device: &Device, layout: &BindGroupLayout, buffer: &Buffer) -> BindGroup {
    device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout,
        entries: &[BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    })
}
// The view, both cascades and every cube face have the same uniform layout.
// They need distinct buffers because queue writes precede the render pass.
fn scene_block(device: &Device, layout: &BindGroupLayout, name: &str) -> (Buffer, BindGroup) {
    let buffer = uniform(device, name, lighting::SCENE_BYTES);
    let bind = bind_block(device, layout, &buffer);
    (buffer, bind)
}

fn attachment(device: &Device, width: u32, height: u32, format: TextureFormat, samples:u32) -> TextureView {
    device
        .create_texture(&TextureDescriptor {
            label: Some("Scene attachment"),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default())
}
fn instances(device: &Device, n: usize) -> Buffer {
    device.create_buffer(&BufferDescriptor {
        label: Some("Visible instances"),
        size: (size_of::<InstanceData>() * n) as u64,
        usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
fn upload(device: &Device, mut p: Primitive) -> Mesh {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = -lo;
    for v in &p.vertices {
        let x = v.position.into();
        lo = lo.min(x);
        hi = hi.max(x);
    }
    let center = (hi + lo) * 0.5;
    let radius = (hi - lo).length() * 0.5;
    // Preserve the original conservative culling bounds, including for skins.
    compact_vertices::compact(&mut p.vertices, &mut p.indices);
    let v = device.create_buffer_init(&util::BufferInitDescriptor {
        label: Some("Mesh vertices"),
        contents: bytemuck::cast_slice(&p.vertices),
        usage: BufferUsages::VERTEX,
    });
    let short = p.indices.iter().all(|&v| v <= u16::MAX as u32);
    let packed: Vec<u16> = if short {
        p.indices.iter().map(|&v| v as u16).collect()
    } else {
        vec![]
    };
    let i = device.create_buffer_init(&util::BufferInitDescriptor {
        label: Some("Mesh indices"),
        contents: if short {
            bytemuck::cast_slice(&packed)
        } else {
            bytemuck::cast_slice(&p.indices)
        },
        usage: BufferUsages::INDEX,
    });
    Mesh {
        v,
        i,
        fmt: if short {
            IndexFormat::Uint16
        } else {
            IndexFormat::Uint32
        },
        n: p.indices.len() as u32,
        mat: p.material,
        center,
        radius,
    }
}

impl Renderer {
    pub async fn new(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        Self::with_samples(instance,surface,width,height,1).await
    }
    /// Request four coverage samples for the forward pass. Shadows stay single-sampled.
    pub async fn with_samples(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        width: u32,
        height: u32,
        requested: u32,
    ) -> Result<Self, String> {
        Self::profiled(instance, surface, width, height, requested, false).await
    }
    pub async fn profiled(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        width: u32,
        height: u32,
        requested: u32,
        trace: bool,
    ) -> Result<Self, String> {
        Self::opened(instance, surface, width, height, requested, trace, false).await
    }
    /// Same as [`Self::new`] but requests adapter-supported block-compressed texture features.
    pub async fn with_texture_compression(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        Self::opened(instance, surface, width, height, 1, false, true).await
    }
    async fn opened(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        width: u32,
        height: u32,
        requested: u32,
        trace: bool,
        texture_compression: bool,
    ) -> Result<Self, String> {
        if !matches!(requested, 1 | 4) {
            return Err("Expected 1 or 4 samples".into());
        }
        let engine_embedded::gpu::GraphicsDevice {
            adapter,
            device,
            queue,
            format,
        } = if texture_compression {
            engine_embedded::gpu::GraphicsDevice::open_with_texture_compression(
                instance,
                surface,
                PowerPreference::default(),
            )
            .await?
        } else {
            engine_embedded::gpu::GraphicsDevice::open_profiled(
                instance,
                surface,
                PowerPreference::default(),
                trace,
            )
            .await?
        };
        let backend = format!("{:?}", adapter.get_info().backend);
        let flags=|f:TextureFormat| if adapter.get_info().backend==Backend::BrowserWebGpu {
            f.guaranteed_format_features(device.features()).flags
        }else{adapter.get_texture_format_features(f).flags};
        let samples=if requested==4 && flags(format).contains(TextureFormatFeatureFlags::MULTISAMPLE_X4 | TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE)
            && flags(TextureFormat::Depth24Plus).contains(TextureFormatFeatureFlags::MULTISAMPLE_X4){4}else{1};
        device.push_error_scope(ErrorFilter::Validation);
        let camera_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Scene"),
            entries: &[block(0, ShaderStages::VERTEX_FRAGMENT)],
        });
        let skin_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Skin"),
            entries: &[block(0, ShaderStages::VERTEX)],
        });
        let mut entries = vec![block(0, ShaderStages::FRAGMENT)];
        for binding in 1..=3 {
            entries.push(BindGroupLayoutEntry {
                binding,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
        }
        for binding in 4..=6 {
            entries.push(BindGroupLayoutEntry {
                binding,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Sampler(SamplerBindingType::Filtering),
                count: None,
            });
        }
        let mats = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Material"),
            entries: &entries,
        });
        let source = format!("{}\n{}", engine_embedded::environment::WGSL, include_str!("shader.wgsl"));
        let shader = device.create_shader_module(engine_embedded::gpu::shadow_shader(&source));
        let shadow = Shadow::new(&device, &camera_layout, &mats, &skin_layout, &shader);
        let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[&camera_layout, &mats, &skin_layout, &shadow.layout],
            push_constant_ranges: &[],
        });
        let mut pipelines = Vec::new();
        for blend in [false, true] {
            for double in [false, true] {
                pipelines.push(device.create_render_pipeline(&RenderPipelineDescriptor {
                    label: Some("Forward material"),
                    layout: Some(&layout),
                    vertex: VertexState {
                        module: &shader,
                        entry_point: Some("vs"),
                        compilation_options: Default::default(),
                        buffers: &vertex_layouts(),
                    },
                    fragment: Some(FragmentState {
                        module: &shader,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(ColorTargetState {
                            format,
                            blend: blend.then_some(BlendState::ALPHA_BLENDING),
                            write_mask: ColorWrites::ALL,
                        })],
                    }),
                    primitive: PrimitiveState {
                        cull_mode: if double { None } else { Some(Face::Back) },
                        ..Default::default()
                    },
                    depth_stencil: Some(DepthStencilState {
                        format: TextureFormat::Depth24Plus,
                        depth_write_enabled: !blend,
                        depth_compare: CompareFunction::LessEqual,
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: MultisampleState {count:samples,..Default::default()},
                    multiview: None,
                    cache: None,
                }));
            }
        }
        let (ub, bind) = scene_block(&device, &camera_layout, "Scene matrices");
        let skin = uniform(&device, "Skin palette", 4096);
        let bones = bind_block(&device, &skin_layout, &skin);
        let sampler = device.create_sampler(&SamplerDescriptor {
            address_mode_u: AddressMode::Repeat,
            address_mode_v: AddressMode::Repeat,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        let (white, _) = texture::upload(
            &device,
            &queue,
            &asset::Image {
                width: 1,
                height: 1,
                rgba: vec![255; 4],
            },
            false,
            false,
        );
        let (width, height) = (width.max(1), height.max(1));
        let ds = attachment(&device,width,height,TextureFormat::Depth24Plus,samples);
        let multisampled=(samples>1).then(||attachment(&device,width,height,format,samples));
        let buf = instances(&device, 1);
        // sRGB attachments convert linear clear values in hardware. A plain
        // UNORM canvas receives the encoded display values used by our fragment shader.
        let display = |linear: f64| {
            if format.is_srgb() {
                linear
            } else if linear <= 0.0031308 {
                12.92 * linear
            } else {
                1.055 * linear.powf(1. / 2.4) - 0.055
            }
        };
        let clear_color = Color {
            r: display(0.034),
            g: display(0.052),
            b: display(0.079),
            a: 1.,
        };
        let r = Self {
            timer: gpu_time::Timer::new(&device, &queue),
            device,
            queue,
            backend,
            format,
            clear_color,
            camera: (ub, bind),
            reflections: true,
            lightmap_enabled: true,
            lightmap:vec![],
            camera_layout,
            debug_lines: Default::default(),
            mats,
            skin_layout,
            palettes: vec![(skin, bones)],
            sampler,
            white,
            shadow,
            near_shadow_radius: None,
            near_shadow_extent: None,
            near_shadow_globals: None,
            shadow_cascade_tiles: 0,
            local_shadow_light: None,
            local_shadow_globals: None,
            crowd: Default::default(),
            points:Default::default(),
            reaches:Default::default(),
            palette_cache: Vec::new(),
            palette_upload_bytes: 0,
            pose_scratch: Default::default(),
            pipelines,
            last_draws: 0,
            last_instances: 0,
            last_triangles: 0,
            models: Default::default(),
            costs: Vec::new(),
            instances: buf,
            cap: 1,
            exposure: Default::default(),
            instance_cache: Vec::new(),
            direct_light_receiver_overrides: HashMap::new(),
            incremental_uploads: true,
            upload_bytes: 0,
            asset_input_total: 0,
            asset_geometry_texture_total: 0,
            depth: ds,
            depth_attachment_store: false,
            samples,
            multisampled,
            width,
            height,
        };
        if let Some(error) = r.device.pop_error_scope().await {
            return Err(error.to_string());
        }
        Ok(r)
    }
    fn ensure_primitive(&mut self, key: &str) {
        if self.models.contains_key(key) {
            return;
        }
        let primitive = match key {
            "box" => shape::cube(),
            "sphere" => shape::sphere(),
            _ => return,
        };
        let m = Material {
            metallic: 0.,
            ..Default::default()
        };
        let material = self.make_material(m, &HashMap::new(), &HashMap::new());
        let mesh = upload(&self.device, primitive);
        self.models.insert(
            key.into(),
            Model {
                cost_slot: usize::MAX,
                rigid_bounds: Default::default(),
                texture_bytes: 0,
                meshes: vec![mesh],
                mats: vec![material],
                skeleton: None,
            },
        );
    }
    fn make_material(
        &self,
        m: Material,
        textures: &HashMap<(usize, bool), TextureView>,
        samplers: &HashMap<texture::Sampling, Sampler>,
    ) -> SurfaceMaterial {
        let data = m.uniform_data();
        let u = self.device.create_buffer_init(&util::BufferInitDescriptor {
            label: Some("Material parameters"),
            contents: bytemuck::cast_slice(&data),
            usage: BufferUsages::UNIFORM,
        });
        let mut entries = vec![BindGroupEntry {
            binding: 0,
            resource: u.as_entire_binding(),
        }];
        for (i, (map, srgb)) in [(m.base, true), (m.mr, false), (m.normal, false)]
            .into_iter()
            .enumerate()
        {
            let view = map
                .and_then(|t| textures.get(&(t.image, srgb)))
                .unwrap_or(&self.white);
            let sampler = map
                .and_then(|t| samplers.get(&t.sampling))
                .unwrap_or(&self.sampler);
            entries.push(BindGroupEntry {
                binding: 1 + i as u32,
                resource: BindingResource::TextureView(view),
            });
            entries.push(BindGroupEntry {
                binding: 4 + i as u32,
                resource: BindingResource::Sampler(sampler),
            });
        }
        SurfaceMaterial {
            bind: self.device.create_bind_group(&BindGroupDescriptor {
                label: Some("Material"),
                layout: &self.mats,
                entries: &entries,
            }),
            mode: 2 * (m.blend as usize) + m.double_sided as usize,
        }
    }
    pub fn install_glb(&mut self, key: &str, bytes: &[u8]) -> Result<(), String> {
        self.install_glb_ktx2_overrides(key, bytes, None)
    }
    /// Load a GLB, optionally substituting per-image GPU-ready KTX2 mip chains.
    ///
    /// `ktx2_by_image` maps glTF image indices to prioritized `(format, bytes)` pairs.
    /// See [`texture::upload_material_image`] for validation and fallback rules.
    pub fn install_glb_ktx2_overrides(
        &mut self,
        key: &str,
        bytes: &[u8],
        ktx2_by_image: Option<&HashMap<usize, &[(compressed_texture::CompressedFormat, &[u8])]>>,
    ) -> Result<(), String> {
        let mut marked=Vec::new();
        let asset = Asset::load_marked(bytes,&mut marked)?;
        let rigid_bounds=rigid_bounds::Bounds::build(&asset,&marked);
        let mut image_usage = HashMap::<(usize, bool), bool>::new();
        let mut samplers = HashMap::new();
        for m in &asset.materials {
            for (map, srgb) in [(m.base, true), (m.mr, false), (m.normal, false)] {
                if let Some(map) = map {
                    *image_usage.entry((map.image, srgb)).or_default() |= map.sampling.use_mips;
                    samplers
                        .entry(map.sampling)
                        .or_insert_with(|| map.sampling.create(&self.device));
                }
            }
        }
        let mut texture_bytes = 0;
        let mut textures = HashMap::new();
        for ((index, srgb), mips) in image_usage {
            let image = &asset.images[index];
            let variants = ktx2_by_image.and_then(|m| m.get(&index).copied());
            let (view, bytes) = texture::upload_material_image(
                &self.device,
                &self.queue,
                image,
                srgb,
                mips,
                variants,
            )?;
            textures.insert((index, srgb), view);
            texture_bytes += bytes;
        }
        let mats = asset
            .materials
            .into_iter()
            .map(|m| self.make_material(m, &textures, &samplers))
            .collect();
        let meshes: Vec<Mesh> = asset
            .primitives
            .into_iter()
            .map(|p| upload(&self.device, p))
            .collect();
        self.crowd.invalidate(key);
        self.asset_input_total += bytes.len() as u64;
        self.asset_geometry_texture_total += texture_bytes
            + meshes.iter().map(|m| m.v.size() + m.i.size()).sum::<u64>();
        self.models.insert(
            key.into(),
            Model {
                cost_slot: usize::MAX,
                rigid_bounds,
                texture_bytes,
                meshes,
                mats,
                skeleton: Some(asset.skeleton),
            },
        );
        Ok(())
    }
    pub fn unload_glb(&mut self, key: &str) {
        if key != "box" && key != "sphere" {
            self.crowd.invalidate(key);
            self.models.remove(key);
        }
    }
    /// On-demand per-model attribution. The shared white texture and instance/skin
    /// buffers are accounted for separately in stats().
    pub fn resource_stats(&self) -> serde_json::Value {
        let mut assets = std::collections::BTreeMap::new();
        for (key, model) in &self.models {
            let vertices: u64 = model.meshes.iter().map(|m| m.v.size()).sum();
            let indices: u64 = model.meshes.iter().map(|m| m.i.size()).sum();
            assets.insert(key, serde_json::json!({
                "frame":self.costs.get(model.cost_slot).unwrap_or(&ModelCost::default()),
                "vertexBytes": vertices, "indexBytes": indices, "materialTextureBytes": model.texture_bytes,
                "meshes":model.meshes.len(),"materials":model.mats.len(),
                "triangles":model.meshes.iter().map(|m|u64::from(m.n)/3).sum::<u64>(),
                "skinJoints":model.skeleton.as_ref().map_or(0,|s|s.skins.iter().map(|skin|skin.joints.len()).sum::<usize>()),
            }));
        }
        serde_json::json!({"models": assets, "instanceCacheCpuCapacityBytes":
            self.instance_cache.capacity() * size_of::<InstanceData>()})
    }
    /// Label the next profiled draw so asynchronous results retain their origin.
    pub fn tag_gpu_frame(&mut self, frame: u32, tick: f64, district: Option<String>) {
        if let Some(timer) = &mut self.timer {
            timer.tag(frame, tick, district)
        }
    }
    pub fn gpu_report(&mut self) -> Option<serde_json::Value> {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = self.device.poll(PollType::Poll);
        self.timer.as_mut().map(gpu_time::Timer::report)
    }
    /// API-requested buffer bytes and texture payloads; process and driver overhead are separate.
    pub fn stats(&self) -> serde_json::Value {
        let meshes = self.models.values().flat_map(|m| &m.meshes);
        let vb: u64 = meshes.clone().map(|m| m.v.size()).sum();
        let ib: u64 = meshes.clone().map(|m| m.i.size()).sum();
        let textures: u64 = 4 + self.models.values().map(|m| m.texture_bytes).sum::<u64>();
        serde_json::json!({"backend":self.backend,"width":self.width,"height":self.height,
            "samples":self.samples,"extraAttachmentBytesEstimate":if self.samples>1 {self.width as u64*self.height as u64*4*(2*self.samples as u64-1)}else{0},
            "reflectionBytes":self.shadow.cube.bytes(),"reflectionActive":self.shadow.cube.first.source.is_some(),"reflectionCount":usize::from(self.shadow.cube.first.source.is_some())+usize::from(self.shadow.cube.second.is_some()),"lightmapCount":self.lightmap.len(),"lightmapTexels":self.lightmap.iter().map(|m|m.pixels.len()).sum::<usize>(),"lightmapUniformCapacityBytes":lighting::LIGHTMAP_BYTES,
            "physicsDebugLines":self.debug_lines.len(), "assetInputBytesTotal":self.asset_input_total, "assetGeometryTextureBytesTotal":self.asset_geometry_texture_total,
            "modelCount":self.models.len(),"meshCount":meshes.count(),"vertexBytes":vb,"indexBytes":ib,
            "materialTextureBytes":textures,"instanceBufferBytes":self.instances.size(),"instanceUploadBytes":self.upload_bytes,"incrementalUploads":self.incremental_uploads,"skinUniformBytes":self.palettes.len()*4096,
            "appliedReaches":self.reaches.applied,"skippedReaches":self.reaches.skipped,
            "approachSamples":self.crowd.approach_samples,"contactSamples":self.crowd.contact_samples,"sampledActors":self.crowd.sampled,"reusedActors":self.crowd.reused,
            "shadowActors":if self.shadow.enabled {self.crowd.shadowed}else{0},
            "poseCacheBytes":self.crowd.bytes(),"paletteUploadBytes":self.palette_upload_bytes,
            "shadowPixels":if self.shadow.enabled {1024*1024}else{1},"shadowCascadeTiles":self.shadow_cascade_tiles,"shadowLocalFaces":if self.local_shadow_globals.is_some(){6}else{0},"depthPixels":self.width as u64*self.height as u64,"drawCalls":self.last_draws,"visibleInstances":self.last_instances,"triangles":self.last_triangles})
    }
    pub fn set_physics_debug(
        &mut self,
        snapshot: Option<&engine_core::PhysicsDebugSnapshot>,
    ) -> Result<(), String> {
        if let Some(snapshot) = snapshot {
            self.debug_lines.update(
                snapshot, &self.device, &self.queue, self.format, self.samples, &self.camera_layout,
            )
        } else {
            self.clear_physics_debug();
            Ok(())
        }
    }
    pub fn clear_physics_debug(&mut self) {
        self.debug_lines = Default::default();
    }
    pub fn set_reaches(&mut self,chains:HashMap<String,Vec<Reach>>)->Result<(),String>{self.reaches.replace(chains)}
    pub fn set_pose_points(&mut self,points:HashMap<String,PosePoint>)->Result<(),String>{self.points.replace(points)}
    pub fn pose_points(&self)->Option<&HashMap<String,Option<[f32;3]>>>{self.points.read()}
    /// Replace contact windows in render seconds. A window covers the entire outfit.
    pub fn set_pose_contacts(&mut self,windows:HashMap<String,Vec<[f32;2]>>)->Result<(),String>{
        self.crowd.contacts(windows)
    }
    /// Ease smoothed poses toward exact animation before contact. Zero disables it.
    pub fn set_pose_contact_lead(&mut self,seconds:f32)->Result<(),String>{self.crowd.lead(seconds)}
    pub fn set_pose_smoothing(&mut self,enabled:bool){self.crowd.smooth(enabled);}
    pub fn set_incremental_uploads(&mut self, enabled: bool) {
        self.incremental_uploads = enabled;
    }
    pub fn viewport(&self) -> (u32, u32) { (self.width, self.height) }
    pub fn format(&self) -> TextureFormat {
        self.format
    }
    pub fn resize(&mut self, w: u32, h: u32) {
        let lim = self.device.limits().max_texture_dimension_2d;
        let (w, h) = (w.clamp(1, lim), h.clamp(1, lim));
        if (w, h) != (self.width, self.height) {
            self.depth = attachment(&self.device,w,h,TextureFormat::Depth24Plus,self.samples);
            self.multisampled=(self.samples>1).then(||attachment(&self.device,w,h,self.format,self.samples));
            self.width = w;
            self.height = h;
        }
    }
    pub fn configure(&self, surface: &Surface<'_>) {
        surface.configure(
            &self.device,
            &SurfaceConfiguration {
                usage: TextureUsages::RENDER_ATTACHMENT,
                format: self.format,
                width: self.width,
                height: self.height,
                present_mode: PresentMode::Fifo,
                desired_maximum_frame_latency: 2,
                alpha_mode: CompositeAlphaMode::Auto,
                view_formats: vec![],
            },
        )
    }
    pub fn render_surface(
        &mut self,
        s: &Surface<'_>,
        frame: &Frame,
        time: f32,
    ) -> Result<(), String> {
        self.render_surface_with_overlay(s, frame, time, |_, _| Ok(()))
    }
    /// Draw additional content into the same attachment before presentation.
    pub fn render_surface_with_overlay(
        &mut self,
        s: &Surface<'_>,
        frame: &Frame,
        time: f32,
        overlay: impl FnOnce(&Self, &TextureView) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(output) = engine_embedded::gpu::acquire(s, || self.configure(s))? else {
            return Ok(());
        };
        let view = output.texture.create_view(&Default::default());
        self.draw(&view, frame, time)?;
        overlay(self, &view)?;
        output.present();
        Ok(())
    }
    /// Only listed entities use pose LOD. A true value preserves full cadence and shadows.
    pub fn set_crowd(&mut self, actors: HashMap<String,bool>, profile:PoseProfile)->Result<(),String>{
        self.crowd.configure(actors,profile)
    }
    /// Grouped parts use the closest distance, highest priority and one sampling phase.
    pub fn set_crowd_groups(&mut self, actors:HashMap<String,bool>, groups:HashMap<String,String>,profile:PoseProfile)->Result<(),String>{
        self.crowd.configure_groups(actors,groups,profile)
    }
    pub fn set_reflections(&mut self, enabled: bool) {
        self.reflections = enabled;
    }
    /// Select one of the four point lights by index. Its six faces share the
    /// existing depth atlas with the sun when frame shadows are enabled.
    /// Pass None to restore full resolution for the sun.
    pub fn set_local_shadow_light(&mut self, index: Option<usize>) {
        self.local_shadow_light = index.filter(|i| *i < 4);
    }
    /// Opt-in near directional shadow tile radius in world units. `None` or invalid values keep a single full-scene shadow map.
    pub fn set_near_shadow_radius(&mut self, radius: Option<f32>) {
        self.set_shadow_focus(radius, None);
    }
    /// Focus the near sun tile on the camera target. Optional world-space half
    /// extent bounds its depth fit for scenes with a distant backdrop. Choose
    /// enough room for tall off-camera casters. The far tile is unaffected.
    pub fn set_shadow_focus(&mut self, radius: Option<f32>, extent: Option<f32>) {
        self.near_shadow_extent = cascades::valid_near_shadow_radius(extent);
        self.near_shadow_radius = cascades::valid_near_shadow_radius(radius);
        // Each tile needs distinct bindings. Both passes execute after queue writes.
        if self.near_shadow_radius.is_some() {
            self.near_shadow_globals.get_or_insert_with(|| {
                scene_block(&self.device, &self.camera_layout, "Near shadow scene")
            });
        } else {
            self.near_shadow_globals = None;
        }
    }
    pub fn set_lightmap_enabled(&mut self,enabled:bool){self.lightmap_enabled=enabled;}
    /// Opt-in mask of which direct lamps illuminate a frame entity (bits [`DIRECT_LIGHT_RECEIVER_*`]).
    /// Indirect / ambient and cast shadows for other objects are unchanged.
    pub fn set_direct_light_receiver_mask(
        &mut self,
        entity_id: &str,
        mask: u8,
    ) -> Result<(), String> {
        if entity_id.is_empty() {
            return Err("direct light receiver override requires a non-empty entity id".into());
        }
        if mask > DIRECT_LIGHT_RECEIVER_MASK_ALL {
            return Err(format!(
                "direct light receiver mask must be at most {DIRECT_LIGHT_RECEIVER_MASK_ALL}, got {mask}"
            ));
        }
        self.direct_light_receiver_overrides
            .insert(entity_id.to_string(), mask);
        Ok(())
    }
    /// Remove a per-entity direct lighting mask; the entity receives all direct lamps again.
    pub fn clear_direct_light_receiver_mask(&mut self, entity_id: &str) {
        self.direct_light_receiver_overrides.remove(entity_id);
    }
    pub fn clear_direct_light_receiver_masks(&mut self) {
        self.direct_light_receiver_overrides.clear();
    }
    pub fn reset_exposure(&mut self) {
        self.exposure = Default::default();
    }
    /// Per-frame pose graph overrides keyed by entity id. Each entry must reference a visible
    /// frame entity whose loaded model includes a skeleton matching the graph.
    pub fn validate_pose_graphs(
        &self,
        frame: &Frame,
        pose_graphs: &HashMap<&str, &asset::pose_graph::PoseGraph>,
    ) -> Result<(), String> {
        for (&id, graph) in pose_graphs {
            let Some(entity) = frame.entities.iter().find(|e| e.id == id) else {
                return Err(format!("Pose graph override references unknown entity: {id}"));
            };
            if !entity.visible {
                return Err(format!("Pose graph override entity is not visible: {id}"));
            }
            let key = entity
                .asset
                .as_deref()
                .or(entity.shape.as_deref())
                .unwrap_or("box");
            if key == "none" {
                return Err(format!("Pose graph override entity has no renderable: {id}"));
            }
            let Some(model) = self.models.get(key) else {
                return Err(format!("Pose graph override model is not loaded: {key}"));
            };
            let Some(sk) = &model.skeleton else {
                return Err(format!("Pose graph override requires a skinned model: {id}"));
            };
            graph.validate(sk)?;
        }
        Ok(())
    }

    pub fn draw(&mut self, view: &TextureView, frame: &Frame, time: f32) -> Result<(), String> {
        self.draw_with_pose_graphs(view, frame, time, None)
    }

    pub fn draw_with_pose_graphs(
        &mut self,
        view: &TextureView,
        frame: &Frame,
        time: f32,
        pose_graphs: Option<&HashMap<&str, &asset::pose_graph::PoseGraph>>,
    ) -> Result<(), String> {
        if let Some(graphs) = pose_graphs {
            self.validate_pose_graphs(frame, graphs)?;
        }
        self.points.begin();
        self.reaches.begin(&frame.entities);
        let cam = &frame.camera;
        let eye = Vec3::from(cam.eye);
        let target = Vec3::from(cam.target);
        let dir = (target - eye).try_normalize().unwrap_or(-Vec3::Z);
        let up = if dir.y.abs() > 0.999 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let aspect = self.width as f32 / self.height as f32;
        let proj = cam.projection_matrix(aspect);
        let clip = proj * Mat4::look_to_rh(eye, dir, up);
        self.shadow
            .set_enabled(&self.device, frame.lighting.shadows);
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = -lo;
        let tr = clip.transpose();
        let planes = [
            tr.w_axis + tr.x_axis,
            tr.w_axis - tr.x_axis,
            tr.w_axis + tr.y_axis,
            tr.w_axis - tr.y_axis,
            tr.z_axis,
            tr.w_axis - tr.z_axis,
        ];
        for e in frame
            .entities
            .iter()
            .filter(|e| e.visible && e.asset.is_none())
        {
            self.ensure_primitive(e.shape.as_deref().unwrap_or("box"));
        }
        let map=frame.lighting.environment.as_ref().filter(|_|self.lightmap_enabled).map(|e|e.maps()).unwrap_or_default();
        self.costs.clear();
        for model in self.models.values_mut() {
            model.cost_slot=self.costs.len();
            self.costs.push(ModelCost::default());
        }
        self.crowd.begin(time);
        if self.crowd.grouped() {
            for e in frame.entities.iter().filter(|e| e.visible) {
                if pose_graphs.is_some_and(|g| g.contains_key(e.id.as_str())) {
                    continue;
                }
                let key = e.asset.as_deref().or(e.shape.as_deref()).unwrap_or("box");
                if !self.models.get(key).is_some_and(|m| m.skeleton.is_some())
                    || Quat::from_array(e.rotation).length_squared() < 0.000001
                    || e.scale.iter().any(|x| x.abs() < 1e-10)
                {
                    continue;
                }
                self.crowd.observe(
                    &e.id,
                    key,
                    e.animation.as_deref(),
                    &e.animation_layers,
                    eye.distance(Vec3::from(e.position)),
                );
            }
        }
        let mut draws = Vec::new();
        let mut bones: Vec<(usize,Vec<Palette>)> = Vec::new();
        for e in frame.entities.iter().filter(|e| e.visible) {
            let key = e.asset.as_deref().or(e.shape.as_deref()).unwrap_or("box");
            if key == "none" {
                continue;
            }
            let Some(model) = self.models.get(key) else {
                return Err(format!("Renderable is not loaded: {key}"));
            };
            let q = Quat::from_array(e.rotation);
            if q.length_squared() < 0.000001 || e.scale.iter().any(|x| x.abs() < 1e-10) {
                continue;
            }
            let world = Mat4::from_scale_rotation_translation(
                e.scale.into(),
                q.normalize(),
                e.position.into(),
            );
            let atlas=map.iter().position(|m|m.receiver.as_deref()==Some(e.id.as_str()))
                .map_or(0.,|i|(i+1) as f32);
            let direct_light_mask = self
                .direct_light_receiver_overrides
                .get(e.id.as_str())
                .copied()
                .unwrap_or(DIRECT_LIGHT_RECEIVER_MASK_ALL) as f32;
            let (mut forward_entity,mut shadow_entity)=(false,false);
            let mut append = |index: usize, matrix: Mat4, palette: usize, casts_shadow:bool, bounds:Option<(Vec3,Vec3)>| {
                let mesh = &model.meshes[index];
                let center = matrix.transform_point3(mesh.center);
                // Transform the local bounding sphere into a conservative world-space box.
                let spread = (matrix.x_axis.truncate().abs()
                    + matrix.y_axis.truncate().abs()
                    + matrix.z_axis.truncate().abs())
                    * mesh.radius;
                let visible = palette != 0
                    || planes
                        .iter()
                        .all(|p| p.dot(center.extend(1.)) + p.truncate().abs().dot(spread) >= 0.);
                if !visible && !(self.shadow.enabled && casts_shadow) {
                    return;
                }
                if casts_shadow {
                    let (min,max)=bounds.unwrap_or((center-spread,center+spread));
                    lo = lo.min(min);
                    hi = hi.max(max);
                }
                forward_entity |= visible;
                shadow_entity |= self.shadow.enabled && casts_shadow && model.mats[mesh.mat].mode < 2;
                draws.push(Draw {
                    atlas,
                    direct_light_mask,
                    model,
                    mesh: index,
                    matrix,
                    color: e.color,
                    depth: (center - eye).dot(dir),
                    palette,
                    visible,
                    casts_shadow,
                });
            };
            if let Some(sk) = &model.skeleton {
                let graph_override =
                    pose_graphs.and_then(|maps| maps.get(e.id.as_str()).copied());
                let mut crowd_group: Option<&mut Vec<usize>> = None;
                let (poses, casts_shadow) = if let Some(graph) = graph_override {
                    let matrices = graph.evaluate_into(&mut self.pose_scratch, sk)?;
                    let poses = self.reaches.apply(&e.id, world, sk, matrices);
                    (poses, true)
                } else {
                    let (poses, casts_shadow, group_slots) = self.crowd.evaluate(
                        &mut self.pose_scratch,
                        &e.id,
                        key,
                        sk,
                        e.animation.as_deref(),
                        &e.animation_layers,
                        time,
                        eye.distance(Vec3::from(e.position)),
                    )?;
                    crowd_group = group_slots;
                    let poses = self.reaches.apply(&e.id, world, sk, poses);
                    (poses, casts_shadow)
                };
                self.points.record(&e.id, world, Some((poses, &sk.order)));
                for &i in &sk.order {
                    let node = sk.nodes[i];
                    if let Some(mi) = node.mesh {
                        let pose = poses[i];
                        let palette = if let Some(si) = node.skin {
                            let skin = &sk.skins[si];
                            let inverse = pose.inverse();
                            let matrices = skin
                                .joints
                                .iter()
                                .zip(&skin.inverse)
                                .map(|(&j, b)| (inverse * poses[j] * *b).to_cols_array_2d())
                                .collect();
                            let (slot, reused) = model_cost::palette_slot(
                                &mut bones,
                                crowd_group.as_deref_mut(),
                                model.cost_slot,
                                matrices,
                            );
                            if reused {
                                self.costs[model.cost_slot].palette_reuses += 1;
                            }
                            slot
                        } else {
                            0
                        };
                        for &pi in &sk.roots_meshes[mi] {
                            let bounds = node
                                .skin
                                .and_then(|si| model.rigid_bounds.world(si, pi, world, poses));
                            append(pi, world * pose, palette, casts_shadow, bounds);
                        }
                    }
                }
            } else {
                self.points.record(&e.id,world,None);
                append(0, world, 0, true,None);
            }
            let cost=&mut self.costs[model.cost_slot];
            cost.forward.entities+=usize::from(forward_entity);
            cost.shadow.entities+=usize::from(shadow_entity);
        }
        self.crowd.finish();
        let reflection = frame.lighting.environment.as_ref()
            .filter(|_| self.reflections)
            .map(|e| e.probes()).unwrap_or_default();
        self.shadow.reflection(&self.device, &self.queue, reflection)?;
        if self.lightmap.as_slice()!=map {
            let data=lighting::lightmap_data(map)?;
            self.queue.write_buffer(&self.shadow.lightmaps,0,bytemuck::cast_slice(&data));
            self.lightmap=map.to_vec();
        }
        let local_views = if self.shadow.enabled {
            local_shadow::plan(&frame.lighting.points, self.local_shadow_light)
        } else {
            None
        };
        if local_views.is_some() {
            self.local_shadow_globals.get_or_insert_with(|| std::array::from_fn(|_| {
                scene_block(&self.device, &self.camera_layout, "Point shadow face")
            }));
        } else {
            self.local_shadow_globals = None;
        }
        let mut shadow_views = cascades::plan_with_extent(
            &frame.lighting,
            self.near_shadow_radius,
            target,
            lo,
            hi,
            self.near_shadow_extent,
        );
        if local_views.is_some() {
            shadow_views.local_light = self.local_shadow_light;
        }
        self.shadow_cascade_tiles = if self.shadow.enabled {
            cascades::cascade_tile_count(&shadow_views)
        } else {
            0
        };
        let mut globals = frame
            .lighting
            .globals(clip, eye, !self.format.is_srgb(), &shadow_views);
        if let Some(env) = &frame.lighting.environment {
            let offset = globals.len() - engine_embedded::environment::UNIFORM_FLOATS;
            let block = &mut globals[offset..];
            block[3] = self.exposure.update(time, block[3].log2(), env.adaptation_seconds);
            env.write_contacts(block, |id| {
                frame.entities.iter().find(|e| e.visible && e.id == id).map(|e| e.position)
            });
        } else {
            self.exposure = Default::default();
        }
        self.queue
            .write_buffer(&self.camera.0, 0, bytemuck::cast_slice(&globals));
        let key = |d: &Draw| {
            let m = &d.model.meshes[d.mesh];
            (
                d.model.mats[m.mat].mode,
                d.model as *const Model as usize,
                d.mesh,
                d.palette,
                d.visible,
                d.casts_shadow,
            )
        };
        draws.sort_by(|a, b| {
            let ka = key(a);
            let kb = key(b);
            if ka.0 >= 2 && kb.0 >= 2 {
                b.depth.total_cmp(&a.depth)
            } else {
                ka.cmp(&kb)
            }
        });
        if draws.len() > self.cap {
            self.cap = draws.len().next_power_of_two();
            self.instances = instances(&self.device, self.cap);
            self.instance_cache.clear();
        }
        self.instance_cache.truncate(draws.len());
        // Track the sorted GPU slots so a visibility or transparency reorder also invalidates them.
        // Coalesce short gaps and cap queue submissions for heavily fragmented updates.
        let mut ranges = [(0usize, 0usize); 8];
        let mut count = 0;
        let mut first = draws.len();
        let mut end = 0;
        for (slot, draw) in draws.iter().enumerate() {
            if self.incremental_uploads && self.instance_cache.get(slot).is_some_and(|prior|
                prior.model == draw.matrix.to_cols_array_2d() && prior.color == draw.color && prior.norm[0][3]==draw.atlas && prior.norm[1][3]==draw.direct_light_mask
            ) {
                continue;
            }
            let mut instance = InstanceData::new(draw.matrix, draw.color);
            // The normal matrix uses xyz only. Store the one-based atlas slot in padding.
            instance.norm[0][3]=draw.atlas;
            instance.norm[1][3]=draw.direct_light_mask;
            if slot == self.instance_cache.len() {
                self.instance_cache.push(instance);
            } else {
                self.instance_cache[slot] = instance;
            }
            if end > first && slot - end >= 8 && count < ranges.len() - 1 {
                ranges[count] = (first, end);
                count += 1;
                first = slot;
            }
            first = first.min(slot);
            end = slot + 1;
        }
        self.upload_bytes = 0;
        if first < end {
            ranges[count] = (first, end);
            count += 1;
        }
        for &(first, end) in &ranges[..count] {
            let bytes = bytemuck::cast_slice(&self.instance_cache[first..end]);
            self.queue.write_buffer(&self.instances, (first * size_of::<InstanceData>()) as u64, bytes);
            self.upload_bytes += bytes.len();
        }
        self.palette_upload_bytes=0;
        self.palette_cache.resize_with(bones.len(),Vec::new);
        for (i, (slot,p)) in bones.iter().enumerate() {
            self.costs[*slot].palettes+=1;
            if self.palettes.len() <= i + 1 {
                let u = uniform(&self.device, "Animated skin", 4096);
                let b = bind_block(&self.device, &self.skin_layout, &u);
                self.palettes.push((u, b));
            }
            // Compare actual slot contents, including after a reorder or rig replacement.
            if !self.incremental_uploads || self.palette_cache[i]!=*p {
                let bytes=bytemuck::cast_slice(p);
                self.queue.write_buffer(&self.palettes[i+1].0,0,bytes);
                self.palette_upload_bytes+=bytes.len();
                self.costs[*slot].palette_upload_bytes+=bytes.len();
                self.palette_cache[i].clone_from(p);
            }
        }
        self.palettes.truncate(1 + bones.len());
        self.last_draws = 0;
        self.last_instances = draws.iter().filter(|d| d.visible).count();
        self.last_triangles = 0;
        let timing = self
            .timer
            .as_mut()
            .and_then(|t| t.begin(self.shadow.enabled));
        let mut encoder = self.device.create_command_encoder(&Default::default());
        if self.shadow.enabled {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("Shadow atlas"),
                color_attachments: &[],
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &self.shadow.view,
                    depth_ops: Some(Operations {
                        load: LoadOp::Clear(1.),
                        store: StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: timing.map(|_| self.timer.as_ref().unwrap().writes(0)),
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.shadow.pipeline);

            let side = cascades::SHADOW_MAP_SIDE as f32;
            let tile = side * cascades::TILE_WIDTH;
            let mut draw_tile = |(buffer, bind): &(Buffer, BindGroup), light_vp, x, y, width, height, cull: bool| {
                let shadow_globals = frame.lighting.globals(light_vp, eye, false, &shadow_views);
                self.queue.write_buffer(buffer, 0, bytemuck::cast_slice(&shadow_globals));
                pass.set_bind_group(0, bind, &[]);
                pass.set_viewport(x, y, width, height, 0., 1.);
                let mut start = 0;
                while start < draws.len() {
                    let d = &draws[start];
                    let k = key(d);
                    let mut end = start + 1;
                    while end < draws.len() && key(&draws[end]) == k {
                        end += 1;
                    }
                    if k.0 < 2 && d.casts_shadow {
                        let mesh = &d.model.meshes[d.mesh];
                        // Instance groups share a draw. Discard only if all rigid
                        // casters miss this tile, never on camera visibility.
                        if cull && d.palette == 0 && !draws[start..end].iter().any(|item| {
                            cascades::intersects_tile(light_vp * item.matrix, mesh.center, mesh.radius)
                        }) {
                            start = end;
                            continue;
                        }
                        let mat = &d.model.mats[mesh.mat];
                        pass.set_bind_group(1, &mat.bind, &[]);
                        pass.set_bind_group(2, &self.palettes[d.palette].1, &[]);
                        pass.set_vertex_buffer(0, mesh.v.slice(..));
                        pass.set_vertex_buffer(
                            1,
                            self.instances.slice(
                                (start * size_of::<InstanceData>()) as u64
                                    ..(end * size_of::<InstanceData>()) as u64,
                            ),
                        );
                        pass.set_index_buffer(mesh.i.slice(..), mesh.fmt);
                        pass.draw_indexed(0..mesh.n, 0, 0..(end - start) as u32);
                        self.costs[d.model.cost_slot].shadow.submit(mesh.n, end - start);
                        self.last_draws += 1;
                        self.last_triangles += (mesh.n as u64 / 3) * (end - start) as u64;
                    }
                    start = end;
                }
            };
            let sun_height = if local_views.is_some() { side * 0.5 } else { side };
            if let Some(near) = &self.near_shadow_globals {
                draw_tile(near, shadow_views.near, 0., 0., tile, sun_height, true);
                draw_tile(&self.shadow.globals, shadow_views.far, tile, 0., tile, sun_height, false);
            } else {
                draw_tile(&self.shadow.globals, shadow_views.far, 0., 0., side, sun_height, false);
            }
            if let (Some(views), Some(bindings)) = (local_views, &self.local_shadow_globals) {
                let face = side * 0.25;
                for (i, (view, binding)) in views.into_iter().zip(bindings).enumerate() {
                    let x = (i % 4) as f32 * face;
                    let y = sun_height + (i / 4) as f32 * face;
                    draw_tile(binding, view, x, y, face, face, false);
                }
            }
        }
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("Forward scene"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view:self.multisampled.as_ref().unwrap_or(view),
                    depth_slice: None,
                    resolve_target:self.multisampled.as_ref().map(|_|view),
                    ops: Operations {
                        load: LoadOp::Clear(self.clear_color),
                        store: if self.samples>1 {StoreOp::Discard}else{StoreOp::Store},
                    },
                })],
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &self.depth,
                    depth_ops: Some(Operations {
                        load: LoadOp::Clear(1.),
                        store: if self.depth_attachment_store {
                            StoreOp::Store
                        } else {
                            StoreOp::Discard
                        },
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: timing.map(|_| self.timer.as_ref().unwrap().writes(2)),
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, &self.camera.1, &[]);
            pass.set_bind_group(3, &self.shadow.bind, &[]);
            let stride = size_of::<InstanceData>() as u64;
            let mut start = 0;
            while start < draws.len() {
                let d = &draws[start];
                let k = key(d);
                let mut end = start + 1;
                while end < draws.len() && key(&draws[end]) == k {
                    end += 1;
                }
                if !d.visible {
                    start = end;
                    continue;
                }
                let mesh = &d.model.meshes[d.mesh];
                self.costs[d.model.cost_slot].forward.submit(mesh.n,end-start);
                self.last_draws += 1;
                self.last_triangles += (mesh.n as u64 / 3) * (end - start) as u64;
                let mat = &d.model.mats[mesh.mat];
                pass.set_pipeline(&self.pipelines[mat.mode]);
                pass.set_bind_group(1, &mat.bind, &[]);
                pass.set_bind_group(2, &self.palettes[d.palette].1, &[]);
                pass.set_vertex_buffer(0, mesh.v.slice(..));
                pass.set_vertex_buffer(
                    1,
                    self.instances
                        .slice(start as u64 * stride..end as u64 * stride),
                );
                pass.set_index_buffer(mesh.i.slice(..), mesh.fmt);
                pass.draw_indexed(0..mesh.n, 0, 0..(end - start) as u32);
                start = end;
            }
            if self.debug_lines.len() != 0 {
                self.debug_lines.draw(&mut pass, &self.camera.1);
                self.last_draws += 1;
            }
        }
        if let Some(i) = timing {
            self.timer.as_ref().unwrap().resolve(i, &mut encoder)
        }
        self.queue.submit(Some(encoder.finish()));
        if let Some(i) = timing {
            self.timer.as_ref().unwrap().submitted(i)
        }
        self.points.finish();
        Ok(())
    }
}

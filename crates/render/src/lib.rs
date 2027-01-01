//! Shared indexed forward renderer used by browser and native hosts.
pub mod asset;
pub mod scene_buffer;
pub mod procedural;
pub mod decal;
pub mod solid_grid;
pub mod view_target;
mod presentation;
pub mod post_process;
pub mod ambient_occlusion;
pub mod screen_effect;
pub mod morph;
pub mod compressed_texture;
mod crowd_quality;
mod mesh_page;
mod mesh_bounds;
mod depth_batch;
mod static_shadow;
mod forward_order;
use depth_batch::Depth;
mod page_atlas;
mod pose_points;
mod reach;
pub use reach::Reach;
pub use pose_points::PosePoint;
mod model_cost;
mod compact_vertices;
mod geometry_lod;
mod cluster_lod;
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
mod scene_upload;
pub use scene_upload::SceneUpload;
use asset::{Asset, Material, Primitive, Skeleton, Vertex};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec3};
pub use lighting::{Lighting, PointLight, pack_contact_cutouts};
pub use engine_embedded::environment::ReflectionProbe;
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
/// Opt-in shadow-only caster. Dimensions are entity-local and receive the entity transform.
#[derive(Clone, Debug, PartialEq)]
pub enum ShadowCasterProxy {
    /// Conservative box. `half_extents` are local half-sizes on XYZ.
    Box { half_extents: [f32; 3] },
    /// Wheel cylinder along local X.
    Wheel { radius: f32, half_width: f32 },
    /// Tapered multi-section body hull. Length is local Z, width X, height Y.
    Hull { half_extents: [f32; 3] },
    /// Hull plus four wheel cylinders in entity-local space.
    Car {
        hull: [f32; 3],
        wheel_radius: f32,
        wheel_half_width: f32,
        hubs: [[f32; 3]; 4],
    },
    /// Suppress shadow casting. Forward colour and shadow receiving stay intact.
    Disabled,
}
impl ShadowCasterProxy {
    fn positive(values: &[f32]) -> bool {
        values.iter().all(|v| v.is_finite() && *v > 0.)
    }
    fn validate(&self) -> Result<(), String> {
        let ok = match self {
            Self::Box { half_extents } | Self::Hull { half_extents } => Self::positive(half_extents),
            Self::Wheel { radius, half_width } => Self::positive(&[*radius, *half_width]),
            Self::Car {
                hull,
                wheel_radius,
                wheel_half_width,
                hubs,
            } => {
                Self::positive(hull)
                    && Self::positive(&[*wheel_radius, *wheel_half_width])
                    && hubs.iter().flatten().all(|v| v.is_finite())
            }
            Self::Disabled => true,
        };
        if ok {
            Ok(())
        } else {
            Err("shadow caster proxy dimensions must be finite and positive".into())
        }
    }
    fn cache_key(&self) -> ShadowProxyKey {
        fn bits3(v: [f32; 3]) -> [u32; 3] {
            v.map(f32::to_bits)
        }
        match *self {
            Self::Box { half_extents } => ShadowProxyKey::Box(bits3(half_extents)),
            Self::Wheel { radius, half_width } => ShadowProxyKey::Wheel {
                radius: radius.to_bits(),
                half_width: half_width.to_bits(),
            },
            Self::Hull { half_extents } => ShadowProxyKey::Hull(bits3(half_extents)),
            Self::Car {
                hull,
                wheel_radius,
                wheel_half_width,
                hubs,
            } => ShadowProxyKey::Car {
                hull: bits3(hull),
                wheel_radius: wheel_radius.to_bits(),
                wheel_half_width: wheel_half_width.to_bits(),
                hubs: hubs.map(bits3),
            },
            Self::Disabled => ShadowProxyKey::Disabled,
        }
    }
    fn primitive(&self) -> Primitive {
        match *self {
            Self::Box { half_extents } => shape::box_half(half_extents.into()),
            Self::Wheel { radius, half_width } => shape::cylinder_x(radius, half_width, 10),
            Self::Hull { half_extents } => shape::hull(half_extents.into()),
            Self::Car {
                hull,
                wheel_radius,
                wheel_half_width,
                hubs,
            } => shape::car(
                hull.into(),
                wheel_radius,
                wheel_half_width,
                hubs.map(Vec3::from),
            ),
            Self::Disabled => unreachable!("Disabled casters do not allocate a model"),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ShadowProxyKey {
    Box([u32; 3]),
    Wheel { radius: u32, half_width: u32 },
    Hull([u32; 3]),
    Car {
        hull: [u32; 3],
        wheel_radius: u32,
        wheel_half_width: u32,
        hubs: [[u32; 3]; 4],
    },
    Disabled,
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
    half: Vec3,
    depth: Depth,
    lod: Option<Box<geometry_lod::Levels>>,
    v: Buffer,
    i: Buffer,
    fmt: IndexFormat,
    n: u32,
    mat: usize,
    center: Vec3,
    radius: f32,
}
struct MaterialTargetSource {
    params: Buffer,
    mr_view: TextureView,
    mr_sampler: Sampler,
    normal_view: TextureView,
    normal_sampler: Sampler,
    paged: bool,
}
struct SurfaceMaterial {
    pipeline: usize,
    opaque_depth: bool,
    shadow_receiver_only: bool,
    bind: BindGroup,
    mode: usize,
    target_source: Option<MaterialTargetSource>,
}
struct AssetTarget {
    target: view_target::ViewTarget,
    bound: bool,
    mat_index: usize,
}
struct Model {
    original_indices: bool,
    clusters: Vec<Option<cluster_lod::Cluster>>,
    rigid_bounds: rigid_bounds::Bounds,
    cost_slot: usize,
    texture_bytes: u64,
    atlas: Option<page_atlas::PageAtlas>,
    saved_pages: HashMap<usize, Vec<Mesh>>,
    meshes: Vec<Mesh>,
    mats: Vec<SurfaceMaterial>,
    skeleton: Option<Skeleton>,
}
impl Model {
    fn all_meshes(&self) -> impl Iterator<Item = &Mesh> {
        self.meshes
            .iter()
            .chain(self.saved_pages.values().flat_map(|meshes| meshes.iter()))
    }
    fn vertex_bytes(&self) -> u64 {
        self.all_meshes().map(|m| m.v.size() + m.depth_sizes().0).sum()
    }
    fn index_bytes(&self) -> u64 {
        self.all_meshes()
            .map(|m| m.i.size() + m.depth_sizes().1 + m.lod.as_ref().map_or(0, |l| l.extra_bytes()))
            .sum()
    }
    fn material_texture_bytes(&self) -> u64 {
        self.texture_bytes + self.atlas.as_ref().map_or(0, |a| a.bytes)
    }
}
type Palette = [[f32; 4]; 4];

/// CPU-only GLB decode result. Safe to build on a worker thread and install later.
pub struct DecodedScene {
    asset: Asset,
    clusters: Vec<Option<cluster_lod::Cluster>>,
    rigid_bounds: rigid_bounds::Bounds,
    input_len: u64,
    mipmaps: HashMap<(usize, bool), Vec<Vec<u8>>>,
}
impl DecodedScene {
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut marked = Vec::new();
        let mut clusters = Vec::new();
        let asset = Asset::load_marked(bytes, &mut marked, &mut clusters)?;
        let rigid_bounds = rigid_bounds::Bounds::build(&asset, &marked);
        Ok(Self {
            asset,
            clusters,
            rigid_bounds,
            input_len: bytes.len() as u64,
            mipmaps: HashMap::new(),
        })
    }
}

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
    static_shadow: bool,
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
    target_scissor: Option<[u32; 4]>,
    timer: Option<gpu_time::Timer>,
    pub device: Device,
    pub queue: Queue,
    pub backend: String,
    format: TextureFormat,
    clear_color: Color,
    camera: (Buffer, BindGroup),
    reflections: bool,
    installed_probes: Vec<ReflectionProbe>,
    probes_dirty: bool,
    highlight_knee: f32,
    probe_roughness_limit: f32,
    lightmap_enabled: bool,
    lightmap: Vec<engine_embedded::environment::PlanarLightmap>,
    contact_cutouts: [f32; lighting::CONTACT_CUTOUT_UNIFORM_FLOATS],
    camera_layout: BindGroupLayout,
    debug_lines: physics_lines::PhysicsLines,
    mats: BindGroupLayout,
    skin_layout: BindGroupLayout,
    palettes: Vec<(Buffer, BindGroup)>,
    sampler: Sampler,
    target_sampler: Sampler,
    white: TextureView,
    empty_page_table: Buffer,
    pipelines: Vec<RenderPipeline>,
    cached_forward: [Option<Vec<RenderPipeline>>; 2],
    forward_shader: ShaderModule,
    forward_layout: PipelineLayout,
    msaa4: bool,
    models: HashMap<String, Model>,
    shadow_caster_proxies: HashMap<String, ShadowProxyKey>,
    shadow_proxy_models: HashMap<ShadowProxyKey, Model>,
    view_targets: HashMap<String, AssetTarget>,
    costs: Vec<ModelCost>,
    shadow: Shadow,
    static_shadow: static_shadow::Cache,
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
    #[cfg(feature = "opaque-depth-prefill")]
    last_prefill_draws: usize,
    #[cfg(feature = "opaque-depth-prefill")]
    last_prefill_triangles: u64,
    #[cfg(feature = "opaque-depth-prefill")]
    opaque_depth_prefill: bool,
    instances: Buffer,
    cap: usize,
    forward_order: forward_order::Order,
    batches: Vec<(usize, usize)>,
    instance_cache: Vec<InstanceData>,
    direct_light_receiver_overrides: HashMap<String, u8>,
    incremental_uploads: bool,
    upload_bytes: usize,
    asset_input_total: u64,
    asset_geometry_texture_total: u64,
    depth: TextureView,
    /// When true, the forward pass stores depth for depth-texture sampling (offscreen probes).
    pub(crate) depth_attachment_store: bool,
    linear_output: bool,
    samples: u32,
    multisampled: Option<TextureView>,
    presentation: presentation::Presentation,
    surface_cap: u32,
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
fn forward_slot(samples: u32) -> usize {
    usize::from(samples == 4)
}
#[cfg(feature = "opaque-depth-prefill")]
const OPAQUE_DEPTH_PREFILL_MIN_INDICES: u32 = 6000;
#[cfg(feature = "opaque-depth-prefill")]
const OPAQUE_DEPTH_PREFILL_MAX: usize = 8;
#[cfg(feature = "opaque-depth-prefill")]
const OPAQUE_PREFILL_PIPELINE: usize = 18;
fn lit_pipeline(mode: usize, unlit: bool, opaque_depth: bool, contact_cutout: bool, paged: bool) -> usize {
    mode + if unlit {
        4
    } else if opaque_depth && !paged {
        8
    } else if contact_cutout && !paged {
        10
    } else if paged && !contact_cutout {
        14
    } else {
        0
    }
}
#[cfg(feature = "opaque-depth-prefill")]
fn opaque_prefill_candidate(visible: bool, palette: usize, pipeline: usize, indices: u32) -> bool {
    visible
        && palette == 0
        && matches!(pipeline, 8 | 9)
        && indices >= OPAQUE_DEPTH_PREFILL_MIN_INDICES
}
fn forward_pipelines(
    device: &Device,
    layout: &PipelineLayout,
    shader: &ShaderModule,
    format: TextureFormat,
    samples: u32,
) -> Vec<RenderPipeline> {
    let mut pipelines = Vec::new();
    // Four generic modes, the same four unlit modes, two opaque modes,
    // four contact-lit modes and four paged-lit modes. Prefill pipelines
    // append later on opt-in. Keep the old state index separate for ordering.
    for (entry, blend) in [
        ("fs", false), ("fs", true),
        ("fs_unlit", false), ("fs_unlit", true),
        ("fs_opaque", false),
        ("fs_contact_lit", false), ("fs_contact_lit", true),
        ("fs_paged_lit", false), ("fs_paged_lit", true),
    ] {
        for double in [false, true] {
            pipelines.push(device.create_render_pipeline(&RenderPipelineDescriptor {
                label: Some("Forward material"),
                layout: Some(layout),
                vertex: VertexState {
                    module: shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &vertex_layouts(),
                },
                fragment: Some(FragmentState {
                    module: shader,
                    entry_point: Some(entry),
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
    pipelines
}
#[cfg(feature = "opaque-depth-prefill")]
fn opaque_prefill_pipelines(
    device: &Device,
    layout: &PipelineLayout,
    shader: &ShaderModule,
    format: TextureFormat,
    samples: u32,
) -> Vec<RenderPipeline> {
    let mut pipelines = Vec::with_capacity(2);
    for double in [false, true] {
        pipelines.push(device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Forward opaque depth prefill"),
            layout: Some(layout),
            vertex: VertexState {
                module: shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &vertex_layouts(),
            },
            fragment: Some(FragmentState {
                module: shader,
                entry_point: Some("fs_opaque_depth"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: None,
                    write_mask: ColorWrites::empty(),
                })],
            }),
            primitive: PrimitiveState {
                cull_mode: if double { None } else { Some(Face::Back) },
                ..Default::default()
            },
            depth_stencil: Some(DepthStencilState {
                format: TextureFormat::Depth24Plus,
                depth_write_enabled: true,
                depth_compare: CompareFunction::LessEqual,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: MultisampleState {count:samples,..Default::default()},
            multiview: None,
            cache: None,
        }));
    }
    pipelines
}
fn instances(device: &Device, n: usize) -> Buffer {
    device.create_buffer(&BufferDescriptor {
        label: Some("Visible instances"),
        size: (size_of::<InstanceData>() * n) as u64,
        usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
const LINEAR_CLEAR_RGB: [f64; 3] = [0.034, 0.052, 0.079];
fn display_channel(linear: f64) -> f64 {
    if linear <= 0.0031308 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1. / 2.4) - 0.055
    }
}
fn clear_color_for(format: TextureFormat, linear_output: bool) -> Color {
    let encode = |c| {
        if format.is_srgb() || linear_output {
            c
        } else {
            display_channel(c)
        }
    };
    Color {
        r: encode(LINEAR_CLEAR_RGB[0]),
        g: encode(LINEAR_CLEAR_RGB[1]),
        b: encode(LINEAR_CLEAR_RGB[2]),
        a: 1.,
    }
}
fn frame_references_key(frame: &Frame, key: &str) -> bool {
    frame.entities.iter().any(|e| {
        e.visible && e.asset.as_deref().or(e.shape.as_deref()).unwrap_or("box") == key
    })
}
impl Mesh {
    fn depth_sizes(&self) -> (u64, u64) {
        match &self.depth {
            Depth::Batch(batch) => (batch.v.size(), batch.i.size()),
            _ => (0, 0),
        }
    }
}

// Primitive groups in a glTF mesh share an instance transform. Keep depth
// batches within those boundaries so animation and page replacement stay local.
fn upload_group(device: &Device, primitives: Vec<Primitive>, mats: &[SurfaceMaterial],
                groups: &[Vec<usize>], rigid: bool) -> Vec<Mesh> {
    let mut depth: Vec<_> = primitives.iter().map(|_| Depth::Single).collect();
    if rigid {
        for ids in groups {
            if ids.len() < 2 { continue; }
            let start = ids[0];
            let end = start + ids.len();
            let group = &primitives[start..end];
            let eligible: Vec<_> = group
                .iter()
                .map(|p| {
                    let mat = &mats[p.material];
                    mat.opaque_depth && !mat.shadow_receiver_only
                })
                .collect();
            let batch = depth_batch::build(device, group, &eligible);
            for (dst, value) in depth[start..end].iter_mut().zip(batch) {
                *dst = value;
            }
        }
    }
    primitives.into_iter().zip(depth).map(|(p, depth)| {
        let mut mesh = upload(device, p);
        mesh.depth = depth;
        mesh
    }).collect()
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
        half: (hi - lo) * 0.5,
        depth: Depth::Single,
        lod: None,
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
        let msaa4 = flags(format).contains(TextureFormatFeatureFlags::MULTISAMPLE_X4 | TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE)
            && flags(TextureFormat::Depth24Plus).contains(TextureFormatFeatureFlags::MULTISAMPLE_X4);
        let samples = if requested == 4 && msaa4 { 4 } else { 1 };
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
        entries.push(BindGroupLayoutEntry {
            binding: 7,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        });
        entries.push(block(8, ShaderStages::FRAGMENT));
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
        let pipelines = forward_pipelines(&device, &layout, &shader, format, samples);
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
        let target_sampler = device.create_sampler(&SamplerDescriptor {
            label: Some("Render target sampler"),
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: FilterMode::Nearest,
            lod_max_clamp: 0.,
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
        let empty_page_table = device.create_buffer_init(&util::BufferInitDescriptor {
            label: Some("Empty page table"),
            contents: &[0u8; 1024],
            usage: BufferUsages::UNIFORM,
        });
        let surface_cap = device.limits().max_texture_dimension_2d;
        let (width, height) = engine_embedded::gpu::surface_extent(width, height, surface_cap);
        let ds = attachment(&device,width,height,TextureFormat::Depth24Plus,samples);
        let multisampled=(samples>1).then(||attachment(&device,width,height,format,samples));
        let buf = instances(&device, 1);
        // sRGB attachments convert linear clear values in hardware. A plain
        // UNORM canvas receives the encoded display values used by our fragment shader.
        let clear_color = clear_color_for(format, false);
        let r = Self {
            timer: gpu_time::Timer::new(&device, &queue),
            device,
            queue,
            backend,
            format,
            clear_color,
            target_scissor: None,
            camera: (ub, bind),
            reflections: true,
            installed_probes: Vec::new(),
            probes_dirty: false,
            highlight_knee: 0.,
            probe_roughness_limit: 1.,
            lightmap_enabled: true,
            lightmap:vec![],
            contact_cutouts: [0.; lighting::CONTACT_CUTOUT_UNIFORM_FLOATS],
            camera_layout,
            debug_lines: Default::default(),
            mats,
            skin_layout,
            palettes: vec![(skin, bones)],
            sampler,
            target_sampler,
            white,
            empty_page_table,
            shadow,
            static_shadow: Default::default(),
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
            cached_forward: [None, None],
            forward_shader: shader,
            forward_layout: layout,
            msaa4,
            last_draws: 0,
            last_instances: 0,
            last_triangles: 0,
            #[cfg(feature = "opaque-depth-prefill")]
            last_prefill_draws: 0,
            #[cfg(feature = "opaque-depth-prefill")]
            last_prefill_triangles: 0,
            #[cfg(feature = "opaque-depth-prefill")]
            opaque_depth_prefill: false,
            models: Default::default(),
            shadow_caster_proxies: Default::default(),
            shadow_proxy_models: Default::default(),
            view_targets: Default::default(),
            costs: Vec::new(),
            instances: buf,
            cap: 1,
            exposure: Default::default(),
            forward_order: Default::default(),
            batches: Vec::new(),
            instance_cache: Vec::new(),
            direct_light_receiver_overrides: HashMap::new(),
            incremental_uploads: true,
            upload_bytes: 0,
            asset_input_total: 0,
            asset_geometry_texture_total: 0,
            depth: ds,
            depth_attachment_store: false,
            linear_output: false,
            samples,
            multisampled,
            presentation: Default::default(),
            surface_cap,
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
        let model = self.rigid_model(primitive);
        self.models.insert(key.into(), model);
    }
    fn rigid_model(&self, primitive: Primitive) -> Model {
        let m = Material {
            metallic: 0.,
            ..Default::default()
        };
        let material = self.make_material(m, &HashMap::new(), &HashMap::new(), None);
        let mesh = upload(&self.device, primitive);
        Model {
            original_indices: true,
            cost_slot: usize::MAX,
            clusters: Vec::new(),
            rigid_bounds: Default::default(),
            texture_bytes: 0,
            atlas: None,
            saved_pages: HashMap::new(),
            meshes: vec![mesh],
            mats: vec![material],
            skeleton: None,
        }
    }
    fn drop_unused_shadow_proxy_models(&mut self) {
        self.shadow_proxy_models.retain(|key, _| {
            self.shadow_caster_proxies
                .values()
                .any(|mapped| mapped == key)
        });
    }
    fn ensure_shadow_proxy_model(&mut self, proxy: &ShadowCasterProxy, key: ShadowProxyKey) {
        if matches!(proxy, ShadowCasterProxy::Disabled) {
            return;
        }
        if !self.shadow_proxy_models.contains_key(&key) {
            let model = self.rigid_model(proxy.primitive());
            self.shadow_proxy_models.insert(key, model);
        }
    }
    fn make_material(
        &self,
        m: Material,
        textures: &HashMap<(usize, bool), TextureView>,
        samplers: &HashMap<texture::Sampling, Sampler>,
        page_atlas: Option<(&page_atlas::PageAtlas, [f32; 4])>,
    ) -> SurfaceMaterial {
        let base_data = m.uniform_data();
        let page_params = page_atlas.map_or([0.; 4], |(_, params)| params);
        let data = [
            base_data[0],
            base_data[1],
            base_data[2],
            base_data[3],
            base_data[4],
            page_params,
        ];
        let u = self.device.create_buffer_init(&util::BufferInitDescriptor {
            label: Some("Material parameters"),
            contents: bytemuck::cast_slice(&data),
            usage: BufferUsages::UNIFORM,
        });
        let view_for = |map: Option<texture::Map>, srgb: bool| {
            map.and_then(|t| textures.get(&(t.image, srgb)))
                .unwrap_or(&self.white)
        };
        let sampler_for = |map: Option<texture::Map>| {
            map.and_then(|t| samplers.get(&t.sampling))
                .unwrap_or(&self.sampler)
        };
        let base_view = view_for(m.base, true);
        let base_sampler = sampler_for(m.base);
        let mr_view = view_for(m.mr, false);
        let mr_sampler = sampler_for(m.mr);
        let normal_view = view_for(m.normal, false);
        let normal_sampler = sampler_for(m.normal);
        let (page_view, page_table) = page_atlas
            .map_or((&self.white, &self.empty_page_table), |(atlas, _)| {
                (&atlas.view, &atlas.table)
            });
        let entries = [
            BindGroupEntry {
                binding: 0,
                resource: u.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: BindingResource::TextureView(base_view),
            },
            BindGroupEntry {
                binding: 2,
                resource: BindingResource::TextureView(mr_view),
            },
            BindGroupEntry {
                binding: 3,
                resource: BindingResource::TextureView(normal_view),
            },
            BindGroupEntry {
                binding: 4,
                resource: BindingResource::Sampler(base_sampler),
            },
            BindGroupEntry {
                binding: 5,
                resource: BindingResource::Sampler(mr_sampler),
            },
            BindGroupEntry {
                binding: 6,
                resource: BindingResource::Sampler(normal_sampler),
            },
            BindGroupEntry {
                binding: 7,
                resource: BindingResource::TextureView(page_view),
            },
            BindGroupEntry {
                binding: 8,
                resource: page_table.as_entire_binding(),
            },
        ];
        let bind = self.device.create_bind_group(&BindGroupDescriptor {
            label: Some("Material"),
            layout: &self.mats,
            entries: &entries,
        });
        let target_source = (m.unlit && !m.blend && m.cutoff < 0.).then(|| MaterialTargetSource {
            params: u,
            mr_view: mr_view.clone(),
            mr_sampler: mr_sampler.clone(),
            normal_view: normal_view.clone(),
            normal_sampler: normal_sampler.clone(),
            paged: page_atlas.is_some(),
        });
        let mode = 2 * (m.blend as usize) + m.double_sided as usize;
        let opaque_depth = !m.blend && m.cutoff < 0. && !m.contact_cutout;
        let pipeline = lit_pipeline(
            mode,
            m.unlit,
            opaque_depth,
            m.contact_cutout,
            page_atlas.is_some(),
        );
        SurfaceMaterial {
            pipeline,
            opaque_depth,
            shadow_receiver_only: m.shadow_receiver_only,
            bind,
            mode,
            target_source,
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
        self.install_glb_inner(key, bytes, ktx2_by_image, None)
    }
    pub fn install_virtual_scene(
        &mut self,
        key: &str,
        bytes: &[u8],
        width: u32,
        height: u32,
        side: u32,
        materials: &[u32],
    ) -> Result<(), String> {
        self.install_glb_inner(key, bytes, None, Some((width, height, side, materials)))
    }
    pub fn install_decoded_virtual_scene(
        &mut self,
        key: &str,
        decoded: DecodedScene,
        width: u32,
        height: u32,
        side: u32,
        materials: &[u32],
    ) -> Result<(), String> {
        self.install_decoded(key, decoded, None, Some((width, height, side, materials)))
    }
    fn install_glb_inner(
        &mut self,
        key: &str,
        bytes: &[u8],
        ktx2_by_image: Option<&HashMap<usize, &[(compressed_texture::CompressedFormat, &[u8])]>>,
        virtual_atlas: Option<(u32, u32, u32, &[u32])>,
    ) -> Result<(), String> {
        self.install_decoded(key, DecodedScene::decode(bytes)?, ktx2_by_image, virtual_atlas)
    }
    fn install_decoded(
        &mut self,
        key: &str,
        decoded: DecodedScene,
        ktx2_by_image: Option<&HashMap<usize, &[(compressed_texture::CompressedFormat, &[u8])]>>,
        virtual_atlas: Option<(u32, u32, u32, &[u32])>,
    ) -> Result<(), String> {
        let mut upload = scene_upload::GpuUpload::new(decoded, self, virtual_atlas)?;
        upload.textures(self, ktx2_by_image, usize::MAX)?;
        upload.materials(self);
        upload.geometry(self, usize::MAX);
        upload.commit(self, key);
        Ok(())
    }
    pub fn write_texture_page(
        &mut self,
        key: &str,
        page: u32,
        slot: u32,
        rgba: &[u8],
    ) -> Result<(), String> {
        let atlas = self
            .models
            .get_mut(key)
            .ok_or_else(|| format!("Virtual scene is not loaded: {key}"))?
            .atlas
            .as_mut()
            .ok_or_else(|| format!("Model has no page atlas: {key}"))?;
        atlas.write(&self.queue, page, slot, rgba)
    }
    pub fn remove_texture_page(&mut self, key: &str, page: u32, slot: u32) {
        if let Some(atlas) = self.models.get_mut(key).and_then(|m| m.atlas.as_mut()) {
            atlas.remove(&self.queue, page, slot);
        }
    }
    pub fn install_geometry_page(
        &mut self,
        key: &str,
        first: u32,
        count: u32,
        data: &[u8],
    ) -> Result<(), String> {
        let model = self
            .models
            .get_mut(key)
            .ok_or_else(|| format!("Virtual scene is not loaded: {key}"))?;
        if model.atlas.is_none() {
            return Err(format!("Model is not a virtual scene: {key}"));
        }
        if model
            .skeleton
            .as_ref()
            .is_none_or(|sk| !sk.skins.is_empty() || sk.nodes.iter().any(|n| n.skin.is_some()))
        {
            return Err(format!("Geometry paging requires a rigid virtual model: {key}"));
        }
        if count == 0 {
            return Err("Geometry page count must be non-zero".into());
        }
        let first = first as usize;
        let count = count as usize;
        let end = first
            .checked_add(count)
            .ok_or_else(|| "Geometry page range overflow".to_string())?;
        if end > model.meshes.len() {
            return Err(format!(
                "Geometry page range {first}..{end} exceeds {} meshes",
                model.meshes.len()
            ));
        }
        for (&saved_first, saved_meshes) in &model.saved_pages {
            let saved_end = saved_first + saved_meshes.len();
            if first < saved_end && saved_first < end {
                return Err(format!(
                    "Geometry page range {first}..{end} overlaps installed page {saved_first}..{saved_end}"
                ));
            }
        }
        let materials: Vec<usize> = model.meshes[first..end].iter().map(|m| m.mat).collect();
        let primitives = mesh_page::decode(data, &materials)?;
        let sk = model.skeleton.as_ref().unwrap();
        // Never replace only a subset of a depth batch. Pages from the packer
        // span exactly one complete root mesh, with one draw per material.
        if !sk.roots_meshes.iter().any(|ids| ids.first() == Some(&first) && ids.len() == count) {
            return Err("Geometry page must cover one complete mesh".into());
        }
        let mut replacement = upload_group(&self.device, primitives, &model.mats,
            &[(0..count).collect()], true);
        for (dst, src) in model.meshes[first..end].iter_mut().zip(&mut replacement) {
            std::mem::swap(dst, src);
        }
        model.saved_pages.insert(first, replacement);
        Ok(())
    }
    pub fn remove_geometry_page(&mut self, key: &str, first: u32) {
        if let Some(model) = self.models.get_mut(key) {
            let start = first as usize;
            if let Some(coarse) = model.saved_pages.remove(&start) {
                for (dst, src) in model.meshes[start..start + coarse.len()]
                    .iter_mut()
                    .zip(coarse)
                {
                    *dst = src;
                }
            }
        }
    }
    fn validate_render_target_model(&self, key: &str) -> Result<usize, String> {
        if key.is_empty() || key == "box" || key == "sphere" || key == "none" {
            return Err(format!("Render target must be an installed GLB mesh: {key}"));
        }
        let model = self
            .models
            .get(key)
            .ok_or_else(|| format!("Render target GLB is not loaded: {key}"))?;
        if model.skeleton.is_none() {
            return Err(format!("Render target must be an installed GLB mesh: {key}"));
        }
        if model.meshes.is_empty() {
            return Err(format!("Render target GLB has no meshes: {key}"));
        }
        let mat_index = model.meshes[0].mat;
        if model.meshes.iter().any(|m| m.mat != mat_index) {
            return Err(format!(
                "Render target GLB must use a single material: {key}"
            ));
        }
        let mat = model
            .mats
            .get(mat_index)
            .ok_or_else(|| format!("Render target material is missing: {key}"))?;
        if mat.mode >= 2 || mat.target_source.is_none() {
            return Err(format!(
                "Render target GLB material must be opaque and unlit: {key}"
            ));
        }
        Ok(mat_index)
    }
    fn bind_model_base_view(
        &mut self,
        key: &str,
        mat_index: usize,
        base_view: &TextureView,
    ) -> Result<(), String> {
        let model = self
            .models
            .get_mut(key)
            .ok_or_else(|| format!("Render target model is not loaded: {key}"))?;
        let atlas = model.atlas.as_ref();
        let mat = model
            .mats
            .get_mut(mat_index)
            .ok_or_else(|| format!("Render target material is missing: {key}"))?;
        let source = mat
            .target_source
            .as_ref()
            .ok_or_else(|| format!("Render target material must be opaque unlit: {key}"))?;
        let (page_view, page_table) = if source.paged {
            atlas.map_or((&self.white, &self.empty_page_table), |a| {
                (&a.view, &a.table)
            })
        } else {
            (&self.white, &self.empty_page_table)
        };
        mat.bind = self.device.create_bind_group(&BindGroupDescriptor {
            label: Some("Material (render target)"),
            layout: &self.mats,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: source.params.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::TextureView(base_view),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::TextureView(&source.mr_view),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: BindingResource::TextureView(&source.normal_view),
                },
                BindGroupEntry {
                    binding: 4,
                    resource: BindingResource::Sampler(&self.target_sampler),
                },
                BindGroupEntry {
                    binding: 5,
                    resource: BindingResource::Sampler(&source.mr_sampler),
                },
                BindGroupEntry {
                    binding: 6,
                    resource: BindingResource::Sampler(&source.normal_sampler),
                },
                BindGroupEntry {
                    binding: 7,
                    resource: BindingResource::TextureView(page_view),
                },
                BindGroupEntry {
                    binding: 8,
                    resource: page_table.as_entire_binding(),
                },
            ],
        });
        Ok(())
    }
    /// Render a separate frame into a reused offscreen [`view_target::ViewTarget`] bound to an
    /// installed single-material opaque unlit GLB mesh's base-color texture slot (authored UVs,
    /// no CPU readback). Call before normal presentation.
    pub fn render_to_asset(
        &mut self,
        key: &str,
        width: u32,
        height: u32,
        frame: &Frame,
        time: f32,
    ) -> Result<(), String> {
        let mat_index = self.validate_render_target_model(key)?;
        if frame_references_key(frame, key) {
            return Err(format!("Cannot render asset target into itself: {key}"));
        }
        if width == 0 || height == 0 {
            return Err(view_target::Error::InvalidSize.to_string());
        }
        let mut entry = match self.view_targets.remove(key) {
            Some(entry) => entry,
            None => AssetTarget {
                target: view_target::ViewTarget::create(self, width, height)
                    .map_err(|e| e.to_string())?,
                bound: false,
                mat_index,
            },
        };
        let old_size = entry.target.size();
        if let Err(err) = entry.target.resize(self, width, height) {
            self.view_targets.insert(key.into(), entry);
            return Err(err.to_string());
        }
        if entry.target.size() != old_size || entry.mat_index != mat_index {
            entry.mat_index = mat_index;
            entry.bound = false;
        }
        if !entry.bound {
            if let Err(err) = self.bind_model_base_view(key, entry.mat_index, entry.target.view()) {
                self.view_targets.insert(key.into(), entry);
                return Err(err);
            }
            entry.bound = true;
        }
        if let Some(timer) = &mut self.timer { timer.tag_asset(key); }
        let result = entry
            .target
            .render_linear(self, frame, time)
            .map_err(|e| e.to_string());
        self.view_targets.insert(key.into(), entry);
        result
    }
    pub fn unload_glb(&mut self, key: &str) {
        if key != "box" && key != "sphere" {
            self.crowd.invalidate(key);
            self.view_targets.remove(key);
            if self.models.remove(key).is_some() {
                self.static_shadow.reset();
            }
        }
    }
    /// On-demand per-model attribution. The shared white texture and instance/skin
    /// buffers are accounted for separately in stats().
    pub fn resource_stats(&self) -> serde_json::Value {
        let mut assets = std::collections::BTreeMap::new();
        for (key, model) in &self.models {
            assets.insert(key, serde_json::json!({
                "frame":self.costs.get(model.cost_slot).unwrap_or(&ModelCost::default()),
                "vertexBytes": model.vertex_bytes(), "indexBytes": model.index_bytes(), "materialTextureBytes": model.material_texture_bytes(),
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
        let mesh_count: usize = self.models.values().map(|m| m.meshes.len()).sum();
        let vb: u64 = self.models.values().map(Model::vertex_bytes).sum();
        let ib: u64 = self.models.values().map(Model::index_bytes).sum();
        let textures: u64 = 4 + self.models.values().map(Model::material_texture_bytes).sum::<u64>();
        let mut stats = serde_json::json!({"backend":self.backend,"width":self.width,"height":self.height,
            "samples":self.samples,"extraAttachmentBytesEstimate":if self.samples>1 {self.width as u64*self.height as u64*4*(2*self.samples as u64-1)}else{0},
            "reflectionBytes":self.shadow.cube.bytes(),"reflectionActive":self.shadow.cube.first.source.is_some(),"reflectionCount":usize::from(self.shadow.cube.first.source.is_some())+usize::from(self.shadow.cube.second.is_some()),"lightmapCount":self.lightmap.len(),"lightmapTexels":self.lightmap.iter().map(|m|m.pixels.len()).sum::<usize>(),"lightmapUniformCapacityBytes":lighting::LIGHTMAP_BYTES,
            "physicsDebugLines":self.debug_lines.len(), "assetInputBytesTotal":self.asset_input_total, "assetGeometryTextureBytesTotal":self.asset_geometry_texture_total,
            "modelCount":self.models.len(),"meshCount":mesh_count,"vertexBytes":vb,"indexBytes":ib,
            "materialTextureBytes":textures,"instanceBufferBytes":self.instances.size(),"instanceUploadBytes":self.upload_bytes,"incrementalUploads":self.incremental_uploads,"skinUniformBytes":self.palettes.len()*4096,
            "appliedReaches":self.reaches.applied,"skippedReaches":self.reaches.skipped,
            "approachSamples":self.crowd.approach_samples,"contactSamples":self.crowd.contact_samples,"sampledActors":self.crowd.sampled,"reusedActors":self.crowd.reused,
            "shadowActors":if self.shadow.enabled {self.crowd.shadowed}else{0},
            "poseCacheBytes":self.crowd.bytes(),"paletteUploadBytes":self.palette_upload_bytes,
            "staticShadowBytes":self.static_shadow.bytes(),"staticShadowHit":self.static_shadow.hit,
            "shadowPixels":self.shadow.view.texture().width().pow(2),"shadowCascadeTiles":self.shadow_cascade_tiles,"shadowLocalFaces":if self.local_shadow_globals.is_some(){6}else{0},"depthPixels":self.width as u64*self.height as u64,"drawCalls":self.last_draws,"visibleInstances":self.last_instances,"triangles":self.last_triangles});
        stats["opaqueDepthSwaps"] = self.forward_order.swaps.into();
        #[cfg(feature = "opaque-depth-prefill")]
        {
            stats["opaqueDepthPrefillDraws"] = self.last_prefill_draws.into();
            stats["opaqueDepthPrefillTriangles"] = self.last_prefill_triangles.into();
        }
        stats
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
    /// Request 1 or 4 forward coverage samples. Returns the effective count
    /// after the same format/device fallback as [`Self::with_samples`].
    /// Unchanged counts allocate nothing. A switch rebuilds depth/MSAA
    /// attachments, reuses cached forward pipelines, and drops sample-dependent
    /// mirror targets and debug-line pipelines. Presentation rebuilds on the
    /// next composite when edge filtering applicability changes.
    pub fn set_scene_samples(&mut self, requested: u32) -> u32 {
        if !matches!(requested, 1 | 4) {
            return self.samples;
        }
        let samples = if requested == 4 && self.msaa4 { 4 } else { 1 };
        if samples == self.samples {
            return samples;
        }
        let old = forward_slot(self.samples);
        let new = forward_slot(samples);
        self.cached_forward[old] = Some(std::mem::take(&mut self.pipelines));
        self.pipelines = self.cached_forward[new].take().unwrap_or_else(|| {
            forward_pipelines(
                &self.device,
                &self.forward_layout,
                &self.forward_shader,
                self.format,
                samples,
            )
        });
        self.samples = samples;
        self.depth = attachment(
            &self.device,
            self.width,
            self.height,
            TextureFormat::Depth24Plus,
            samples,
        );
        self.multisampled =
            (samples > 1).then(|| attachment(&self.device, self.width, self.height, self.format, samples));
        self.view_targets.clear();
        self.debug_lines = Default::default();
        #[cfg(feature = "opaque-depth-prefill")]
        if self.opaque_depth_prefill {
            self.ensure_opaque_prefill_pipelines();
        }
        samples
    }
    /// Opt-in same-pass opaque depth prefill. Off by default; enabling creates
    /// the current sample-mode pipelines once, and a later 1/4 switch fills the
    /// other slot on demand.
    #[cfg(feature = "opaque-depth-prefill")]
    pub fn set_opaque_depth_prefill(&mut self, enabled: bool) {
        self.opaque_depth_prefill = enabled;
        if enabled {
            self.ensure_opaque_prefill_pipelines();
        }
    }
    #[cfg(feature = "opaque-depth-prefill")]
    fn ensure_opaque_prefill_pipelines(&mut self) {
        if self.pipelines.len() >= OPAQUE_PREFILL_PIPELINE + 2 {
            return;
        }
        self.pipelines.extend(opaque_prefill_pipelines(
            &self.device,
            &self.forward_layout,
            &self.forward_shader,
            self.format,
            self.samples,
        ));
    }
    pub fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = engine_embedded::gpu::surface_extent(w, h, self.surface_cap);
        if (w, h) != (self.width, self.height) {
            self.depth = attachment(&self.device,w,h,TextureFormat::Depth24Plus,self.samples);
            self.multisampled=(self.samples>1).then(||attachment(&self.device,w,h,self.format,self.samples));
            self.width = w;
            self.height = h;
        }
    }
    pub fn configure(&self, surface: &Surface<'_>) {
        self.configure_display(surface, [self.width, self.height]);
    }
    /// Configure the physical output independently of the scene viewport.
    pub fn configure_display(&self, surface: &Surface<'_>, [width, height]: [u32; 2]) {
        let config = engine_embedded::gpu::surface_config(
            self.format, width, height, self.surface_cap,
            CompositeAlphaMode::Auto,
        );
        surface.configure(&self.device, &config)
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
        self.render_display(s, [self.width, self.height], frame, time, overlay)
    }
    /// Resolve the scene at viewport resolution, then paint the overlay at display resolution.
    pub fn render_display(
        &mut self,
        s: &Surface<'_>,
        display: [u32; 2],
        frame: &Frame,
        time: f32,
        overlay: impl FnOnce(&Self, &TextureView) -> Result<(), String>,
    ) -> Result<(), String> {
        let display = engine_embedded::gpu::surface_extent(
            display[0], display[1], self.surface_cap,
        ).into();
        let Some(output) = engine_embedded::gpu::acquire(s, || self.configure_display(s, display))? else {
            return Ok(());
        };
        let view = output.texture.create_view(&Default::default());
        self.draw_display(&view, frame, time, display)?;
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
    /// Optional shoulder for display output with environment lighting.
    /// A non-positive threshold disables compression. HDR targets stay linear.
    pub fn set_highlight_knee(&mut self, threshold: f32) {
        self.highlight_knee = if threshold > 0. && threshold < 1. { threshold } else { 0. };
    }
    pub fn set_reflections(&mut self, enabled: bool) {
        self.probes_dirty |= self.reflections != enabled;
        self.reflections = enabled;
    }
    /// Install up to two static probes for all passes. An empty set restores
    /// frame-controlled reflections. Invalid replacements leave the previous set intact.
    pub fn set_reflection_probes(
        &mut self, probes: Vec<ReflectionProbe>, roughness_limit: f32,
    ) -> Result<(), String> {
        if !(0.0..=1.0).contains(&roughness_limit) {
            return Err("Invalid reflection roughness limit".into());
        }
        if probes.len() > 2 {
            return Err("At most two reflection probes".into());
        }
        for probe in &probes {
            probe.validate()?;
        }
        self.probe_roughness_limit = if probes.is_empty() { 1. } else { roughness_limit };
        self.installed_probes = probes;
        self.probes_dirty = true;
        Ok(())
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
    /// Replace near/far shadow casters for `entity_id` with a low-poly proxy.
    /// The colour pass keeps the original mesh. `None` restores original casters.
    /// [`ShadowCasterProxy::Disabled`] suppresses casting without a proxy mesh.
    /// Invalid input leaves the previous mapping intact. Defaults stay unchanged.
    pub fn set_shadow_caster_proxy(
        &mut self,
        entity_id: &str,
        proxy: Option<ShadowCasterProxy>,
    ) -> Result<(), String> {
        if entity_id.is_empty() {
            return Err("shadow caster proxy requires a non-empty entity id".into());
        }
        match proxy {
            Some(proxy) => {
                proxy.validate()?;
                let key = proxy.cache_key();
                if self.shadow_caster_proxies.get(entity_id).copied() == Some(key) {
                    return Ok(());
                }
                self.ensure_shadow_proxy_model(&proxy, key);
                self.shadow_caster_proxies
                    .insert(entity_id.to_string(), key);
            }
            None => {
                if self.shadow_caster_proxies.remove(entity_id).is_none() {
                    return Ok(());
                }
            }
        }
        self.drop_unused_shadow_proxy_models();
        Ok(())
    }
    /// Drop every shadow caster proxy and release unused proxy meshes.
    pub fn clear_shadow_caster_proxies(&mut self) {
        self.shadow_caster_proxies.clear();
        self.shadow_proxy_models.clear();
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
    /// Up to eight oriented boxes `[x,y,z,halfHeight, rightX,rightZ,halfWidth,halfLength]`.
    /// `right` is a unit XZ vector. An empty slice clears. Invalid input leaves the previous set.
    pub fn set_contact_cutouts(&mut self, boxes: &[f32]) -> Result<(), String> {
        self.contact_cutouts = lighting::pack_contact_cutouts(boxes)?;
        Ok(())
    }
    fn write_contact_cutouts(boxes: &[f32; lighting::CONTACT_CUTOUT_UNIFORM_FLOATS], globals: &mut [f32]) {
        let start = globals.len() - lighting::CONTACT_CUTOUT_UNIFORM_FLOATS;
        globals[start..].copy_from_slice(boxes);
    }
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
        let encoded = self.encode_draw(view, frame, time, pose_graphs)?;
        self.submit_draw(encoded);
        Ok(())
    }

    fn submit_draw(&mut self, (encoder, timing): (CommandEncoder, Option<usize>)) {
        self.queue.submit(Some(encoder.finish()));
        if let Some(i) = timing {
            self.timer.as_ref().unwrap().submitted(i)
        }
        self.points.finish();
    }

    fn encode_draw(
        &mut self,
        view: &TextureView,
        frame: &Frame,
        time: f32,
        pose_graphs: Option<&HashMap<&str, &asset::pose_graph::PoseGraph>>,
    ) -> Result<(CommandEncoder, Option<usize>), String> {
        self.points.begin();
        self.reaches.begin(&frame.entities);
        let cam = &frame.camera;
        let eye = Vec3::from(cam.eye);
        let target = Vec3::from(cam.target);
        let dir = (target - eye).try_normalize().unwrap_or(-Vec3::Z);
        let aspect = self.width as f32 / self.height as f32;
        let proj = cam.projection_matrix(aspect);
        let clip = proj * scene_buffer::view(eye, dir);
        self.shadow.set_enabled(
            &self.device, frame.lighting.shadows, self.linear_output, !self.static_shadow.ids.is_empty(),
        );
        if !self.shadow.enabled && !self.linear_output {
            self.static_shadow.reset();
        }
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = -lo;
        let planes = view_target::cull_planes(clip, self.target_scissor, self.width, self.height);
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
        for model in self.shadow_proxy_models.values_mut() {
            model.cost_slot = self.costs.len();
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
            let proxy_key = self.shadow_caster_proxies.get(e.id.as_str()).copied();
            let original_shadow = proxy_key.is_none();
            let fixed = original_shadow && self.shadow.enabled && model.original_indices
                && self.static_shadow.ids.contains(&e.id);
            let (mut forward_entity,mut shadow_entity)=(false,false);
            let mut entity_casts_shadow = true;
            let mut append = |index: usize, matrix: Mat4, palette: usize, casts_shadow:bool, bounds:Option<(Vec3,Vec3)>| {
                let mesh = &model.meshes[index];
                let casts_shadow = casts_shadow
                    && original_shadow
                    && !model.mats[mesh.mat].shadow_receiver_only;
                let center = matrix.transform_point3(mesh.center);
                // Transform the local bounding sphere into a conservative world-space box.
                let spread = (matrix.x_axis.truncate().abs()
                    + matrix.y_axis.truncate().abs()
                    + matrix.z_axis.truncate().abs())
                    * mesh.radius;
                let visible = palette != 0
                    || mesh_bounds::visible(&planes, matrix, mesh.center, mesh.half);
                if !visible && !(self.shadow.enabled && casts_shadow) {
                    return;
                }
                if casts_shadow {
                    let (min,max)=bounds.unwrap_or((center-spread,center+spread));
                    lo = lo.min(min);
                    hi = hi.max(max);
                }
                // A hidden member still contributes to the atlas bounds above.
                // The batch leader already submits its geometry in every tile.
                if !visible && palette == 0 && model.original_indices
                    && matches!(mesh.depth, Depth::Member)
                {
                    return;
                }
                forward_entity |= visible;
                shadow_entity |= self.shadow.enabled && casts_shadow && model.mats[mesh.mat].mode < 2;
                draws.push(Draw {
                    static_shadow: fixed && casts_shadow && palette == 0
                        && model.mats[mesh.mat].opaque_depth && !matches!(mesh.depth, Depth::Member),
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
                entity_casts_shadow = casts_shadow;
                self.points.record(&e.id, world, Some((poses, &sk.order)));
                for &i in &sk.order {
                    if let Some(Some(cluster)) = model.clusters.get(i) {
                        if !cluster.visible(world,eye,proj,self.height) {continue;}
                    }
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
            if let Some(key) = proxy_key.filter(|_| self.shadow.enabled && entity_casts_shadow) {
                if let Some(proxy_model) = self.shadow_proxy_models.get(&key) {
                    let mesh = &proxy_model.meshes[0];
                    let center = world.transform_point3(mesh.center);
                    let spread = (world.x_axis.truncate().abs()
                        + world.y_axis.truncate().abs()
                        + world.z_axis.truncate().abs())
                        * mesh.radius;
                    lo = lo.min(center - spread);
                    hi = hi.max(center + spread);
                    shadow_entity = proxy_model.mats[mesh.mat].mode < 2;
                    draws.push(Draw {
                        static_shadow: proxy_model.original_indices
                            && self.static_shadow.ids.contains(&e.id)
                            && proxy_model.mats[mesh.mat].opaque_depth,
                        atlas,
                        direct_light_mask,
                        model: proxy_model,
                        mesh: 0,
                        matrix: world,
                        color: e.color,
                        depth: (center - eye).dot(dir),
                        palette: 0,
                        visible: false,
                        casts_shadow: true,
                    });
                }
            }
            let cost=&mut self.costs[model.cost_slot];
            cost.forward.entities+=usize::from(forward_entity);
            cost.shadow.entities+=usize::from(shadow_entity);
        }
        self.crowd.finish();
        // Do not compare megabytes of immutable cube data on every frame or mirror pass.
        if self.installed_probes.is_empty() || self.probes_dirty {
            let probes = if !self.reflections {
                &[][..]
            } else if !self.installed_probes.is_empty() {
                self.installed_probes.as_slice()
            } else {
                frame.lighting.environment.as_ref().map(|e| e.probes()).unwrap_or_default()
            };
            self.shadow.reflection(&self.device, &self.queue, probes)?;
            self.probes_dirty = false;
        }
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
        let manual_gamma = !self.format.is_srgb() && !self.linear_output;
        let mut globals = frame
            .lighting
            .globals(clip, eye, manual_gamma, &shadow_views);
        if let Some(env) = &frame.lighting.environment {
            let offset = globals.len()
                - lighting::CONTACT_CUTOUT_UNIFORM_FLOATS
                - engine_embedded::environment::UNIFORM_FLOATS;
            // Eye.xyz is the world camera position. The fourth component
            // defaults to one, matching legacy full-range cube sampling.
            globals[19] = self.probe_roughness_limit;
            let block = &mut globals[offset..];
            block[3] = self.exposure.update(time, block[3].log2(), env.adaptation_seconds);
            if !self.linear_output {
                block[11] = self.highlight_knee;
            }
            env.write_contacts(
                &mut block[..engine_embedded::environment::UNIFORM_FLOATS],
                |id| {
                    frame.entities.iter().find(|e| e.visible && e.id == id).map(|e| e.position)
                },
            );
        } else {
            self.exposure = Default::default();
        }
        Self::write_contact_cutouts(&self.contact_cutouts, &mut globals);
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
        // Group once for every shadow tile and the forward pass. Retain the
        // stable order of coplanar opaque and back-to-front transparent draws.
        self.batches.clear();
        let mut start = 0;
        while start < draws.len() {
            let k = key(&draws[start]);
            let mut end = start + 1;
            // Cache membership splits depth batches, but must never reorder
            // otherwise identical coplanar instances in the colour pass.
            while end < draws.len() && key(&draws[end]) == k
                && draws[start].static_shadow == draws[end].static_shadow
            {
                end += 1;
            }
            self.batches.push((start, end));
            start = end;
        }
        if draws.len() > self.cap {
            self.cap = draws.len().next_power_of_two();
            self.instances = instances(&self.device, self.cap);
            self.instance_cache.clear();
        }
        self.instance_cache.truncate(draws.len());
        // Track the sorted GPU slots so a visibility or transparency reorder also invalidates them.
        // Coalesce short gaps and cap queue submissions for heavily fragmented updates.
        let mut dirty = engine_embedded::gpu::DirtySpans::<8>::new(8);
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
            dirty.mark(slot);
        }
        self.upload_bytes = 0;
        for (first, end) in dirty.iter() {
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
        #[cfg(feature = "opaque-depth-prefill")]
        {
            self.last_prefill_draws = 0;
            self.last_prefill_triangles = 0;
        }
        let timing = self
            .timer
            .as_mut()
            .and_then(|t| t.begin(self.shadow.enabled));
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.static_shadow.hit = false;
        if self.shadow.enabled {
            let cache = self.static_shadow.prepare(&self.device, &shadow_views, &draws);
            let rebuild = cache.is_some() && !self.static_shadow.hit;
            for baking in [true, false] {
                if baking && !rebuild {
                    continue;
                }
                let mut load = LoadOp::Clear(1.);
                if let Some(source) = cache.as_ref().filter(|_| !baking) {
                    encoder.copy_texture_to_texture(
                        source.texture().as_image_copy(),
                        self.shadow.view.texture().as_image_copy(),
                        source.texture().size(),
                    );
                    load = LoadOp::Load;
                }
                let mut writes = timing.map(|_| self.timer.as_ref().unwrap().writes(0));
                if let Some(times) = &mut writes {
                    if baking {
                        times.end_of_pass_write_index = None;
                    } else if rebuild {
                        times.beginning_of_pass_write_index = None;
                    }
                }
                let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                    label: Some(if baking { "Static far casters" } else { "Shadow atlas" }),
                    color_attachments: &[],
                    depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                        view: if baking { cache.as_ref().unwrap() } else { &self.shadow.view },
                        depth_ops: Some(Operations {
                            load,
                            store: StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: writes,
                    occlusion_query_set: None,
                });
                pass.set_pipeline(&self.shadow.pipeline);

                let side = cascades::SHADOW_MAP_SIDE as f32;
                let tile = side * cascades::TILE_WIDTH;
                enum Tile { Near, Far, Point }
                let (caster_planes, count) = mesh_bounds::caster_planes(planes, shadow_views.far, tile);
                let caster_planes = &caster_planes[..count];
                let mut opaque_pass = false;
                let mut draw_tile = |(buffer, bind): &(Buffer, BindGroup), light_vp, x, y, width, height, kind: Tile| {
                    let mut shadow_globals = frame.lighting.globals(light_vp, eye, false, &shadow_views);
                    Self::write_contact_cutouts(&self.contact_cutouts, &mut shadow_globals);
                    self.queue.write_buffer(buffer, 0, bytemuck::cast_slice(&shadow_globals));
                    pass.set_bind_group(0, bind, &[]);
                    pass.set_viewport(x, y, width, height, 0., 1.);
                    let mut batches = self.batches.iter().copied().peekable();
                    while let Some((start, mut end)) = batches.next() {
                        let d = &draws[start];
                        let cached = d.static_shadow && matches!(kind, Tile::Far);
                        if baking != cached { continue; }
                        if d.casts_shadow && d.model.mats[d.model.meshes[d.mesh].mat].mode < 2 {
                            let mesh = &d.model.meshes[d.mesh];
                            // A whole rigid mesh contributes one depth draw for all
                            // opaque parts. Alpha-tested, skinned and alternate index
                            // geometry retain their actual texture and topology.
                            let depth = if d.palette == 0 && d.model.original_indices {
                                &mesh.depth
                            } else {
                                &Depth::Single
                            };
                            let (center, half) = match depth {
                                Depth::Member => continue,
                                Depth::Batch(b) => (b.center, b.half),
                                Depth::Single => (mesh.center, mesh.half),
                            };
                            // Point-light faces have a perspective projection. For the
                            // sun, cull the near tile and off-screen far casters only.
                            let contributes = |first, last| {
                                baking || d.palette != 0 || matches!(kind, Tile::Point)
                                    || draws[first..last].iter().any(|item| {
                                        if matches!(kind, Tile::Near) {
                                            mesh_bounds::in_tile(light_vp * item.matrix, center, half)
                                        } else {
                                            item.visible || mesh_bounds::visible(caster_planes, item.matrix, center, half)
                                        }
                                    })
                            };
                            if !contributes(start, end) {
                                continue;
                            }
                            // The camera splits visible and hidden instances. Join
                            // adjacent survivors only after each passes tile culling.
                            while let Some(&(next, last)) = batches.peek() {
                                let other = &draws[next];
                                if !other.casts_shadow || other.model.cost_slot != d.model.cost_slot
                                    || other.mesh != d.mesh || other.palette != d.palette
                                    || (matches!(kind, Tile::Far) && other.static_shadow != d.static_shadow)
                                    || !contributes(next, last)
                                {
                                    break;
                                }
                                end = last;
                                batches.next();
                            }
                            let compact = matches!(depth, Depth::Batch(_));
                            if compact != opaque_pass {
                                opaque_pass = compact;
                                pass.set_pipeline(if compact { &self.shadow.opaque_pipeline } else { &self.shadow.pipeline });
                            }
                            let (vertices, indices, fmt, n) = if let Depth::Batch(b) = depth {
                                (&b.v, &b.i, IndexFormat::Uint32, b.n)
                            } else {
                                pass.set_bind_group(1, &d.model.mats[mesh.mat].bind, &[]);
                                pass.set_bind_group(2, &self.palettes[d.palette].1, &[]);
                                (&mesh.v, &mesh.i, mesh.fmt, mesh.n)
                            };
                            pass.set_vertex_buffer(0, vertices.slice(..));
                            pass.set_vertex_buffer(
                                1,
                                self.instances.slice(
                                    (start * size_of::<InstanceData>()) as u64
                                        ..(end * size_of::<InstanceData>()) as u64,
                                ),
                            );
                            pass.set_index_buffer(indices.slice(..), fmt);
                            pass.draw_indexed(0..n, 0, 0..(end - start) as u32);
                            self.costs[d.model.cost_slot].shadow.submit(n, end - start);
                            self.last_draws += 1;
                            self.last_triangles += (n as u64 / 3) * (end - start) as u64;
                        }
                    }
                };
                let sun_height = if local_views.is_some() { side * 0.5 } else { side };
                if let Some(near) = &self.near_shadow_globals {
                    if !baking { draw_tile(near, shadow_views.near, 0., 0., tile, sun_height, Tile::Near); }
                    draw_tile(&self.shadow.globals, shadow_views.far, tile, 0., tile, sun_height, Tile::Far);
                } else {
                    draw_tile(&self.shadow.globals, shadow_views.far, 0., 0., side, sun_height, Tile::Far);
                }
                if let (false, Some(views), Some(bindings)) = (baking, local_views, &self.local_shadow_globals) {
                    let face = side * 0.25;
                    for (i, (view, binding)) in views.into_iter().zip(bindings).enumerate() {
                        let x = (i % 4) as f32 * face;
                        let y = sun_height + (i / 4) as f32 * face;
                        draw_tile(binding, view, x, y, face, face, Tile::Point);
                    }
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
            if let Some([x, y, w, h]) = self.target_scissor {
                pass.set_scissor_rect(x, y, w, h);
            }
            pass.set_bind_group(0, &self.camera.1, &[]);
            pass.set_bind_group(3, &self.shadow.bind, &[]);
            let stride = size_of::<InstanceData>() as u64;
            let mut active_pipeline = None;
            let mut active_material = None;
            let mut active_palette = None;
            self.forward_order.prepare(&draws, &self.batches, eye, dir, proj);
            #[cfg(feature = "opaque-depth-prefill")]
            if self.opaque_depth_prefill {
                let mut prefilled = 0;
                for (start, end) in self.forward_order.ranges() {
                    if prefilled == OPAQUE_DEPTH_PREFILL_MAX {
                        break;
                    }
                    let d = &draws[start];
                    let mesh = &d.model.meshes[d.mesh];
                    let mat = &d.model.mats[mesh.mat];
                    if !opaque_prefill_candidate(d.visible, d.palette, mat.pipeline, mesh.n) {
                        continue;
                    }
                    let prefill = OPAQUE_PREFILL_PIPELINE + (mat.pipeline - 8);
                    if active_pipeline != Some(prefill) {
                        pass.set_pipeline(&self.pipelines[prefill]);
                        active_pipeline = Some(prefill);
                    }
                    let binding = (d.model.cost_slot, mesh.mat);
                    if active_material != Some(binding) {
                        pass.set_bind_group(1, &mat.bind, &[]);
                        active_material = Some(binding);
                    }
                    if active_palette != Some(d.palette) {
                        pass.set_bind_group(2, &self.palettes[d.palette].1, &[]);
                        active_palette = Some(d.palette);
                    }
                    pass.set_vertex_buffer(0, mesh.v.slice(..));
                    pass.set_vertex_buffer(
                        1,
                        self.instances
                            .slice(start as u64 * stride..end as u64 * stride),
                    );
                    pass.set_index_buffer(mesh.i.slice(..), mesh.fmt);
                    pass.draw_indexed(0..mesh.n, 0, 0..(end - start) as u32);
                    self.last_prefill_draws += 1;
                    self.last_prefill_triangles += (mesh.n as u64 / 3) * (end - start) as u64;
                    prefilled += 1;
                }
                active_pipeline = None;
                active_material = None;
                active_palette = None;
            }
            for (start, end) in self.forward_order.ranges() {
                let d = &draws[start];
                let mesh = &d.model.meshes[d.mesh];
                self.costs[d.model.cost_slot].forward.submit(mesh.n,end-start);
                self.last_draws += 1;
                self.last_triangles += (mesh.n as u64 / 3) * (end - start) as u64;
                let mat = &d.model.mats[mesh.mat];
                if active_pipeline != Some(mat.pipeline) {
                    pass.set_pipeline(&self.pipelines[mat.pipeline]);
                    active_pipeline = Some(mat.pipeline);
                }
                let binding = (d.model.cost_slot, mesh.mat);
                if active_material != Some(binding) {
                    pass.set_bind_group(1, &mat.bind, &[]);
                    active_material = Some(binding);
                }
                if active_palette != Some(d.palette) {
                    pass.set_bind_group(2, &self.palettes[d.palette].1, &[]);
                    active_palette = Some(d.palette);
                }
                pass.set_vertex_buffer(0, mesh.v.slice(..));
                pass.set_vertex_buffer(
                    1,
                    self.instances
                        .slice(start as u64 * stride..end as u64 * stride),
                );
                pass.set_index_buffer(mesh.i.slice(..), mesh.fmt);
                pass.draw_indexed(0..mesh.n, 0, 0..(end - start) as u32);
            }
            if self.debug_lines.len() != 0 {
                self.debug_lines.draw(&mut pass, &self.camera.1);
                self.last_draws += 1;
            }
        }
        if let Some(i) = timing {
            self.timer.as_ref().unwrap().resolve(i, &mut encoder)
        }
        Ok((encoder, timing))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod static_shadow_tests;

#[cfg(test)]
mod render_to_asset_tests {
    use super::*;

    fn entity(asset: Option<&str>, shape: Option<&str>, visible: bool) -> Entity {
        Entity {
            id: "e".into(),
            lod: None,
            shape: shape.map(Into::into),
            asset: asset.map(Into::into),
            position: [0.; 3],
            scale: [1.; 3],
            rotation: [0., 0., 0., 1.],
            color: [1.; 4],
            visible,
            animation: None,
            animation_layers: Vec::new(),
        }
    }

    #[test]
    fn frame_references_key_checks_only_visible_effective_keys() {
        let frame = Frame {
            entities: vec![
                entity(Some("mirror"), None, false),
                entity(Some("other"), None, true),
            ],
            ..Frame::default()
        };
        assert!(!frame_references_key(&frame, "mirror"));
        assert!(frame_references_key(&frame, "other"));

        let self_draw = Frame {
            entities: vec![entity(Some("mirror"), None, true)],
            ..Frame::default()
        };
        assert!(frame_references_key(&self_draw, "mirror"));

        let default_box = Frame {
            entities: vec![entity(None, None, true)],
            ..Frame::default()
        };
        assert!(frame_references_key(&default_box, "box"));
        assert!(!frame_references_key(&default_box, "mirror"));
    }

    fn assert_send<T: Send>() {}

    #[test]
    fn decoded_scene_is_send_and_decode_rejects_invalid_bytes() {
        assert_send::<DecodedScene>();
        assert!(DecodedScene::decode(b"not-a-glb").is_err());
    }

    #[test]
    fn clear_color_matches_format_and_linear_override() {
        let srgb_normal = clear_color_for(TextureFormat::Rgba8UnormSrgb, false);
        let srgb_linear = clear_color_for(TextureFormat::Rgba8UnormSrgb, true);
        assert_eq!(srgb_normal.r, LINEAR_CLEAR_RGB[0]);
        assert_eq!(srgb_linear.r, LINEAR_CLEAR_RGB[0]);

        let unorm_normal = clear_color_for(TextureFormat::Rgba8Unorm, false);
        let unorm_linear = clear_color_for(TextureFormat::Rgba8Unorm, true);
        assert!(unorm_normal.r > LINEAR_CLEAR_RGB[0]);
        assert_eq!(unorm_linear.r, LINEAR_CLEAR_RGB[0]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn build_quad_glb(unlit: bool, alpha_mode: &str, multi_material: bool) -> Vec<u8> {
        let mut bin = Vec::new();
        let positions: [[f32; 3]; 3] = [[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.]];
        let normals: [[f32; 3]; 3] = [[0., 0., 1.]; 3];
        let uvs: [[f32; 2]; 3] = [[0., 1.], [1., 1.], [0.5, 0.]];
        let indices: [u16; 3] = [0, 1, 2];
        bin.extend_from_slice(bytemuck::cast_slice(&positions));
        bin.extend_from_slice(bytemuck::cast_slice(&normals));
        bin.extend_from_slice(bytemuck::cast_slice(&uvs));
        bin.extend_from_slice(bytemuck::cast_slice(&indices));
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let mut mat0 = serde_json::json!({
            "alphaMode": alpha_mode,
            "pbrMetallicRoughness": { "baseColorFactor": [1.0, 1.0, 1.0, 1.0] }
        });
        if alpha_mode == "MASK" {
            mat0["alphaCutoff"] = serde_json::json!(0.5);
        }
        if unlit {
            mat0["extensions"] = serde_json::json!({ "KHR_materials_unlit": {} });
        }
        let mut materials = vec![mat0];
        let mut primitives = vec![serde_json::json!({
            "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 },
            "indices": 3,
            "material": 0
        })];
        if multi_material {
            let mut mat1 = serde_json::json!({
                "alphaMode": "OPAQUE",
                "pbrMetallicRoughness": { "baseColorFactor": [1.0, 1.0, 1.0, 1.0] }
            });
            if unlit {
                mat1["extensions"] = serde_json::json!({ "KHR_materials_unlit": {} });
            }
            materials.push(mat1);
            primitives.push(serde_json::json!({
                "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 },
                "indices": 3,
                "material": 1
            }));
        }
        let mut doc = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "mesh": 0 }],
            "meshes": [{ "primitives": primitives }],
            "materials": materials,
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": 36 },
                { "buffer": 0, "byteOffset": 36, "byteLength": 36 },
                { "buffer": 0, "byteOffset": 72, "byteLength": 24 },
                { "buffer": 0, "byteOffset": 96, "byteLength": 6 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-1.0, -1.0, 0.0], "max": [1.0, 1.0, 0.0] },
                { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC2" },
                { "bufferView": 3, "componentType": 5123, "count": 3, "type": "SCALAR" }
            ]
        });
        if unlit {
            doc["extensionsUsed"] = serde_json::json!(["KHR_materials_unlit"]);
        }
        let mut json = serde_json::to_vec(&doc).expect("glb json");
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let total = 12 + 8 + json.len() + 8 + bin.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&0x46546C67u32.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        out.extend_from_slice(&json);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
        out
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    #[ignore = "requires GPU"]
    fn gpu_opaque_depth_merges_only_compatible_draws() {
        let instance = Instance::new(&InstanceDescriptor {
            backends: Backends::PRIMARY,
            ..Default::default()
        });
        let mut renderer = pollster::block_on(Renderer::new(&instance, None, 64, 48)).unwrap();
        let mut target = view_target::ViewTarget::create(&renderer, 64, 48).unwrap();
        renderer.set_near_shadow_radius(None);
        for mode in ["OPAQUE", "MASK"] {
            renderer.install_glb(mode, &build_quad_glb(false, mode, true)).unwrap();
        }
        let mut check = |key: &str, renderer: &mut Renderer, expected: usize| {
            let frame: Frame = serde_json::from_value(serde_json::json!({
                "camera": {"eye":[0.,0.,5.], "target":[0.,0.,0.], "fov":45.},
                "lighting": {"shadows":true},
                "entities": [{"id":"fixture", "asset":key}]
            })).unwrap();
            target.render(renderer, &frame, 0., None, None).unwrap();
            assert_eq!(renderer.last_draws, expected, "{key}");
            assert_eq!(renderer.last_triangles, 4, "two forward and two shadow triangles");
        };
        check("OPAQUE", &mut renderer, 3);
        check("MASK", &mut renderer, 4);
        renderer.install_index_lod("OPAQUE", 1, &[3, 0, 2, 1, 0]).unwrap();
        renderer.select_index_lod("OPAQUE", 1).unwrap();
        check("OPAQUE", &mut renderer, 4);
        renderer.select_index_lod("OPAQUE", 0).unwrap();
        check("OPAQUE", &mut renderer, 3);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    #[ignore = "requires GPU"]
    fn gpu_render_to_asset_validates_reuses_resizes_and_unloads() {
        let instance = Instance::new(&InstanceDescriptor {
            backends: Backends::PRIMARY,
            ..Default::default()
        });
        let Ok(mut renderer) = pollster::block_on(Renderer::new(&instance, None, 64, 48)) else {
            return;
        };
        let empty = Frame::default();

        assert!(renderer.render_to_asset("missing", 32, 32, &empty, 0.).is_err());
        renderer.ensure_primitive("box");
        assert!(renderer.render_to_asset("box", 32, 32, &empty, 0.).is_err());

        renderer.install_glb("lit", &build_quad_glb(false, "OPAQUE", false)).unwrap();
        assert!(renderer.render_to_asset("lit", 32, 32, &empty, 0.).is_err());
        renderer.install_glb("blend", &build_quad_glb(true, "BLEND", false)).unwrap();
        assert!(renderer.render_to_asset("blend", 32, 32, &empty, 0.).is_err());
        renderer.install_glb("mask", &build_quad_glb(true, "MASK", false)).unwrap();
        assert!(renderer.render_to_asset("mask", 32, 32, &empty, 0.).is_err());
        renderer.install_glb("multi", &build_quad_glb(true, "OPAQUE", true)).unwrap();
        assert!(renderer.render_to_asset("multi", 32, 32, &empty, 0.).is_err());

        let valid = build_quad_glb(true, "OPAQUE", false);
        renderer.install_glb("mirror", &valid).unwrap();
        let initial_bind = renderer.models["mirror"].mats[0].bind.clone();

        assert!(renderer.render_to_asset("mirror", 0, 32, &empty, 0.).is_err());
        let self_frame = Frame {
            entities: vec![entity(Some("mirror"), None, true)],
            ..Frame::default()
        };
        assert!(renderer.render_to_asset("mirror", 32, 32, &self_frame, 0.).is_err());
        assert!(!renderer.view_targets.contains_key("mirror"));

        // First render creates the target and replaces the material bind group.
        renderer.render_to_asset("mirror", 32, 24, &empty, 0.).unwrap();
        let bind_1 = renderer.models["mirror"].mats[0].bind.clone();
        let tex_1 = renderer.view_targets["mirror"].target.texture().clone();
        assert_ne!(bind_1, initial_bind);

        // Same-size render reuses both the target texture and the bind group.
        let hidden_self = Frame {
            entities: vec![entity(Some("mirror"), None, false)],
            ..Frame::default()
        };
        renderer.render_to_asset("mirror", 32, 24, &hidden_self, 0.1).unwrap();
        assert_eq!(renderer.models["mirror"].mats[0].bind, bind_1);
        assert_eq!(renderer.view_targets["mirror"].target.texture(), &tex_1);

        // Rejected self-draw leaves target and bind group untouched.
        assert!(renderer.render_to_asset("mirror", 32, 24, &self_frame, 0.2).is_err());
        assert_eq!(renderer.models["mirror"].mats[0].bind, bind_1);
        assert_eq!(renderer.view_targets["mirror"].target.texture(), &tex_1);

        // Resize reallocates the target and rebuilds the bind group once.
        renderer.render_to_asset("mirror", 48, 32, &empty, 0.3).unwrap();
        let bind_2 = renderer.models["mirror"].mats[0].bind.clone();
        let tex_2 = renderer.view_targets["mirror"].target.texture().clone();
        assert_ne!(bind_2, bind_1);
        assert_ne!(tex_2, tex_1);
        assert_eq!(renderer.view_targets["mirror"].target.size(), (48, 32));

        renderer.render_to_asset("mirror", 48, 32, &empty, 0.4).unwrap();
        assert_eq!(renderer.models["mirror"].mats[0].bind, bind_2);
        assert_eq!(renderer.view_targets["mirror"].target.texture(), &tex_2);

        // Reinstalling the GLB drops the stale target.
        renderer.install_glb("mirror", &valid).unwrap();
        assert!(!renderer.view_targets.contains_key("mirror"));

        // Unloading releases both the target and the model.
        renderer.render_to_asset("mirror", 16, 16, &empty, 0.5).unwrap();
        assert!(renderer.view_targets.contains_key("mirror"));
        renderer.unload_glb("mirror");
        assert!(!renderer.view_targets.contains_key("mirror"));
        assert!(!renderer.models.contains_key("mirror"));
    }
}

#[cfg(any(target_vendor = "apple", target_os = "android", windows))]
pub use engine_embedded::gpu::native_surface;

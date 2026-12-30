use super::{scene_block, uniform, vertex_layouts};
use glam::{Mat4, Vec3};
use serde::Deserialize;
use wgpu::*;

#[derive(Deserialize, Clone, Copy)]
pub struct PointLight {
    pub position: [f32; 3],
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
}
#[derive(Deserialize, Clone)]
#[serde(default)]
pub struct Lighting {
    pub direction: [f32; 3],
    pub intensity: f32,
    pub ambient: f32,
    pub shadows: bool,
    /// Minimum world-space shadow coverage, [min, max]. Casters outside expand it.
    pub shadow_bounds: Option<[[f32; 3]; 2]>,
    pub environment: Option<engine_embedded::environment::Environment>,
    pub points: Vec<PointLight>,
}
impl Default for Lighting {
    fn default() -> Self {
        Self {
            direction: [0.35, 0.85, 0.5],
            intensity: 2.7,
            ambient: 0.31,
            shadows: false,
            shadow_bounds: None,
            environment: None,
            points: vec![],
        }
    }
}
impl Lighting {
    pub fn matrix(&self, min: Vec3, max: Vec3) -> Mat4 {
        // Keep the light projection stable across mesh swaps inside the authored
        // envelope. Never clip a caster when it moves outside that envelope.
        // Empty scenes pass ±∞ AABBs; prefer a finite shadow_bounds envelope.
        let (min, max) = match self.shadow_bounds.map(|b| b.map(Vec3::from)) {
            Some([lo, hi]) if lo.is_finite() && hi.is_finite() && lo.cmple(hi).all() => {
                if min.is_finite() && max.is_finite() {
                    (min.min(lo), max.max(hi))
                } else {
                    (lo, hi)
                }
            }
            _ => {
                if !min.is_finite() || !max.is_finite() {
                    return Mat4::IDENTITY;
                }
                (min, max)
            }
        };
        // Inverted or nonfinite extent has no usable light volume.
        if !min.is_finite() || !max.is_finite() || !min.cmple(max).all() {
            return Mat4::IDENTITY;
        }
        let c = (min + max) * 0.5;
        // Zero-area AABBs still need a positive ortho span for a stable depth map.
        let r = (max - min).length().max(0.1) * 0.52;
        let l = Vec3::from(self.direction)
            .try_normalize()
            .unwrap_or(Vec3::Y);
        // Near-vertical sunlight is parallel to the default up; swap to Z so
        // look_at_rh keeps a non-degenerate right axis.
        let up = if l.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
        let eye = c + l * (2. * r + 0.05);
        if !c.is_finite() || !eye.is_finite() {
            return Mat4::IDENTITY;
        }
        let light =
            Mat4::orthographic_rh(-r, r, -r, r, 0.01, 4. * r + 0.1) * Mat4::look_at_rh(eye, c, up);
        if light.is_finite() {
            light
        } else {
            Mat4::IDENTITY
        }
    }
    pub(crate) fn globals(
        &self,
        clip: Mat4,
        eye: Vec3,
        manual_gamma: bool,
        views: &crate::cascades::ShadowViews,
    ) -> Vec<f32> {
        let light_clip = views.far;
        let clip = if clip.is_finite() {
            clip
        } else {
            Mat4::IDENTITY
        };
        let light_clip = if light_clip.is_finite() {
            light_clip
        } else {
            Mat4::IDENTITY
        };
        let eye = if eye.is_finite() { eye } else { Vec3::ZERO };
        let intensity = if self.intensity.is_finite() {
            self.intensity
        } else {
            0.
        };
        let ambient = if self.ambient.is_finite() {
            self.ambient
        } else {
            0.
        };
        let mut data = Vec::with_capacity(SCENE_BYTES as usize / 4);
        data.extend(clip.to_cols_array());
        data.extend(eye.extend(1.).to_array());
        data.extend(
            Vec3::from(self.direction)
                .try_normalize()
                .unwrap_or(Vec3::Y)
                .extend(intensity)
                .to_array(),
        );
        data.extend([
            manual_gamma as u8 as f32,
            ambient,
            self.shadows as u8 as f32,
            self.points.len().min(4) as f32,
        ]);
        data.extend(light_clip.to_cols_array());
        crate::cascades::write_cascade_uniforms(&mut data, views);
        for i in 0..4 {
            match self.points.get(i) {
                Some(p) => {
                    let pos = Vec3::from(p.position);
                    let color = Vec3::from(p.color);
                    let range = if p.range.is_finite() { p.range } else { 0. };
                    let power = if p.intensity.is_finite() {
                        p.intensity
                    } else {
                        0.
                    };
                    if pos.is_finite() && color.is_finite() {
                        data.extend(pos.extend(range).to_array());
                        data.extend(color.extend(power).to_array());
                    } else {
                        data.extend([0.; 8]);
                    }
                }
                None => data.extend([0.; 8]),
            }
        }
        data.extend(engine_embedded::environment::Environment::uniforms(
            self.environment.as_ref(),
            eye.to_array(),
        ));
        // Count vec4 plus eight oriented boxes (two vec4s each). Callers overwrite the tail.
        data.extend([0.; CONTACT_CUTOUT_UNIFORM_FLOATS]);
        data
    }
}
/// Maximum oriented contact-cutout boxes stored after the environment block.
pub const MAX_CONTACT_CUTOUTS: usize = 8;
/// One count vec4 and two vec4s per box: `[x,y,z,halfHeight, rightX,rightZ,halfWidth,halfLength]`.
pub const CONTACT_CUTOUT_UNIFORM_FLOATS: usize = 4 + MAX_CONTACT_CUTOUTS * 8;
/// Pack a flat cutout list. Empty input clears. `right` must be a unit vector in XZ.
pub fn pack_contact_cutouts(boxes: &[f32]) -> Result<[f32; CONTACT_CUTOUT_UNIFORM_FLOATS], String> {
    if boxes.is_empty() {
        return Ok([0.; CONTACT_CUTOUT_UNIFORM_FLOATS]);
    }
    if boxes.len() % 8 != 0 {
        return Err("Contact cutouts require eight floats per box".into());
    }
    let count = boxes.len() / 8;
    if count > MAX_CONTACT_CUTOUTS {
        return Err("At most eight contact cutout boxes".into());
    }
    let mut packed = [0.; CONTACT_CUTOUT_UNIFORM_FLOATS];
    packed[0] = count as f32;
    for (i, box_) in boxes.chunks_exact(8).enumerate() {
        if !box_.iter().all(|v| v.is_finite()) {
            return Err("Contact cutout contains a non-finite value".into());
        }
        let &[x, y, z, half_height, right_x, right_z, half_width, half_length] = box_ else {
            return Err("Contact cutouts require eight floats per box".into());
        };
        if half_height <= 0. || half_width <= 0. || half_length <= 0. {
            return Err("Contact cutout half-extents must be positive".into());
        }
        let right_len2 = right_x * right_x + right_z * right_z;
        if (right_len2 - 1.).abs() > 1e-4 {
            return Err("Contact cutout right must be a unit vector in XZ".into());
        }
        let o = 4 + i * 8;
        packed[o..o + 8].copy_from_slice(&[x, y, z, half_height, right_x, right_z, half_width, half_length]);
    }
    Ok(packed)
}
use engine_embedded::environment::{PlanarLightmap, MAX_MAPS, MAX_TEXELS};
// One count, three vec4s per projection and a shared row-major RGB pool.
pub const LIGHTMAP_BYTES: u64 = 16 * (1 + 3 * MAX_MAPS + MAX_TEXELS) as u64;
pub fn lightmap_data(maps: &[PlanarLightmap]) -> Result<Vec<[f32; 4]>, String> {
    if maps.len() > MAX_MAPS || maps.iter().map(|m| m.pixels.len()).sum::<usize>() > MAX_TEXELS {
        return Err("Planar lightmap budget exceeded".into());
    }
    let mut data = vec![[0.; 4]; 1 + 3 * MAX_MAPS];
    data[0][0] = maps.len() as f32;
    for (i, m) in maps.iter().enumerate() {
        m.validate()?;
        let [x, y, z] = m.origin;
        let axis = match m.axis.as_str() {
            "" => 0.,
            "x" => 1.,
            "y" => 2.,
            "z" => 3.,
            "-x" => -1.,
            "-y" => -2.,
            _ => -3.,
        };
        data[1 + 3 * i] = [x, y, z, m.resolution as f32];
        data[2 + 3 * i] = [m.size[0], m.size[1], m.thickness, axis];
        data[3 + 3 * i][0] = (data.len() - 1 - 3 * MAX_MAPS) as f32;
        data.extend(m.pixels.iter().map(|&[r, g, b]| [r, g, b, 0.]));
    }
    Ok(data)
}
pub const SCENE_BYTES: u64 = 304
    + 4 * (crate::cascades::CASCADE_UNIFORM_FLOATS
        + engine_embedded::environment::UNIFORM_FLOATS
        + CONTACT_CUTOUT_UNIFORM_FLOATS) as u64;
pub struct Shadow {
    pub cube: super::reflection::Pair,
    pub lightmaps: Buffer,
    pub layout: BindGroupLayout,
    pub view: TextureView,
    pub bind: BindGroup,
    pub globals: (Buffer, BindGroup),
    pub pipeline: RenderPipeline,
    pub opaque_pipeline: RenderPipeline,
    pub enabled: bool,
    sampler: Sampler,
}
impl Shadow {
    pub fn new(
        device: &Device,
        camera: &BindGroupLayout,
        material: &BindGroupLayout,
        skin: &BindGroupLayout,
        shader: &ShaderModule,
    ) -> Self {
        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Shadow sampling"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Depth,
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Comparison),
                    count: None,
                },
                super::block(2, ShaderStages::FRAGMENT),
                super::block(3, ShaderStages::FRAGMENT),
                super::block(6, ShaderStages::FRAGMENT),
                BindGroupLayoutEntry {
                    binding: 7,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::Cube,
                        multisampled: false,
                    },
                    count: None,
                },
                BindGroupLayoutEntry {
                    binding: 4,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::Cube,
                        multisampled: false,
                    },
                    count: None,
                },
                BindGroupLayoutEntry {
                    binding: 5,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[camera, material, skin],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Directional shadow"),
            layout: Some(&pl),
            vertex: VertexState {
                module: shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &vertex_layouts(),
            },
            fragment: Some(FragmentState {
                module: shader,
                entry_point: Some("fs_shadow"),
                compilation_options: Default::default(),
                targets: &[],
            }),
            primitive: PrimitiveState::default(),
            depth_stencil: Some(DepthStencilState {
                format: TextureFormat::Depth24Plus,
                depth_write_enabled: true,
                depth_compare: CompareFunction::LessEqual,
                stencil: Default::default(),
                bias: DepthBiasState {
                    constant: 2,
                    slope_scale: 1.5,
                    clamp: 0.,
                },
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let opaque_pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[camera],
            push_constant_ranges: &[],
        });
        const DEPTH_POS: [VertexAttribute; 1] = vertex_attr_array![0 => Float32x3];
        let [_, instance_layout] = vertex_layouts();
        let opaque_pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Opaque directional shadow"),
            layout: Some(&opaque_pl),
            vertex: VertexState {
                module: shader,
                entry_point: Some("vs_depth"),
                compilation_options: Default::default(),
                buffers: &[
                    VertexBufferLayout {
                        array_stride: 12,
                        step_mode: VertexStepMode::Vertex,
                        attributes: &DEPTH_POS,
                    },
                    instance_layout,
                ],
            },
            fragment: Some(FragmentState {
                module: shader,
                entry_point: Some("fs_depth"),
                compilation_options: Default::default(),
                targets: &[],
            }),
            primitive: PrimitiveState::default(),
            depth_stencil: Some(DepthStencilState {
                format: TextureFormat::Depth24Plus,
                depth_write_enabled: true,
                depth_compare: CompareFunction::LessEqual,
                stencil: Default::default(),
                bias: DepthBiasState {
                    constant: 2,
                    slope_scale: 1.5,
                    clamp: 0.,
                },
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            compare: Some(CompareFunction::LessEqual),
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..Default::default()
        });
        let lightmaps = uniform(device, "Planar lightmaps", LIGHTMAP_BYTES);
        let cube = super::reflection::Pair::empty(device);
        let (view, bind) = Self::target(device, &layout, &sampler, &lightmaps, &cube, 1, false);
        Self {
            layout,
            view,
            bind,
            lightmaps,
            cube,
            globals: scene_block(device, camera, "Shadow scene"),
            pipeline,
            opaque_pipeline,
            enabled: false,
            sampler,
        }
    }
    fn target(
        device: &Device,
        layout: &BindGroupLayout,
        sampler: &Sampler,
        lightmaps: &Buffer,
        cube: &super::reflection::Pair,
        side: u32,
        copy_depth: bool,
    ) -> (TextureView, BindGroup) {
        let view = device
            .create_texture(&TextureDescriptor {
                label: Some("Directional depth map"),
                size: Extent3d {
                    width: side,
                    height: side,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Depth24Plus,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING
                    | if copy_depth { TextureUsages::COPY_DST } else { TextureUsages::empty() },
                view_formats: &[],
            })
            .create_view(&Default::default());
        let bind = Self::bindings(device, layout, sampler, lightmaps, cube, &view);
        (view, bind)
    }
    fn bindings(
        device: &Device,
        layout: &BindGroupLayout,
        sampler: &Sampler,
        lightmaps: &Buffer,
        cube: &super::reflection::Pair,
        view: &TextureView,
    ) -> BindGroup {
        device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(view),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(sampler),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: lightmaps.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: cube.first.params.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 4,
                    resource: BindingResource::TextureView(&cube.first.view),
                },
                BindGroupEntry {
                    binding: 6,
                    resource: cube
                        .second
                        .as_ref()
                        .map_or(&cube.disabled, |c| &c.params)
                        .as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 7,
                    resource: BindingResource::TextureView(
                        cube.second.as_ref().map_or(&cube.first.view, |c| &c.view),
                    ),
                },
                BindGroupEntry {
                    binding: 5,
                    resource: BindingResource::Sampler(&cube.first.sampler),
                },
            ],
        })
    }
    pub fn reflection(
        &mut self,
        device: &Device,
        queue: &Queue,
        source: &[engine_embedded::environment::ReflectionProbe],
    ) -> Result<(), String> {
        if self.cube.update(device, queue, source)? {
            self.bind = Self::bindings(
                device,
                &self.layout,
                &self.sampler,
                &self.lightmaps,
                &self.cube,
                &self.view,
            );
        }
        Ok(())
    }
    pub fn set_enabled(&mut self, device: &Device, enabled: bool, auxiliary: bool, copy_depth: bool) {
        // A mirror can opt out of shadows without evicting the main view's
        // atlas. A regular unshadowed frame still releases full-size depth.
        self.enabled = enabled;
        if auxiliary && !enabled {
            return;
        }
        let side = if enabled { crate::cascades::SHADOW_MAP_SIDE } else { 1 };
        let texture = self.view.texture();
        if texture.width() != side || (enabled && copy_depth && !texture.usage().contains(TextureUsages::COPY_DST)) {
            (self.view, self.bind) = Self::target(
                device,
                &self.layout,
                &self.sampler,
                &self.lightmaps,
                &self.cube,
                side,
                enabled && copy_depth,
            );
        }
    }
}

#[cfg(test)]
mod environment_tests {
    use super::*;

    #[test]
    fn uniform_layout_matches_shader_and_legacy_exposure_is_neutral() {
        let light = Lighting::default();
        let views = crate::cascades::ShadowViews {
            far: Mat4::IDENTITY,
            ..crate::cascades::ShadowViews::default()
        };
        let data = light.globals(Mat4::IDENTITY, Vec3::ZERO, false, &views);
        assert_eq!(data.len() * 4, SCENE_BYTES as usize);
        let env = crate::cascades::CASCADE_UNIFORM_OFFSET_FLOATS + 24 + 32;
        assert_eq!(data[env + 3], 1.);
        assert_eq!(data[env + 7], -1.);
        let cut = data.len() - CONTACT_CUTOUT_UNIFORM_FLOATS;
        assert_eq!(data[cut], 0.);
        assert!(data[cut..].iter().all(|v| *v == 0.));
    }

    #[test]
    fn hidden_contact_sources_are_skipped() {
        let light: Lighting = serde_json::from_str(
            r#"{"environment":{
          "outside":{"sky":[1,1,1],"ground":[0,0,0]},
          "contacts":[
            {"entity":"gone","radius":1,"height":1,"strength":1},
            {"entity":"actor","offset":[0,-1,0],"radius":0.4,"height":0.1,"strength":0.5}
          ]
        }}"#,
        )
        .unwrap();
        let env = light.environment.unwrap();
        let mut data = engine_embedded::environment::Environment::uniforms(Some(&env), [0.; 3]);
        env.write_contacts(&mut data, |id| (id == "actor").then_some([2., 1., 3.]));
        assert_eq!(data[9], 1.);
        let i = engine_embedded::environment::CONTACT_OFFSET;
        assert_eq!(data[i..i + 6], [2., 0., 3., 0.4, 0.1, 0.5]);
    }
}

#[test]
fn projections_pack_mixed_sizes_without_crossing_the_webgl_uniform_limit() {
    let map = |resolution: u32, axis: &str, value: f32| PlanarLightmap {
        receiver: None,
        origin: [0.; 3],
        axis: axis.into(),
        size: [2., 3.],
        thickness: 0.1,
        resolution,
        pixels: vec![[value; 3]; (resolution * resolution) as usize],
    };
    let data = lightmap_data(&[map(2, "y", 1.), map(3, "-z", 2.)]).unwrap();
    assert_eq!(data[0][0], 2.);
    assert_eq!(data[5][3], -3.);
    assert_eq!(data[6][0], 4.);
    let start = 1 + 3 * MAX_MAPS;
    assert_eq!(data[start + 3][0], 1.);
    assert_eq!(data[start + 4][0], 2.);
    assert_eq!(data.len(), start + 13);
    assert!(LIGHTMAP_BYTES <= 16384);
    assert!(lightmap_data(&vec![map(16, "x", 0.); 4]).is_err());
    assert!(lightmap_data(&vec![map(2, "x", 0.); 9]).is_err());
}

#[cfg(test)]
mod shadow_bounds_tests {
    use super::*;

    #[test]
    fn stable_inside_and_expands_for_outside_casters() {
        let mut light = Lighting::default();
        let auto = light.matrix(-Vec3::ONE, Vec3::ONE);
        light.shadow_bounds = Some([[-3.; 3], [3.; 3]]);
        let fixed = light.matrix(-Vec3::ONE, Vec3::ONE);
        assert_ne!(fixed, auto);
        assert_eq!(fixed, light.matrix(Vec3::ZERO, Vec3::splat(2.)));
        assert_eq!(
            light.matrix(Vec3::ZERO, Vec3::splat(5.)),
            Lighting::default().matrix(Vec3::splat(-3.), Vec3::splat(5.))
        );
        light.shadow_bounds = Some([[1.; 3], [-1.; 3]]);
        assert_eq!(auto, light.matrix(-Vec3::ONE, Vec3::ONE));
    }

    #[test]
    fn empty_scene_uses_shadow_bounds_or_identity() {
        let empty_lo = Vec3::splat(f32::INFINITY);
        let empty_hi = Vec3::splat(f32::NEG_INFINITY);
        assert_eq!(
            Lighting::default().matrix(empty_lo, empty_hi),
            Mat4::IDENTITY
        );
        let mut light = Lighting::default();
        light.shadow_bounds = Some([[-2.; 3], [4.; 3]]);
        assert_eq!(
            light.matrix(empty_lo, empty_hi),
            Lighting::default().matrix(Vec3::splat(-2.), Vec3::splat(4.))
        );
    }
}

#[cfg(test)]
mod matrix_stability_tests {
    use super::*;

    fn assert_finite_mat4(m: Mat4) {
        assert!(m.is_finite(), "light matrix must be finite");
        for v in m.to_cols_array() {
            assert!(v.is_finite() && !v.is_nan());
        }
    }

    fn corners(min: Vec3, max: Vec3) -> [Vec3; 8] {
        [
            Vec3::new(min.x, min.y, min.z),
            Vec3::new(max.x, min.y, min.z),
            Vec3::new(min.x, max.y, min.z),
            Vec3::new(max.x, max.y, min.z),
            Vec3::new(min.x, min.y, max.z),
            Vec3::new(max.x, min.y, max.z),
            Vec3::new(min.x, max.y, max.z),
            Vec3::new(max.x, max.y, max.z),
        ]
    }

    #[test]
    fn uploaded_matrices_have_no_nan() {
        let cases = [
            Lighting {
                direction: [0., 0., 0.],
                ..Lighting::default()
            },
            Lighting {
                direction: [0., 1., 0.],
                ..Lighting::default()
            },
            Lighting {
                direction: [0., -1., 0.],
                ..Lighting::default()
            },
            Lighting {
                direction: [f32::NAN, 1., 0.],
                intensity: f32::INFINITY,
                ambient: f32::NAN,
                ..Lighting::default()
            },
            Lighting {
                direction: [f32::INFINITY, f32::NEG_INFINITY, 0.],
                ..Lighting::default()
            },
        ];
        for light in cases {
            let m = light.matrix(-Vec3::ONE, Vec3::ONE);
            assert_finite_mat4(m);
            let zero = light.matrix(Vec3::ZERO, Vec3::ZERO);
            assert_finite_mat4(zero);
            let views = crate::cascades::ShadowViews {
                far: m,
                ..crate::cascades::ShadowViews::default()
            };
            let data = light.globals(m, Vec3::ZERO, false, &views);
            assert!(data.iter().all(|v| v.is_finite() && !v.is_nan()));
            let bad_views = crate::cascades::ShadowViews {
                far: Mat4::from_cols_array(&[f32::INFINITY; 16]),
                ..crate::cascades::ShadowViews::default()
            };
            let bad = light.globals(
                Mat4::from_cols_array(&[f32::NAN; 16]),
                Vec3::splat(f32::NAN),
                true,
                &bad_views,
            );
            assert!(bad.iter().all(|v| v.is_finite() && !v.is_nan()));
        }
    }

    #[test]
    fn light_space_spans_shadow_bounds() {
        let mut light = Lighting {
            direction: [0.2, 0.9, 0.3],
            shadow_bounds: Some([[-3., -1., -2.], [5., 4., 1.]]),
            ..Lighting::default()
        };
        let lo = Vec3::new(-3., -1., -2.);
        let hi = Vec3::new(5., 4., 1.);
        let m = light.matrix(Vec3::ZERO, Vec3::ONE);
        assert_finite_mat4(m);
        for p in corners(lo, hi) {
            let c = m.project_point3(p);
            assert!(
                c.is_finite()
                    && c.x >= -1.001
                    && c.x <= 1.001
                    && c.y >= -1.001
                    && c.y <= 1.001
                    && c.z >= -0.001
                    && c.z <= 1.001,
                "corner {p:?} -> {c:?} outside light clip"
            );
        }
        light.direction = [0., 1., 0.];
        let vertical = light.matrix(lo, hi);
        assert_finite_mat4(vertical);
        for p in corners(lo, hi) {
            let c = vertical.project_point3(p);
            assert!(c.is_finite() && c.x.abs() <= 1.001 && c.y.abs() <= 1.001);
            assert!((-0.001..=1.001).contains(&c.z));
        }
    }

    #[test]
    fn zero_direction_falls_back_stably() {
        let zero = Lighting {
            direction: [0., 0., 0.],
            ..Lighting::default()
        };
        let up = Lighting {
            direction: [0., 1., 0.],
            ..Lighting::default()
        };
        let min = -Vec3::ONE;
        let max = Vec3::ONE;
        assert_eq!(zero.matrix(min, max), up.matrix(min, max));
        let id_views = crate::cascades::ShadowViews::default();
        let zg = zero.globals(Mat4::IDENTITY, Vec3::ZERO, false, &id_views);
        let ug = up.globals(Mat4::IDENTITY, Vec3::ZERO, false, &id_views);
        assert_eq!(&zg[20..24], &ug[20..24]);
        assert_eq!(&zg[20..23], &[0., 1., 0.]);
        let nan_dir = Lighting {
            direction: [f32::NAN, f32::NAN, f32::NAN],
            ..Lighting::default()
        };
        assert_eq!(nan_dir.matrix(min, max), up.matrix(min, max));
    }

    #[test]
    fn inverted_bounds_without_envelope_are_identity() {
        assert_eq!(
            Lighting::default().matrix(Vec3::ONE, -Vec3::ONE),
            Mat4::IDENTITY
        );
    }

    #[test]
    fn nonfinite_point_lamps_are_skipped() {
        let light = Lighting {
            points: vec![PointLight {
                position: [f32::NAN, 0., 0.],
                color: [1., 1., 1.],
                intensity: 2.,
                range: 3.,
            }],
            ..Lighting::default()
        };
        let data = light.globals(
            Mat4::IDENTITY,
            Vec3::ZERO,
            false,
            &crate::cascades::ShadowViews::default(),
        );
        assert!(data.iter().all(|v| v.is_finite()));
        assert_eq!(&data[68..76], &[0.; 8]);
    }
}

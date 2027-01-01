//! glTF source meshes stay in node-local coordinates so repeated nodes share GPU buffers.
#[path = "pose_graph.rs"]
pub mod pose_graph;
#[path = "retarget.rs"]
pub mod retarget;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec3, Vec4};
use gltf::{
    animation::{util::ReadOutputs, Interpolation},
    image::Format,
    mesh::Mode,
};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
    pub joints: [u16; 4],
    pub weights: [f32; 4],
    pub atlas_uv: [f32;2],
}
#[derive(Clone, Debug, PartialEq)]
pub struct Primitive {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub material: usize,
}
#[derive(Clone, Copy)]
pub struct Material {
    pub color: [f32; 4],
    pub emissive: [f32; 3],
    pub base: Option<crate::texture::Map>,
    pub mr: Option<crate::texture::Map>,
    pub normal: Option<crate::texture::Map>,
    pub base_uv: u8,
    pub mr_uv: u8,
    pub normal_uv: u8,
    pub normal_scale: f32,
    /// Preserve tangent-space relief at close range and high pixel densities.
    pub stable_normal_map: bool,
    pub roughness: f32,
    pub metallic: f32,
    pub unlit: bool,
    pub cutoff: f32,
    pub blend: bool,
    pub double_sided: bool,
    pub clearcoat: f32,
    pub clearcoat_roughness: f32,
    /// Opt-in foliage discard inside scene contact-cutout boxes.
    pub contact_cutout: bool,
    /// Opt-in: draw and receive shadows without casting or joining rigid depth batches.
    pub shadow_receiver_only: bool,
}
impl Default for Material {
    fn default() -> Self {
        Self {
            color: [1.; 4],
            emissive: [0.; 3],
            base: None,
            mr: None,
            normal: None,
            base_uv: 0,
            mr_uv: 0,
            normal_uv: 0,
            normal_scale: 1.,
            stable_normal_map: false,
            roughness: 1.,
            metallic: 0.,
            unlit: false,
            cutoff: -1.,
            blend: false,
            double_sided: false,
            clearcoat: 0.,
            clearcoat_roughness: 0.,
            contact_cutout: false,
            shadow_receiver_only: false,
        }
    }
}
impl Material {
    /// Validate that all scalar parameters are finite and UV sets are within 0..=1.
    pub fn validate(&self) -> Result<(), String> {
        if self.base_uv > 1 || self.mr_uv > 1 || self.normal_uv > 1 {
            return Err("Material UV set must be 0 or 1".into());
        }
        if !self.color.iter().all(|v| v.is_finite())
            || !self.emissive.iter().all(|v| v.is_finite() && *v >= 0.)
            || !self.roughness.is_finite()
            || !self.metallic.is_finite()
            || !self.normal_scale.is_finite()
            || !self.cutoff.is_finite()
            || !self.clearcoat.is_finite()
            || !self.clearcoat_roughness.is_finite()
        {
            return Err("Material contains non-finite or invalid scalar values".into());
        }
        Ok(())
    }

    /// Pack shader uniform rows matching `struct Mat` in `shader.wgsl`.
    pub fn uniform_data(&self) -> [[f32; 4]; 5] {
        [
            self.color,
            [
                self.roughness,
                self.metallic,
                self.unlit as u8 as f32,
                self.cutoff,
            ],
            [
                self.normal.is_some() as u8 as f32,
                self.base_uv as f32,
                self.mr_uv as f32,
                self.normal_uv as f32,
            ],
            [
                self.emissive[0],
                self.emissive[1],
                self.emissive[2],
                self.normal_scale,
            ],
            [
                self.clearcoat,
                self.clearcoat_roughness,
                self.stable_normal_map as u8 as f32,
                self.contact_cutout as u8 as f32,
            ],
        ]
    }
}
pub struct Image {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}
#[derive(Clone, Copy)]
pub struct Node {
    pub transform: Mat4,
    pub trs: (Vec3, Quat, Vec3),
    pub parent: Option<usize>,
    pub mesh: Option<usize>,
    pub skin: Option<usize>,
}
pub struct Skin {
    pub joints: Vec<usize>,
    pub inverse: Vec<Mat4>,
}
pub enum Property {
    Translation,
    Rotation,
    Scale,
}
pub struct Channel {
    node: usize,
    property: Property,
    times: Vec<f32>,
    values: Vec<Vec4>,
    interpolation: Interpolation,
}
#[derive(Default)]
pub struct Clip {
    pub name: String,
    duration: f32,
    channels: Vec<Channel>,
}
pub struct Skeleton {
    pub nodes: Vec<Node>,
    pub order: Vec<usize>,
    pub roots_meshes: Vec<Vec<usize>>,
    pub skins: Vec<Skin>,
    pub clips: Vec<Clip>,
}
pub struct Asset {
    pub primitives: Vec<Primitive>,
    pub materials: Vec<Material>,
    pub images: Vec<Image>,
    pub skeleton: Skeleton,
}

#[derive(serde::Deserialize)]
pub struct AnimationLayer {
    pub clip: String,
    pub time: f32,
    pub weight: f32,
    #[serde(default = "crate::yes")]
    pub looping: bool,
}

#[path="asset_tween.rs"]
pub(crate) mod tween;
type Trs = (Vec3, Quat, Vec3);
impl Clip {
    fn sample(&self, time: f32, looping: bool, local: &mut [Trs], touched: &mut [bool]) {
        let time = if looping && self.duration > 0. {
            time.rem_euclid(self.duration)
        } else {
            time.clamp(0., self.duration)
        };
        for c in &self.channels {
            let v = c.sample(time);
            let item = &mut local[c.node];
            touched[c.node] = true;
            match c.property {
                Property::Translation => item.0 = v.truncate(),
                Property::Scale => item.2 = v.truncate(),
                Property::Rotation => item.1 = Quat::from_array(v.to_array()).normalize(),
            }
        }
    }
}

impl Skeleton {
    fn selected(&self, name: Option<&str>) -> Option<&Clip> {
        match name {
            Some(name) => self.clips.iter().find(|clip| clip.name == name),
            None => self.clips.first(),
        }
    }
    pub fn pose(&self, selected: Option<&str>, time: f32) -> Vec<Mat4> {
        let mut scratch = PoseScratch::default();
        scratch.single_pose(self, self.selected(selected), time, true);
        scratch.finish(self);
        scratch.matrices
    }

    pub fn blend_pose(&self, layers: &[AnimationLayer]) -> Result<Vec<Mat4>, String> {
        let mut scratch = PoseScratch::default();
        scratch.blend(self, layers)?;
        scratch.finish(self);
        Ok(scratch.matrices)
    }
}

/// One transient pose workspace per renderer, reused across characters and frames.
#[derive(Default)]
pub struct PoseScratch {
    matrices: Vec<Mat4>,
    local: Vec<Trs>,
    sample: Vec<Trs>,
    touched: Vec<bool>,
}

impl PoseScratch {
    pub(crate) fn evaluate(
        &mut self,
        sk: &Skeleton,
        selected: Option<&str>,
        time: f32,
        layers: &[AnimationLayer],
    ) -> Result<&[Mat4], String> {
        self.sample_local(sk, selected, time, layers)?;
        self.finish(sk);
        Ok(&self.matrices)
    }

    pub(crate) fn sample_local(
        &mut self,
        sk: &Skeleton,
        selected: Option<&str>,
        time: f32,
        layers: &[AnimationLayer],
    ) -> Result<(), String> {
        if layers.is_empty() {
            self.single_pose(sk, sk.selected(selected), time, true);
        } else {
            self.blend(sk, layers)?;
        }
        Ok(())
    }

    fn reset(&mut self, sk: &Skeleton) {
        self.local.clear();
        self.local.extend(sk.nodes.iter().map(|n| n.trs));
        self.touched.clear();
        self.touched.resize(sk.nodes.len(), false);
    }

    fn single_pose(&mut self, sk: &Skeleton, clip: Option<&Clip>, time: f32, looping: bool) {
        self.reset(sk);
        if let Some(clip) = clip {
            clip.sample(time, looping, &mut self.local, &mut self.touched);
        }
    }

    fn blend(&mut self, sk: &Skeleton, layers: &[AnimationLayer]) -> Result<(), String> {
        self.reset(sk);
        let mut total = 0f64;
        for layer in layers {
            if !layer.time.is_finite() || !layer.weight.is_finite() || layer.weight < 0. {
                return Err("Invalid animation layer time or weight".into());
            }
            let mut matches = sk.clips.iter().filter(|clip| clip.name == layer.clip);
            let clip = matches
                .next()
                .ok_or_else(|| format!("Missing animation clip {}", layer.clip))?;
            if matches.next().is_some() {
                return Err(format!("Ambiguous animation clip {}", layer.clip));
            }
            if layer.weight == 0. {
                continue;
            }
            if total == 0. {
                clip.sample(
                    layer.time,
                    layer.looping,
                    &mut self.local,
                    &mut self.touched,
                );
            } else {
                self.sample.clear();
                self.sample.extend(sk.nodes.iter().map(|n| n.trs));
                clip.sample(
                    layer.time,
                    layer.looping,
                    &mut self.sample,
                    &mut self.touched,
                );
                let factor = (f64::from(layer.weight) / (total + f64::from(layer.weight))) as f32;
                for (joint, other) in self.local.iter_mut().zip(&self.sample) {
                    joint.0 = joint.0.lerp(other.0, factor);
                    joint.1 = joint.1.slerp(other.1, factor).normalize();
                    joint.2 = joint.2.lerp(other.2, factor);
                }
            }
            total += f64::from(layer.weight);
        }
        if total == 0. {
            return Err("Animation blend has no contributing clips".into());
        }
        Ok(())
    }

    fn finish(&mut self, sk: &Skeleton) {
        self.matrices.clear();
        self.matrices
            .extend(self.local.iter().enumerate().map(|(i, &(t, r, s))| {
                if self.touched[i] {
                    Mat4::from_scale_rotation_translation(s, r, t)
                } else {
                    sk.nodes[i].transform
                }
            }));
        for &i in &sk.order {
            if let Some(parent) = sk.nodes[i].parent {
                self.matrices[i] = self.matrices[parent] * self.matrices[i];
            }
        }
    }
}
impl Channel {
    fn sample(&self, t: f32) -> Vec4 {
        let a = self.times.partition_point(|v| *v <= t).saturating_sub(1);
        let b = (a + 1).min(self.times.len() - 1);
        let dt = self.times[b] - self.times[a];
        let f = if dt > 0. {
            ((t - self.times[a]) / dt).clamp(0., 1.)
        } else {
            0.
        };
        match self.interpolation {
            Interpolation::Step => self.values[a],
            Interpolation::CubicSpline => {
                let f2 = f * f;
                let f3 = f2 * f;
                self.values[a * 3 + 1] * (2. * f3 - 3. * f2 + 1.)
                    + self.values[a * 3 + 2] * (dt * (f3 - 2. * f2 + f))
                    + self.values[b * 3 + 1] * (-2. * f3 + 3. * f2)
                    + self.values[b * 3] * (dt * (f3 - f2))
            }
            Interpolation::Linear if matches!(self.property, Property::Rotation) => {
                let q = Quat::from_array(self.values[a].to_array())
                    .slerp(Quat::from_array(self.values[b].to_array()), f);
                Vec4::from_array(q.to_array())
            }
            Interpolation::Linear => self.values[a].lerp(self.values[b], f),
        }
    }
}
impl Asset {
    pub fn load(bytes: &[u8]) -> Result<Self, String> {
        Self::load_marked(bytes, &mut Vec::new(), &mut Vec::new())
    }
    pub(crate) fn load_marked(
        bytes: &[u8],
        marked: &mut Vec<usize>,
        clusters: &mut Vec<Option<super::cluster_lod::Cluster>>,
    ) -> Result<Self, String> {
        let (doc, buffers, images) = gltf::import_slice(bytes).map_err(|e| e.to_string())?;
        Self::from_imported(&doc, &buffers, images, marked, clusters)
    }

    fn from_imported(
        doc: &gltf::Document,
        buffers: &[gltf::buffer::Data],
        images: Vec<gltf::image::Data>,
        marked: &mut Vec<usize>,
        clusters: &mut Vec<Option<super::cluster_lod::Cluster>>,
    ) -> Result<Self, String> {
        *clusters = super::cluster_lod::Cluster::read(doc)?;
        if let Some(ext) = doc
            .extensions_required()
            .find(|e| *e != "KHR_materials_unlit" && *e != "KHR_materials_clearcoat")
        {
            return Err(format!("Unsupported required glTF extension: {ext}"));
        }
        let images = images
            .into_iter()
            .map(convert_image)
            .collect::<Result<Vec<_>, _>>()?;
        let mut parts = MeshParts::new(doc)?;
        parts.read(doc, buffers, usize::MAX)?;
        marked.extend_from_slice(&parts.marked);
        Self::assemble(doc, buffers, images, parts)
    }

    fn assemble(
        doc: &gltf::Document,
        buffers: &[gltf::buffer::Data],
        images: Vec<Image>,
        parts: MeshParts,
    ) -> Result<Self, String> {
        let MeshParts {
            materials,
            primitives,
            meshes,
            ..
        } = parts;
        let mut nodes: Vec<_> = doc
            .nodes()
            .map(|n| {
                let t = n.transform();
                let matrix = Mat4::from_cols_array_2d(&t.clone().matrix());
                let (p, q, s) = t.decomposed();
                Node {
                    transform: matrix,
                    trs: (p.into(), Quat::from_array(q), s.into()),
                    parent: None,
                    mesh: n.mesh().map(|m| m.index()),
                    skin: n.skin().map(|s| s.index()),
                }
            })
            .collect();
        let mut order = Vec::new();
        let scene = doc
            .default_scene()
            .or_else(|| doc.scenes().next())
            .ok_or("No glTF scene")?;
        let mut stack: Vec<_> = scene.nodes().map(|n| (n, None)).collect();
        let mut visited = vec![false; nodes.len()];
        while let Some((n, parent)) = stack.pop() {
            let i = n.index();
            if visited[i] {
                return Err("Repeated node in scene hierarchy".into());
            }
            visited[i] = true;
            nodes[i].parent = parent;
            order.push(i);
            stack.extend(n.children().map(|c| (c, Some(i))));
        }
        let mut skins = Vec::new();
        for s in doc.skins() {
            let joints = s.joints().map(|n| n.index()).collect::<Vec<_>>();
            if joints.len() > 64 {
                return Err("Skin exceeds 64 joints per mesh".into());
            }
            let inverse = s
                .reader(|b| Some(&buffers[b.index()]))
                .read_inverse_bind_matrices()
                .map(|v| v.map(|m| Mat4::from_cols_array_2d(&m)).collect())
                .unwrap_or_else(|| vec![Mat4::IDENTITY; joints.len()]);
            if inverse.len() != joints.len() {
                return Err("Invalid inverse bind count".into());
            }
            skins.push(Skin { joints, inverse });
        }
        let mut clips = Vec::new();
        for a in doc.animations() {
            let mut clip = Clip {
                name: a.name().unwrap_or("").into(),
                ..Default::default()
            };
            for c in a.channels() {
                let reader = c.reader(|b| Some(&buffers[b.index()]));
                let times: Vec<_> = reader
                    .read_inputs()
                    .ok_or("Missing animation times")?
                    .collect();
                if times.is_empty() || times.windows(2).any(|w| w[1] <= w[0]) {
                    return Err("Invalid animation times".into());
                }
                let (property, values): (Property, Vec<Vec4>) =
                    match reader.read_outputs().ok_or("Missing animation outputs")? {
                        ReadOutputs::Translations(v) => (
                            Property::Translation,
                            v.map(|s| Vec3::from(s).extend(0.)).collect(),
                        ),
                        ReadOutputs::Rotations(v) => (
                            Property::Rotation,
                            v.into_f32().map(Vec4::from_array).collect(),
                        ),
                        ReadOutputs::Scales(v) => (
                            Property::Scale,
                            v.map(|s| Vec3::from(s).extend(0.)).collect(),
                        ),
                        ReadOutputs::MorphTargetWeights(_) => {
                            return Err("Morph target animation is unsupported".into())
                        }
                    };
                let interpolation = c.sampler().interpolation();
                if values.len()
                    != times.len()
                        * if interpolation == Interpolation::CubicSpline {
                            3
                        } else {
                            1
                        }
                {
                    return Err("Invalid animation sample count".into());
                }
                clip.duration = clip.duration.max(*times.last().unwrap());
                clip.channels.push(Channel {
                    node: c.target().node().index(),
                    property,
                    times,
                    values,
                    interpolation,
                });
            }
            clips.push(clip);
        }
        Ok(Self {
            primitives,
            materials,
            images,
            skeleton: Skeleton {
                nodes,
                order,
                skins,
                clips,
                roots_meshes: meshes,
            },
        })
    }
}

fn convert_image(img: gltf::image::Data) -> Result<Image, String> {
    let count = img.width as usize * img.height as usize;
    let mut out = if matches!(img.format, Format::R8G8B8A8) {
        Vec::new()
    } else {
        Vec::with_capacity(count * 4)
    };
    match img.format {
        Format::R8G8B8A8 => out = img.pixels,
        Format::R8G8B8 => {
            for p in img.pixels.chunks_exact(3) {
                out.extend_from_slice(p);
                out.push(255);
            }
        }
        Format::R8 => {
            for x in img.pixels {
                out.extend_from_slice(&[x, x, x, 255]);
            }
        }
        Format::R8G8 => {
            for p in img.pixels.chunks_exact(2) {
                out.extend_from_slice(&[p[0], p[0], p[0], p[1]]);
            }
        }
        _ => return Err("Textures must use 8-bit channels".into()),
    }
    Ok(Image {
        rgba: out,
        width: img.width,
        height: img.height,
    })
}

struct MeshParts {
    materials: Vec<Material>,
    primitives: Vec<Primitive>,
    meshes: Vec<Vec<usize>>,
    marked: Vec<usize>,
}

impl MeshParts {
    fn new(doc: &gltf::Document) -> Result<Self, String> {
        let uv_set = |coord: u32| -> Result<u8, String> {
            match coord {
                0 | 1 => Ok(coord as u8),
                _ => Err(format!(
                    "Unsupported TEXCOORD_{coord}; only TEXCOORD_0 and TEXCOORD_1 are supported"
                )),
            }
        };
        let mut materials = Vec::new();
        for mat in doc.materials() {
            let p = mat.pbr_metallic_roughness();
            let base = p.base_color_texture();
            let mr = p.metallic_roughness_texture();
            let normal = mat.normal_texture();
            let base_uv = base
                .as_ref()
                .map(|t| uv_set(t.tex_coord()))
                .transpose()?
                .unwrap_or(0);
            let mr_uv = mr
                .as_ref()
                .map(|t| uv_set(t.tex_coord()))
                .transpose()?
                .unwrap_or(0);
            let normal_uv = normal
                .as_ref()
                .map(|t| uv_set(t.tex_coord()))
                .transpose()?
                .unwrap_or(0);
            let normal_scale = normal.as_ref().map_or(1., |t| t.scale());
            // gltf 1.4 exposes the optional clearcoat extension through its JSON API.
            let coat = mat.extension_value("KHR_materials_clearcoat");
            let factor = |name: &str| -> Result<f32, String> {
                match coat.and_then(|c| c.get(name)) {
                    None => Ok(0.),
                    Some(v) => v
                        .as_f64()
                        .filter(|x| (0.0..=1.0).contains(x))
                        .map(|x| x as f32)
                        .ok_or_else(|| format!("Invalid {name}")),
                }
            };
            let material = Material {
                color: p.base_color_factor(),
                emissive: mat.emissive_factor(),
                base: base.map(|t| crate::texture::Map::from_gltf(t.texture())),
                mr: mr.map(|t| crate::texture::Map::from_gltf(t.texture())),
                normal: normal.map(|t| crate::texture::Map::from_gltf(t.texture())),
                base_uv,
                mr_uv,
                normal_uv,
                normal_scale,
                stable_normal_map: mat
                    .extras()
                    .as_ref()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
                    .is_some_and(|v| v["stableNormalMap"] == true),
                roughness: p.roughness_factor(),
                metallic: p.metallic_factor(),
                unlit: mat.unlit(),
                cutoff: if mat.alpha_mode() == gltf::material::AlphaMode::Mask {
                    mat.alpha_cutoff().unwrap_or(0.5)
                } else {
                    -1.
                },
                blend: mat.alpha_mode() == gltf::material::AlphaMode::Blend,
                double_sided: mat.double_sided(),
                clearcoat: factor("clearcoatFactor")?,
                clearcoat_roughness: factor("clearcoatRoughnessFactor")?,
                contact_cutout: mat
                    .extras()
                    .as_ref()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
                    .is_some_and(|v| v["contactCutout"] == true),
                shadow_receiver_only: mat
                    .extras()
                    .as_ref()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
                    .is_some_and(|v| v["shadowReceiverOnly"] == true),
            };
            material.validate()?;
            materials.push(material);
        }
        materials.push(Material::default());
        Ok(Self {
            materials,
            primitives: vec![],
            meshes: vec![],
            marked: vec![],
        })
    }

    fn read(
        &mut self,
        doc: &gltf::Document,
        buffers: &[gltf::buffer::Data],
        budget: usize,
    ) -> Result<bool, String> {
        let Self {
            materials,
            primitives,
            marked,
            meshes,
        } = self;
        let default = materials.len() - 1;
        let mut vertices_left = budget;
        for m in doc.meshes().skip(meshes.len()) {
            if vertices_left == 0 {
                return Ok(false);
            }
            if m.extras()
                .as_ref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
                .is_some_and(|v| v["rigidJointBounds"] == true)
            {
                marked.push(m.index());
            }
            let mut ids = Vec::new();
            for p in m.primitives() {
                if p.mode() != Mode::Triangles {
                    return Err(format!("Mesh {} requires triangle primitives", m.index()));
                }
                let r = p.reader(|b| Some(&buffers[b.index()]));
                let mut vertices: Vec<_> = r
                    .read_positions()
                    .ok_or("Missing POSITION")?
                    .map(|position| Vertex {
                        position,
                        normal: [0.; 3],
                        uv: [0.; 2],
                        color: [1.; 4],
                        joints: [0; 4],
                        weights: [0.; 4],
                        atlas_uv: [-1.; 2],
                    })
                    .collect();
                let mut indices: Vec<u32> = r
                    .read_indices()
                    .map(|i| i.into_u32().collect())
                    .unwrap_or_else(|| (0..vertices.len() as u32).collect());
                if indices.is_empty()
                    || indices.len() % 3 != 0
                    || indices.iter().any(|&i| i as usize >= vertices.len())
                {
                    return Err("Invalid triangle indices".into());
                }
                let mut has_uv0 = false;
                if let Some(coords) = r.read_tex_coords(0) {
                    has_uv0 = true;
                    let mut count = 0;
                    for (v, x) in vertices.iter_mut().zip(coords.into_f32()) {
                        if !x[0].is_finite() || !x[1].is_finite() {
                            return Err("Non-finite TEXCOORD_0".into());
                        }
                        v.uv = x;
                        count += 1;
                    }
                    if count != vertices.len() {
                        return Err("Invalid TEXCOORD_0 count".into());
                    }
                }
                let mut has_uv1 = false;
                if let Some(coords) = r.read_tex_coords(1) {
                    has_uv1 = true;
                    let mut count = 0;
                    for (v, x) in vertices.iter_mut().zip(coords.into_f32()) {
                        if !x[0].is_finite() || !x[1].is_finite() {
                            return Err("Non-finite TEXCOORD_1".into());
                        }
                        v.atlas_uv = x;
                        count += 1;
                    }
                    if count != vertices.len() {
                        return Err("Invalid TEXCOORD_1 count".into());
                    }
                }
                let material = p.material().index().unwrap_or(default);
                let mat = &materials[material];
                let needs_uv = |set: u8| {
                    (mat.base.is_some() && mat.base_uv == set)
                        || (mat.mr.is_some() && mat.mr_uv == set)
                        || (mat.normal.is_some() && mat.normal_uv == set)
                };
                if needs_uv(0) && !has_uv0 {
                    return Err(format!("Mesh {} primitive missing TEXCOORD_0", m.index()));
                }
                if needs_uv(1) && !has_uv1 {
                    return Err(format!("Mesh {} primitive missing TEXCOORD_1", m.index()));
                }
                for (v, x) in vertices.iter_mut().zip(
                    r.read_colors(0)
                        .into_iter()
                        .flat_map(|it| it.into_rgba_f32()),
                ) {
                    v.color = x;
                }
                for (v, x) in vertices
                    .iter_mut()
                    .zip(r.read_joints(0).into_iter().flat_map(|it| it.into_u16()))
                {
                    v.joints = x;
                }
                for (v, x) in vertices
                    .iter_mut()
                    .zip(r.read_weights(0).into_iter().flat_map(|it| it.into_f32()))
                {
                    v.weights = x;
                }
                if let Some(normals) = r.read_normals() {
                    for (v, n) in vertices.iter_mut().zip(normals) {
                        v.normal = n;
                    }
                } else {
                    // The glTF default is a face normal. Adjacent noncoplanar faces need distinct vertices.
                    let mut flat = Vec::with_capacity(indices.len());
                    for ix in indices.chunks_exact(3) {
                        let mut tri = [
                            vertices[ix[0] as usize],
                            vertices[ix[1] as usize],
                            vertices[ix[2] as usize],
                        ];
                        let [a, b, c] = tri.map(|v| Vec3::from(v.position));
                        let n = (b - a).cross(c - a).normalize_or_zero().to_array();
                        for v in &mut tri {
                            v.normal = n;
                        }
                        flat.extend(tri);
                    }
                    vertices = flat;
                    indices = (0..vertices.len() as u32).collect();
                }
                ids.push(primitives.len());
                primitives.push(Primitive {
                    vertices,
                    indices,
                    material,
                });
            }
            for &i in &ids {
                vertices_left = vertices_left.saturating_sub(primitives[i].vertices.len());
            }
            meshes.push(ids);
        }
        Ok(true)
    }
}

/// Progressive GLB image decode: parse and import buffers once, then decode one image per step.
pub(crate) struct ImageDecoder {
    document: gltf::Document,
    buffers: Vec<gltf::buffer::Data>,
    images: Vec<Image>,
    parts: MeshParts,
}
impl ImageDecoder {
    pub(crate) fn new(bytes: &[u8]) -> Result<Self, String> {
        let gltf = gltf::Gltf::from_slice(bytes).map_err(|e| e.to_string())?;
        let buffers =
            gltf::import_buffers(&gltf.document, None, gltf.blob).map_err(|e| e.to_string())?;
        Ok(Self {
            parts: MeshParts::new(&gltf.document)?,
            document: gltf.document,
            buffers,
            images: Vec::new(),
        })
    }
    pub(crate) fn step(&mut self) -> Result<bool, String> {
        let total = self.document.images().len();
        if self.images.len() >= total {
            return Ok(true);
        }
        let image = self
            .document
            .images()
            .nth(self.images.len())
            .ok_or("Missing glTF image")?;
        let data = gltf::image::Data::from_source(image.source(), None, &self.buffers)
            .map_err(|e| e.to_string())?;
        self.images.push(convert_image(data)?);
        Ok(self.images.len() >= total)
    }
    pub(crate) fn read_meshes(&mut self, budget: usize) -> Result<bool, String> {
        self.parts.read(&self.document, &self.buffers, budget)
    }
    pub(crate) fn finish(
        mut self,
        marked: &mut Vec<usize>,
        clusters: &mut Vec<Option<super::cluster_lod::Cluster>>,
    ) -> Result<Asset, String> {
        if self.images.len() != self.document.images().len() {
            return Err("Image decoding is incomplete".into());
        }
        if let Some(ext) = self
            .document
            .extensions_required()
            .find(|e| *e != "KHR_materials_unlit" && *e != "KHR_materials_clearcoat")
        {
            return Err(format!("Unsupported required glTF extension: {ext}"));
        }
        *clusters = super::cluster_lod::Cluster::read(&self.document)?;
        self.read_meshes(usize::MAX)?;
        marked.append(&mut self.parts.marked);
        Asset::assemble(&self.document, &self.buffers, self.images, self.parts)
    }
}

#[cfg(test)]
mod animation_tests {
    use super::*;

    fn actor() -> Asset {
        Asset::load(include_bytes!(
            "../../../examples/switchpost/assets/surveyor.glb"
        ))
        .unwrap()
    }
    fn layer(name: &str, time: f32, weight: f32, looping: bool) -> AnimationLayer {
        AnimationLayer {
            clip: name.into(),
            time,
            weight,
            looping,
        }
    }
    fn close(a: Mat4, b: Mat4) -> bool {
        a.abs_diff_eq(b, 1e-5)
    }

    #[test]
    fn full_weight_matches_the_clip_and_non_looping_holds_the_final_key() {
        let skeleton = actor().skeleton;
        let wave = |time, looping| {
            skeleton
                .blend_pose(&[layer("Wave", time, 1., looping)])
                .unwrap()
        };
        let a = wave(0.25, true);
        assert!(a
            .iter()
            .zip(skeleton.pose(Some("Wave"), 0.25))
            .all(|(a, b)| close(*a, b)));
        let last = wave(1.1, false);
        assert!(last.iter().zip(wave(99., false)).all(|(a, b)| close(*a, b)));
        let t = 0.275;
        assert!(wave(t, true)
            .iter()
            .zip(wave(t + 1.1, true))
            .all(|(a, b)| close(*a, b)));
        assert!(last.iter().zip(wave(t, true)).any(|(a, b)| !close(*a, b)));
        assert!(skeleton
            .blend_pose(&[layer("unknown", 0., 1., true)])
            .is_err());
        assert!(skeleton.blend_pose(&[layer("Wave", 0., 0., true)]).is_err());
    }

    #[test]
    fn blends_local_rotation_translation_and_scale_before_composing_parent_transform() {
        let root = Node {
            parent: None,
            transform: Mat4::from_translation(Vec3::X),
            trs: (Vec3::X, Quat::IDENTITY, Vec3::ONE),
            mesh: None,
            skin: None,
        };
        let child = Node {
            parent: Some(0),
            ..root
        };
        let quarter = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let channel = |node, property, value| Channel {
            node,
            property,
            times: vec![0.],
            values: vec![value],
            interpolation: Interpolation::Step,
        };
        let skeleton = Skeleton {
            nodes: vec![root, child],
            order: vec![0, 1],
            skins: vec![],
            roots_meshes: vec![],
            clips: vec![
                Clip {
                    name: "a".into(),
                    ..Default::default()
                },
                Clip {
                    name: "b".into(),
                    duration: 1.,
                    channels: vec![
                        channel(
                            0,
                            Property::Rotation,
                            Vec4::from_array((-quarter).to_array()),
                        ),
                        channel(0, Property::Scale, Vec4::new(3., 1., 1., 0.)),
                        channel(1, Property::Translation, Vec4::new(3., 0., 0., 0.)),
                    ],
                },
            ],
        };
        let pose = skeleton
            .blend_pose(&[layer("a", 0., 0.5, true), layer("b", 0., 0.5, true)])
            .unwrap();
        let halfway = Mat4::from_scale_rotation_translation(
            Vec3::new(2., 1., 1.),
            Quat::from_rotation_z(std::f32::consts::FRAC_PI_4),
            Vec3::X,
        );
        assert!(close(pose[0], halfway));
        assert!(close(
            pose[1],
            halfway * Mat4::from_translation(Vec3::new(2., 0., 0.))
        ));
    }
}

#[cfg(test)]
mod image_decoder_tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};
    use serde_json::json;
    use std::io::Cursor;

    const SURVEYOR: &[u8] = include_bytes!("../../../examples/switchpost/assets/surveyor.glb");

    fn png(rgba: [u8; 4]) -> Vec<u8> {
        let img = RgbaImage::from_pixel(1, 1, Rgba(rgba));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }
    fn push_aligned(bin: &mut Vec<u8>, bytes: &[u8]) -> (usize, usize) {
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let offset = bin.len();
        bin.extend_from_slice(bytes);
        (offset, bytes.len())
    }
    fn pack_glb(root: serde_json::Value, mut bin: Vec<u8>) -> Vec<u8> {
        let mut json_bytes = serde_json::to_vec(&root).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);
        glb
    }
    fn two_image_glb() -> Vec<u8> {
        let mut bin = Vec::new();
        let (a_off, a_len) = push_aligned(&mut bin, &png([255, 0, 0, 255]));
        let (b_off, b_len) = push_aligned(&mut bin, &png([0, 255, 0, 128]));
        pack_glb(
            json!({
                "asset": { "version": "2.0" },
                "scene": 0,
                "scenes": [{ "nodes": [0] }],
                "nodes": [{}],
                "images": [
                    { "bufferView": 0, "mimeType": "image/png" },
                    { "bufferView": 1, "mimeType": "image/png" },
                ],
                "buffers": [{ "byteLength": bin.len() }],
                "bufferViews": [
                    { "buffer": 0, "byteOffset": a_off, "byteLength": a_len },
                    { "buffer": 0, "byteOffset": b_off, "byteLength": b_len },
                ],
            }),
            bin,
        )
    }
    fn decode_progressive(bytes: &[u8]) -> Asset {
        let mut decoder = ImageDecoder::new(bytes).unwrap();
        while !decoder.step().unwrap() {}
        while !decoder.read_meshes(1).unwrap() {}
        decoder.finish(&mut Vec::new(), &mut Vec::new()).unwrap()
    }
    fn same_images(a: &Asset, b: &Asset) {
        assert_eq!(a.images.len(), b.images.len());
        for (left, right) in a.images.iter().zip(&b.images) {
            assert_eq!((left.width, left.height), (right.width, right.height));
            assert_eq!(left.rgba, right.rgba);
        }
    }

    #[test]
    fn progressive_decode_matches_full_loader() {
        for bytes in [SURVEYOR, two_image_glb().as_slice()] {
            let full = Asset::load(bytes).unwrap();
            let progressive = decode_progressive(bytes);
            same_images(&full, &progressive);
            assert_eq!(full.primitives.len(), progressive.primitives.len());
            assert_eq!(full.materials.len(), progressive.materials.len());
            assert_eq!(
                full.skeleton.roots_meshes,
                progressive.skeleton.roots_meshes
            );
            for (a, b) in full.primitives.iter().zip(&progressive.primitives) {
                assert_eq!(a.indices, b.indices);
                assert_eq!(a.material, b.material);
                assert_eq!(
                    bytemuck::cast_slice::<_, u8>(&a.vertices),
                    bytemuck::cast_slice::<_, u8>(&b.vertices)
                );
            }
        }
    }

    #[test]
    fn step_decodes_one_image_and_finish_requires_completion() {
        let bytes = two_image_glb();
        let decoder = ImageDecoder::new(&bytes).unwrap();
        assert!(decoder.finish(&mut Vec::new(), &mut Vec::new()).is_err());
        let mut decoder = ImageDecoder::new(&bytes).unwrap();
        assert!(!decoder.step().unwrap());
        assert!(decoder.finish(&mut Vec::new(), &mut Vec::new()).is_err());
        let mut decoder = ImageDecoder::new(&bytes).unwrap();
        assert!(!decoder.step().unwrap());
        assert!(decoder.step().unwrap());
        assert!(decoder.step().unwrap());
        let asset = decoder.finish(&mut Vec::new(), &mut Vec::new()).unwrap();
        assert_eq!(asset.images.len(), 2);
        assert_eq!(asset.images[0].rgba, [255, 0, 0, 255]);
        assert_eq!(asset.images[1].rgba, [0, 255, 0, 128]);
    }

    #[test]
    fn decoder_rejects_invalid_bytes_and_external_image_paths() {
        assert!(ImageDecoder::new(b"not-a-glb").is_err());
        let external = pack_glb(
            json!({
                "asset": { "version": "2.0" },
                "scene": 0,
                "scenes": [{ "nodes": [0] }],
                "nodes": [{}],
                "images": [{ "uri": "tex.png", "mimeType": "image/png" }],
            }),
            Vec::new(),
        );
        let mut decoder = ImageDecoder::new(&external).unwrap();
        assert!(decoder.step().is_err());
        assert!(Asset::load(&external).is_err());
    }
}

#[cfg(test)]
mod shadow_receiver_only_tests {
    use super::*;
    use serde_json::json;

    fn push_aligned(bin: &mut Vec<u8>, bytes: &[u8]) -> (usize, usize) {
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let offset = bin.len();
        bin.extend_from_slice(bytes);
        (offset, bytes.len())
    }

    fn pack_glb(root: serde_json::Value, mut bin: Vec<u8>) -> Vec<u8> {
        let mut json_bytes = serde_json::to_vec(&root).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);
        glb
    }

    fn material_glb(materials: serde_json::Value) -> Vec<u8> {
        let mut bin = Vec::new();
        let positions: [[f32; 3]; 3] = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
        let (pos_off, pos_len) = push_aligned(&mut bin, bytemuck::cast_slice(&positions));
        let mats = materials.as_array().cloned().unwrap_or_else(|| vec![materials]);
        let primitives: Vec<_> = (0..mats.len())
            .map(|i| json!({ "attributes": { "POSITION": 0 }, "material": i }))
            .collect();
        pack_glb(
            json!({
                "asset": { "version": "2.0" },
                "scene": 0,
                "scenes": [{ "nodes": [0] }],
                "nodes": [{ "mesh": 0 }],
                "meshes": [{ "primitives": primitives }],
                "materials": mats,
                "buffers": [{ "byteLength": bin.len() }],
                "bufferViews": [{ "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len }],
                "accessors": [{
                    "bufferView": 0,
                    "componentType": 5126,
                    "count": 3,
                    "type": "VEC3",
                    "min": [0.0, 0.0, 0.0],
                    "max": [1.0, 1.0, 0.0]
                }]
            }),
            bin,
        )
    }

    #[test]
    fn shadow_receiver_only_defaults_false_and_parses_explicit_true() {
        assert!(!Material::default().shadow_receiver_only);
        let plain = Asset::load(&material_glb(json!([{}]))).unwrap();
        assert!(!plain.materials[0].shadow_receiver_only);
        assert!(!plain.materials[0].contact_cutout);

        let flagged = Asset::load(&material_glb(json!([{
            "extras": { "shadowReceiverOnly": true }
        }])))
        .unwrap();
        assert!(flagged.materials[0].shadow_receiver_only);
        assert!(!flagged.materials[0].contact_cutout);
        assert_eq!(
            flagged.materials[0].uniform_data(),
            plain.materials[0].uniform_data()
        );

        for extras in [
            json!({ "shadowReceiverOnly": false }),
            json!({ "shadowReceiverOnly": "true" }),
            json!({ "shadowReceiverOnly": 1 }),
            json!({ "contactCutout": true }),
        ] {
            let asset = Asset::load(&material_glb(json!([{ "extras": extras }]))).unwrap();
            assert!(!asset.materials[0].shadow_receiver_only);
        }

        let mixed = Asset::load(&material_glb(json!([
            { "extras": { "contactCutout": true } },
            { "extras": { "shadowReceiverOnly": true } }
        ])))
        .unwrap();
        assert!(mixed.materials[0].contact_cutout);
        assert!(!mixed.materials[0].shadow_receiver_only);
        assert!(!mixed.materials[1].contact_cutout);
        assert!(mixed.materials[1].shadow_receiver_only);
        assert!(!mixed.materials[2].shadow_receiver_only);
    }
}

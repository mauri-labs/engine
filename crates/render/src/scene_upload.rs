//! A staged model is private to its owner until every GPU resource exists.
//! Dropping a partial upload cancels it without modifying the resident model.
use super::*;
use std::collections::VecDeque;

type Variants<'a> = HashMap<usize, &'a [(compressed_texture::CompressedFormat, &'a [u8])]>;

impl DecodedScene {
    /// Compute texture reductions on the GLB worker before handing off to the GPU.
    pub fn prepare_mips(&mut self) {
        for m in &self.asset.materials {
            for (map, srgb) in [(m.base, true), (m.mr, false), (m.normal, false)] {
                if let Some(map) = map.filter(|m| m.sampling.use_mips) {
                    self.mipmaps.entry((map.image, srgb)).or_insert_with(|| {
                        texture::prepare_mips(&self.asset.images[map.image], srgb, true)
                    });
                }
            }
        }
    }
}

enum Phase {
    Images(asset::ImageDecoder, u64),
    Decoded(DecodedScene),
    Gpu(Box<GpuUpload>),
}

/// A virtual GLB upload. Each advance consumes a bounded unit of work.
pub struct SceneUpload(Phase);

impl SceneUpload {
    pub fn from_glb(bytes: &[u8]) -> Result<Self, String> {
        Ok(Self(Phase::Images(
            asset::ImageDecoder::new(bytes)?,
            bytes.len() as u64,
        )))
    }

    pub fn from_decoded(decoded: DecodedScene) -> Self {
        Self(Phase::Decoded(decoded))
    }

    /// Return the remaining work, or None after publishing a complete model.
    pub fn advance(
        self,
        r: &mut Renderer,
        key: &str,
        atlas: Option<(u32, u32, u32, &[u32])>,
    ) -> Result<Option<Self>, String> {
        let next = match self.0 {
            Phase::Images(mut images, input_len) => {
                if !images.step()? || !images.read_meshes(12_000)? {
                    Phase::Images(images, input_len)
                } else {
                    let mut marked = Vec::new();
                    let mut clusters = Vec::new();
                    let asset = images.finish(&mut marked, &mut clusters)?;
                    let rigid_bounds = rigid_bounds::Bounds::build(&asset, &marked);
                    Phase::Decoded(DecodedScene {
                        asset,
                        clusters,
                        rigid_bounds,
                        input_len,
                        mipmaps: HashMap::new(),
                    })
                }
            }
            Phase::Decoded(scene) => Phase::Gpu(Box::new(GpuUpload::new(scene, r, atlas)?)),
            Phase::Gpu(mut upload) => {
                if !upload.images.is_empty() {
                    if upload.prepare_next() {
                        upload.textures(r, None, 1)?;
                    }
                } else if !upload.scene.asset.materials.is_empty() {
                    upload.materials(r);
                } else if !upload.primitives.is_empty() {
                    upload.geometry(r, 12_000);
                } else {
                    upload.commit(r, key);
                    return Ok(None);
                }
                Phase::Gpu(upload)
            }
        };
        Ok(Some(Self(next)))
    }
}

pub(super) struct GpuUpload {
    scene: DecodedScene,
    atlas: Option<page_atlas::PageAtlas>,
    page_params: Option<[f32; 4]>,
    selected: Vec<u32>,
    images: Vec<((usize, bool), bool)>,
    textures: HashMap<(usize, bool), TextureView>,
    samplers: HashMap<texture::Sampling, Sampler>,
    texture_bytes: u64,
    reductions: texture::MipPreparation,
    mats: Vec<SurfaceMaterial>,
    primitives: VecDeque<Primitive>,
    group: usize,
    meshes: Vec<Mesh>,
}

impl GpuUpload {
    pub(super) fn new(
        mut scene: DecodedScene,
        r: &Renderer,
        virtual_atlas: Option<(u32, u32, u32, &[u32])>,
    ) -> Result<Self, String> {
        let asset = &mut scene.asset;
        let mut selected = vec![];
        let mut page_params = None;
        let mut atlas = None;
        if let Some((w, h, side, ids)) = virtual_atlas {
            if let Some(&id) = ids.iter().find(|&&id| id as usize >= asset.materials.len()) {
                return Err(format!(
                    "Virtual scene material {id} is outside 0..{}",
                    asset.materials.len()
                ));
            }
            atlas = Some(page_atlas::PageAtlas::new(&r.device, w, h, side)?);
            page_params = Some([w as f32, h as f32, side as f32, w.div_ceil(256) as f32]);
            selected.extend_from_slice(ids);
        }
        let mut usage = HashMap::<(usize, bool), bool>::new();
        let mut samplers = HashMap::new();
        for m in &asset.materials {
            for (map, srgb) in [(m.base, true), (m.mr, false), (m.normal, false)] {
                if let Some(map) = map {
                    *usage.entry((map.image, srgb)).or_default() |= map.sampling.use_mips;
                    samplers
                        .entry(map.sampling)
                        .or_insert_with(|| map.sampling.create(&r.device));
                }
            }
        }
        let primitives = std::mem::take(&mut asset.primitives).into();
        Ok(Self {
            scene,
            atlas,
            page_params,
            selected,
            images: usage.into_iter().collect(),
            textures: HashMap::new(),
            samplers,
            texture_bytes: 0,
            reductions: Default::default(),
            mats: vec![],
            primitives,
            group: 0,
            meshes: vec![],
        })
    }

    fn prepare_next(&mut self) -> bool {
        let Some(&((index, srgb), true)) = self.images.last() else {
            return true;
        };
        if self.scene.mipmaps.contains_key(&(index, srgb)) {
            return true;
        }
        let image = &self.scene.asset.images[index];
        let Some(chain) = self.reductions.advance(image, srgb, 48 * 1024) else {
            return false;
        };
        self.scene.mipmaps.insert((index, srgb), chain);
        true
    }

    pub(super) fn textures(
        &mut self,
        r: &Renderer,
        variants: Option<&Variants<'_>>,
        limit: usize,
    ) -> Result<(), String> {
        for _ in 0..limit {
            let Some(((index, srgb), mips)) = self.images.pop() else {
                break;
            };
            let image = &self.scene.asset.images[index];
            let (view, bytes) = if let Some(chain) = self.scene.mipmaps.remove(&(index, srgb)) {
                if image.width.max(image.height) > r.device.limits().max_texture_dimension_2d {
                    return Err("Material texture exceeds GPU dimensions".into());
                }
                texture::upload_prepared(&r.device, &r.queue, image, srgb, &chain)
            } else {
                texture::upload_material_image(
                    &r.device,
                    &r.queue,
                    image,
                    srgb,
                    mips,
                    variants.and_then(|v| v.get(&index).copied()),
                )?
            };
            self.textures.insert((index, srgb), view);
            self.texture_bytes += bytes;
            if !self.images.iter().any(|((i, _), _)| *i == index) {
                self.scene.asset.images[index].rgba = Vec::new();
            }
        }
        Ok(())
    }

    pub(super) fn materials(&mut self, r: &Renderer) {
        for (i, m) in self.scene.asset.materials.drain(..).enumerate() {
            let page = self
                .atlas
                .as_ref()
                .zip(self.page_params)
                .filter(|_| self.selected.contains(&(i as u32)));
            self.mats
                .push(r.make_material(m, &self.textures, &self.samplers, page));
        }
    }

    pub(super) fn geometry(&mut self, r: &Renderer, budget: usize) {
        // Preserve model primitive indices and rigid shadow batching. A glTF
        // mesh is indivisible, even when it alone exceeds the vertex budget.
        let sk = &self.scene.asset.skeleton;
        let mut vertices = 0;
        while !self.primitives.is_empty() && vertices < budget {
            let count = sk.roots_meshes[self.group].len();
            self.group += 1;
            if count == 0 {
                continue;
            }
            let batch: Vec<_> = self.primitives.drain(..count).collect();
            vertices += batch.iter().map(|p| p.vertices.len()).sum::<usize>();
            let ids = (0..count).collect();
            self.meshes.extend(upload_group(
                &r.device,
                batch,
                &self.mats,
                &[ids],
                sk.skins.is_empty(),
            ));
        }
    }

    pub(super) fn commit(self, r: &mut Renderer, key: &str) {
        let model = Model {
            original_indices: true,
            cost_slot: usize::MAX,
            rigid_bounds: self.scene.rigid_bounds,
            clusters: self.scene.clusters,
            texture_bytes: self.texture_bytes,
            atlas: self.atlas,
            saved_pages: HashMap::new(),
            meshes: self.meshes,
            mats: self.mats,
            skeleton: Some(self.scene.asset.skeleton),
        };
        r.crowd.invalidate(key);
        r.asset_input_total += self.scene.input_len;
        r.asset_geometry_texture_total +=
            model.material_texture_bytes() + model.vertex_bytes() + model.index_bytes();
        r.view_targets.remove(key);
        r.models.insert(key.into(), model);
    }
}

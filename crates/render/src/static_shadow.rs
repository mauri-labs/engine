//! Camera-independent far sun depth. Rebuild from all marked casters, including
//! those outside today's camera frustum. Moving objects never enter the snapshot.
use super::*;
use std::collections::HashSet;

#[derive(PartialEq)]
struct Caster {
    // Upload creates unique immutable vertex buffers, including on page/model
    // replacement. Alternate indices, skinning and cutouts are excluded.
    geometry: Buffer,
    matrix: Mat4,
    alpha: f32,
}

#[derive(PartialEq)]
struct Layout {
    projection: Mat4,
    dual: bool,
    local: bool,
}

#[derive(Default)]
pub(super) struct Cache {
    pub ids: HashSet<String>,
    depth: Option<TextureView>,
    layout: Option<Layout>,
    casters: Vec<Caster>,
    pub hit: bool,
}

impl Renderer {
    /// Cache opaque rigid far-sun casters for these entity IDs. Pass an empty
    /// iterator to release the cache. Unsupported backends retain normal draws.
    pub fn set_static_shadow_entities(&mut self, ids: impl IntoIterator<Item = String>) {
        if self.backend == "Gl" {
            return;
        }
        self.static_shadow.ids = ids.into_iter().collect();
        if self.static_shadow.ids.is_empty() {
            self.static_shadow.reset();
        }
    }
}

impl Cache {
    pub fn reset(&mut self) {
        self.casters.clear();
        self.layout = None;
        self.depth = None;
        self.hit = false;
    }

    pub fn bytes(&self) -> usize {
        usize::from(self.depth.is_some()) * (cascades::SHADOW_MAP_SIDE as usize).pow(2) * 4
    }

    pub fn prepare(
        &mut self,
        device: &Device,
        views: &cascades::ShadowViews,
        draws: &[Draw],
    ) -> Option<TextureView> {
        self.hit = false;
        if self.ids.is_empty() {
            return None;
        }
        let layout = Layout {
            projection: views.far,
            dual: views.dual,
            local: views.local_light.is_some(),
        };
        let eligible = draws.iter().filter(|d| d.static_shadow);
        if self.layout.as_ref() == Some(&layout)
            && eligible
                .clone()
                .map(|d| (&d.model.meshes[d.mesh].v, d.matrix, d.color[3]))
                .eq(self
                    .casters
                    .iter()
                    .map(|c| (&c.geometry, c.matrix, c.alpha)))
        {
            self.hit = true;
            return self.depth.clone();
        }
        self.casters.clear();
        self.casters.extend(eligible.map(|d| Caster {
            geometry: d.model.meshes[d.mesh].v.clone(),
            matrix: d.matrix,
            alpha: d.color[3],
        }));
        if self.casters.is_empty() {
            self.reset();
            return None;
        }
        self.layout = Some(layout);
        let depth = self.depth.get_or_insert_with(|| {
            device
                .create_texture(&TextureDescriptor {
                    label: Some("Static far directional depth"),
                    size: Extent3d {
                        width: cascades::SHADOW_MAP_SIDE,
                        height: cascades::SHADOW_MAP_SIDE,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: TextureFormat::Depth24Plus,
                    usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        });
        Some(depth.clone())
    }
}

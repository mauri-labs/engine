//! Group proxy and its source nodes share one model-space bound. The bound is
//! transformed by the entity only, not by the separate member transforms.
use glam::{Mat4, Vec3};
#[derive(Clone, Copy, serde::Deserialize)]
pub(crate) struct Cluster {
    center: [f32; 3],
    radius: f32,
    pixels: f32,
    proxy: bool,
}
impl Cluster {
    pub(crate) fn read(doc: &gltf::Document) -> Result<Vec<Option<Self>>, String> {
        let mut result = Vec::new();
        for node in doc.nodes() {
            let Some(raw) = node.extras().as_ref() else {
                continue;
            };
            if !raw.get().contains("mauriHlod") {
                continue;
            }
            let value: serde_json::Value =
                serde_json::from_str(raw.get()).map_err(|e| e.to_string())?;
            let Some(data) = value.get("mauriHlod") else {
                continue;
            };
            let c: Self = serde_json::from_value(data.clone()).map_err(|e| e.to_string())?;
            if !Vec3::from(c.center).is_finite()
                || !c.radius.is_finite()
                || c.radius <= 0.
                || !c.pixels.is_finite()
                || c.pixels <= 0.
                || node.skin().is_some()
                || node.mesh().is_none()
            {
                return Err("Invalid static HLOD node".into());
            }
            result.resize(node.index() + 1, None);
            result[node.index()] = Some(c);
        }
        Ok(result)
    }
    pub(crate) fn visible(&self, world: Mat4, eye: Vec3, projection: Mat4, height: u32) -> bool {
        let scale = world
            .x_axis
            .truncate()
            .length()
            .max(world.y_axis.truncate().length())
            .max(world.z_axis.truncate().length());
        let distance = if projection.w_axis.w == 0. {
            eye.distance(world.transform_point3(self.center.into()))
                .max(0.001)
        } else {
            1.
        };
        let size = self.radius * scale * projection.y_axis.y.abs() * height as f32 / distance;
        self.proxy == (size < self.pixels)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exactly_one_representation_for_each_pass_and_projection() {
        let member = Cluster {
            center: [0.; 3],
            radius: 2.,
            pixels: 80.,
            proxy: false,
        };
        let proxy = Cluster {
            proxy: true,
            ..member
        };
        for (projection, z, far) in [
            (Mat4::perspective_rh(1., 1., 0.1, 500.), 3., false),
            (Mat4::perspective_rh(1., 1., 0.1, 500.), 120., true),
            (
                Mat4::orthographic_rh(-40., 40., -40., 40., 0.1, 500.),
                3.,
                true,
            ),
        ] {
            let show = |item: Cluster| item.visible(Mat4::IDENTITY, Vec3::Z * z, projection, 720);
            assert_eq!(show(proxy), far);
            assert_ne!(show(proxy), show(member));
        }
    }
}

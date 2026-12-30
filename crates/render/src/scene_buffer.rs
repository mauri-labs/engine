//! CPU preparation before mesh resolution. Keep one buffer per independent view.
use crate::{Camera, Entity, Frame};
use glam::{Mat4, Vec3, Vec4};

pub(super) fn view(eye: Vec3, dir: Vec3) -> Mat4 {
    let up = if dir.y.abs() > 0.999 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    Mat4::look_to_rh(eye, dir, up)
}

pub(super) fn planes(clip: Mat4) -> [Vec4; 6] {
    let tr = clip.transpose();
    [
        tr.w_axis + tr.x_axis,
        tr.w_axis - tr.x_axis,
        tr.w_axis + tr.y_axis,
        tr.w_axis - tr.y_axis,
        tr.z_axis,
        tr.w_axis - tr.z_axis,
    ]
}

/// Reuse the renderer's view and projection for coarse object rejection.
pub struct Visibility([Vec4; 6]);
impl Visibility {
    pub fn new(camera: &Camera, aspect: f32) -> Self {
        let eye = Vec3::from(camera.eye);
        let dir = (Vec3::from(camera.target) - eye)
            .try_normalize()
            .unwrap_or(-Vec3::Z);
        let clip = camera.projection_matrix(aspect) * view(eye, dir);
        Self(planes(clip).map(|p| p / p.truncate().length()))
    }

    /// Expand the radius for attachments, contact patches and filter margins.
    /// A sun direction (towards the light) retains off-screen directional casters.
    pub fn sphere(&self, center: [f32; 3], radius: f32, sun: Option<[f32; 3]>) -> bool {
        let point = Vec3::from(center).extend(1.);
        !self.0.iter().any(|p| {
            p.dot(point) < -radius.abs() - 0.001
                && sun.is_none_or(|dir| p.truncate().dot(Vec3::from(dir)) > 1e-5)
        })
    }
}

struct Batch<K> {
    key: K,
    entities: Vec<Entity>,
}

/// Retained, keyed entity groups mixed with append-only transient draws.
/// Give each stable group a bounded slot and change its key whenever any
/// binding changes. Update only dynamic fields on the returned slice.
/// Do not reorder or remove submitted entities before recycling the frame.
#[derive(Default)]
pub struct SceneBuffer<K> {
    groups: Vec<Option<Batch<K>>>,
    submitted: Vec<(usize, std::ops::Range<usize>)>,
    spare: Vec<Entity>,
}

impl<K: PartialEq> SceneBuffer<K> {
    /// A previous frame may have been discarded by the caller.
    pub fn begin(&mut self) -> Vec<Entity> {
        self.submitted.clear();
        std::mem::take(&mut self.spare)
    }

    pub fn append<'a>(
        &mut self,
        out: &'a mut Vec<Entity>,
        slot: usize,
        key: K,
        build: impl FnOnce(&mut Vec<Entity>),
    ) -> &'a mut [Entity] {
        if slot >= self.groups.len() {
            self.groups.resize_with(slot + 1, || None);
        }
        let entry = &mut self.groups[slot];
        if entry
            .as_ref()
            .is_none_or(|b| b.key != key || b.entities.is_empty())
        {
            let mut entities = entry.take().map_or_else(Vec::new, |b| b.entities);
            entities.clear();
            build(&mut entities);
            *entry = Some(Batch { key, entities });
        }
        let start = out.len();
        out.append(&mut entry.as_mut().unwrap().entities);
        self.submitted.push((slot, start..out.len()));
        &mut out[start..]
    }

    pub fn recycle(&mut self, mut frame: Frame) {
        let out = &mut frame.entities;
        for (slot, range) in self.submitted.drain(..).rev() {
            out.truncate(range.end);
            let batch = self.groups[slot].as_mut().unwrap();
            batch.entities.clear();
            batch.entities.extend(out.drain(range.start..));
        }
        out.clear();
        if out.capacity() > self.spare.capacity() {
            self.spare = std::mem::take(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caster_and_mirror_are_independent() {
        let forward = Camera {
            eye: [0.; 3],
            target: [0., 0., -1.],
            ..Camera::default()
        };
        let rear = Camera {
            target: [0., 0., 1.],
            ..forward
        };
        let main = Visibility::new(&forward, 1.);
        let mirror = Visibility::new(&rear, 3.);
        let pos = [0., 0., 10.];
        assert!(!main.sphere(pos, 1., None));
        assert!(main.sphere(pos, 1., Some([0., 0., 1.])));
        assert!(mirror.sphere(pos, 1., None));
        assert!(!mirror.sphere([0., 0., -10.], 1., None));
        let top = Camera {
            eye: [0., 10., 0.],
            ortho_height: Some(5.),
            ortho_min_width: Some(20.),
            ..Camera::default()
        };
        assert!(Visibility::new(&top, 0.5).sphere([9., 0., 0.], 0.5, None));
    }

    #[test]
    fn stable_batches_skip_rebuild_and_preserve_allocations() {
        let mut pool = SceneBuffer::default();
        let mut builds = 0;
        let mut storage = None;
        for frame in 0..120 {
            let mut out = pool.begin();
            for slot in 0..8 {
                let key = if slot == 0 && frame >= 60 { 1 } else { 0 };
                let parts = pool.append(&mut out, slot, key, |parts| {
                    builds += 1;
                    for _ in 0..6 {
                        parts.push(serde_json::from_str(r#"{"id":"root","asset":"rig"}"#).unwrap());
                    }
                });
                if slot == 1 {
                    let current = parts[0].id.as_ptr();
                    assert_eq!(*storage.get_or_insert(current), current);
                }
                out.push(serde_json::from_str("{}").unwrap());
            }
            assert_eq!(out.len(), 56);
            pool.recycle(Frame {
                entities: out,
                ..Frame::default()
            });
        }
        assert_eq!(builds, 9);
        assert!(pool.begin().capacity() >= 56);
    }
}

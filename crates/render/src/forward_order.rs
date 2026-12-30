//! Bounded front-to-back ordering. Overlapping depth intervals, transparency
//! and uncertain bounds are barriers. Never change instance buffer order.
use super::*;

#[derive(Default)]
pub(super) struct Order {
    sorted: Vec<Batch>,
    pub swaps: usize,
}
struct Batch {
    range: (usize, usize),
    min: f32,
    max: f32,
}

impl Order {
    fn push(&mut self, item: Batch) {
        let mut pos = self.sorted.len();
        self.sorted.push(item);
        // Do not turn a reversed stream into quadratic frame preparation.
        for _ in 0..6 {
            if pos == 0 || self.sorted[pos].max >= self.sorted[pos - 1].min {
                break;
            }
            self.sorted.swap(pos, pos - 1);
            self.swaps += 1;
            pos -= 1;
        }
    }

    pub fn ranges(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.sorted.iter().map(|b| b.range)
    }

    pub fn prepare(
        &mut self,
        draws: &[Draw],
        batches: &[(usize, usize)],
        eye: Vec3,
        dir: Vec3,
        proj: Mat4,
    ) {
        self.sorted.clear();
        self.swaps = 0;
        for &(start, end) in batches {
            let d = &draws[start];
            if !d.visible {
                continue;
            }
            let m = &d.model.meshes[d.mesh];
            let mut batch = Batch {
                range: (start, end),
                min: 0.,
                max: 1.,
            };
            if d.palette == 0 && d.model.mats[m.mat].opaque_depth {
                let mut lo = f32::INFINITY;
                let mut hi = f32::NEG_INFINITY;
                for draw in &draws[start..end] {
                    let x = draw.matrix;
                    let support = m.half.dot(Vec3::new(
                        dir.dot(x.x_axis.truncate()).abs(),
                        dir.dot(x.y_axis.truncate()).abs(),
                        dir.dot(x.z_axis.truncate()).abs(),
                    ));
                    let margin = 0.00001
                        * (1. + eye.abs().max_element() + x.w_axis.abs().max_element() + support);
                    let extent = support + margin;
                    if !extent.is_finite() || !draw.depth.is_finite() {
                        lo = 0.;
                        break;
                    }
                    lo = lo.min(draw.depth - extent);
                    hi = hi.max(draw.depth + extent);
                }
                // Compare in device depth, retaining a guard band for depth
                // quantization and arithmetic at the far end of perspective.
                if lo > 0.03 && hi < 1000. {
                    let z = |d: f32| {
                        let p = proj.w_axis - proj.z_axis * d;
                        p.z / p.w
                    };
                    batch.min = (z(lo) - 0.00001).max(0.);
                    batch.max = (z(hi) + 0.00001).min(1.);
                }
            }
            self.push(batch);
        }
    }
}

#[test]
fn opaque_depth_order_never_crosses_ties_overlaps_or_barriers() {
    let mut order = Order::default();
    for (i, (min, max)) in [
        (0.7, 0.9),
        (0.2, 0.5),
        (0.2, 0.5),
        (0.1, 0.3),
        (0., 1.),
        (0.01, 0.02),
    ]
    .into_iter()
    .enumerate()
    {
        order.push(Batch {
            range: (i, i + 1),
            min,
            max,
        });
    }
    assert_eq!(
        order.ranges().map(|r| r.0).collect::<Vec<_>>(),
        [1, 2, 3, 0, 4, 5]
    );
}

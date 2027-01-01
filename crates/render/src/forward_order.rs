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
        // Production keeps the original conservative 6-position bound and the
        // same predecessor test (`max >= prev.min` stops; ties and overlaps
        // stay put) to preserve bounded prior order. 16-neighbor sorting was
        // not the source of pixel drift; the 6-position window remains so a
        // later batch cannot move past more predecessors than before.
        // Relocate once with rotate_right instead of up to six adjacent swaps
        // so a reversed stream still cannot turn preparation quadratic.
        const WINDOW: usize = 6;
        let end = self.sorted.len();
        self.sorted.push(item);
        let mut dest = end;
        let limit = end.saturating_sub(WINDOW);
        while dest > limit && !(self.sorted[end].max >= self.sorted[dest - 1].min) {
            dest -= 1;
        }
        if dest < end {
            self.sorted[dest..=end].rotate_right(1);
            self.swaps += end - dest;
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

#[cfg(test)]
fn push_interval(order: &mut Order, i: usize, min: f32, max: f32) {
    order.push(Batch {
        range: (i, i + 1),
        min,
        max,
    });
}

#[cfg(test)]
fn order_ids(order: &Order) -> Vec<usize> {
    order.ranges().map(|r| r.0).collect()
}

#[test]
fn opaque_depth_order_stops_at_six_disjoint_batches() {
    let mut order = Order::default();
    for i in 0..8 {
        let max = 0.90 - 0.10 * i as f32;
        push_interval(&mut order, i, max - 0.04, max);
    }
    // Bound is exactly 6: each nearer batch may pass six predecessors, so the
    // eighth (id 7) can reach [6, 7, ...] but never jumps the seventh (id 6).
    assert_eq!(order_ids(&order), [6, 7, 5, 4, 3, 2, 1, 0]);
    assert_eq!(order_ids(&order)[0], 6);
    assert_eq!(order_ids(&order)[1], 7);
    assert_eq!(
        order.ranges().collect::<Vec<_>>(),
        [
            (6, 7),
            (7, 8),
            (5, 6),
            (4, 5),
            (3, 4),
            (2, 3),
            (1, 2),
            (0, 1)
        ]
    );
}

#[test]
fn opaque_depth_order_adversarial_overlaps_do_not_jump() {
    let mut order = Order::default();
    // C can pass B, but overlaps A and must stop there instead of jumping front.
    push_interval(&mut order, 0, 0.20, 0.50);
    push_interval(&mut order, 1, 0.70, 0.80);
    push_interval(&mut order, 2, 0.40, 0.45);
    assert_eq!(order_ids(&order), [0, 2, 1]);

    // Touching intervals and identical ties keep the original instance slots.
    let mut ties = Order::default();
    push_interval(&mut ties, 10, 0.30, 0.40);
    push_interval(&mut ties, 11, 0.30, 0.40);
    push_interval(&mut ties, 12, 0.40, 0.50);
    assert_eq!(order_ids(&ties), [10, 11, 12]);
    assert_eq!(ties.swaps, 0);
    assert_eq!(
        ties.ranges().collect::<Vec<_>>(),
        [(10, 11), (11, 12), (12, 13)]
    );
}

#[test]
fn opaque_depth_order_barriers_block_unknown_and_transparent() {
    let mut order = Order::default();
    push_interval(&mut order, 0, 0.80, 0.90);
    push_interval(&mut order, 1, 0.20, 0.30);
    push_interval(&mut order, 2, 0., 1.);
    // Nearer than every batch in front of the barrier, yet must stay behind it.
    for i in 3..10 {
        let max = 0.18 - 0.01 * (i - 3) as f32;
        push_interval(&mut order, i, max - 0.005, max);
    }
    assert_eq!(order_ids(&order), [1, 0, 2, 9, 8, 7, 6, 5, 4, 3]);
    assert_eq!(order.ranges().nth(2), Some((2, 3)));
    assert!(order
        .ranges()
        .skip(3)
        .all(|(start, end)| start >= 3 && end == start + 1));
}

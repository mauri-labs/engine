//! Cached route bounds and centered offsets for minimap drawing.

const MIN_RADIUS: f64 = 1.0;

/// Route geometry prepared for a minimap, rebuilt only when the route changes.
#[derive(Clone, Debug)]
pub struct RouteCache {
    source: Vec<[f64; 2]>,
    bounds: (f64, f64, f64),
    points: Vec<[f32; 2]>,
}

impl Default for RouteCache {
    fn default() -> Self {
        Self {
            source: Vec::new(),
            bounds: (0.0, 0.0, MIN_RADIUS),
            points: Vec::new(),
        }
    }
}

impl RouteCache {
    /// Rebuild when `route` differs in content from the cached route.
    /// Returns `true` if the cache was rebuilt.
    pub fn update(&mut self, route: &[[f64; 2]]) -> bool {
        if same_route(&self.source, route) {
            return false;
        }
        self.source.clear();
        self.source.extend_from_slice(route);
        self.points.clear();
        self.bounds = (0.0, 0.0, MIN_RADIUS);

        let mut finite = route.iter().copied().filter(|&p| is_finite(p));
        let Some(first) = finite.next() else {
            return true;
        };
        let (mut lo, mut hi) = (first, first);
        for p in finite {
            for axis in 0..2 {
                lo[axis] = lo[axis].min(p[axis]);
                hi[axis] = hi[axis].max(p[axis]);
            }
        }
        let cx = midpoint(lo[0], hi[0]);
        let cz = midpoint(lo[1], hi[1]);

        let mut radius = MIN_RADIUS;
        self.points.reserve(route.len());
        for [x, z] in route.iter().copied().filter(|&p| is_finite(p)) {
            let (dx, dz) = (x - cx, z - cz);
            radius = radius.max(dx.hypot(dz));
            self.points.push([dx as f32, dz as f32]);
        }
        self.bounds = (cx, cz, radius);
        true
    }

    /// Bounding-box center `(x, z)` of the finite points and the largest
    /// distance from that center to any of them, at least 1.
    pub fn bounds(&self) -> (f64, f64, f64) {
        self.bounds
    }

    /// Unscaled offsets of the finite points from the center, in route order.
    pub fn points(&self) -> &[[f32; 2]] {
        &self.points
    }
}

fn is_finite([x, z]: [f64; 2]) -> bool {
    x.is_finite() && z.is_finite()
}

/// Treats NaN as equal to NaN so an unchanged route never rebuilds.
fn same_value(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

fn same_route(a: &[[f64; 2]], b: &[[f64; 2]]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(p, q)| same_value(p[0], q[0]) && same_value(p[1], q[1]))
}

fn midpoint(lo: f64, hi: f64) -> f64 {
    let sum = lo + hi;
    if sum.is_finite() {
        sum * 0.5
    } else {
        lo * 0.5 + hi * 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_bounds(cache: &RouteCache, expected: (f64, f64, f64)) {
        let actual = cache.bounds();
        assert!(
            (actual.0 - expected.0).abs() < 1e-9
                && (actual.1 - expected.1).abs() < 1e-9
                && (actual.2 - expected.2).abs() < 1e-9,
            "expected {expected:?}, got {actual:?}"
        );
    }

    #[test]
    fn client_cpu_route_default_is_empty() {
        let cache = RouteCache::default();
        assert_bounds(&cache, (0.0, 0.0, 1.0));
        assert!(cache.points().is_empty());
    }

    #[test]
    fn client_cpu_route_centers_and_measures_radius() {
        let mut cache = RouteCache::default();
        assert!(cache.update(&[[10.0, 20.0], [16.0, 28.0]]));
        assert_bounds(&cache, (13.0, 24.0, 5.0));
        assert_eq!(cache.points(), &[[-3.0, -4.0], [3.0, 4.0]]);
    }

    #[test]
    fn client_cpu_route_radius_uses_points_not_box_corner() {
        let mut cache = RouteCache::default();
        // Diamond: the box half-diagonal is about 5.66, the farthest point is 4.
        assert!(cache.update(&[[4.0, 0.0], [0.0, 4.0], [-4.0, 0.0], [0.0, -4.0]]));
        assert_bounds(&cache, (0.0, 0.0, 4.0));
    }

    #[test]
    fn client_cpu_route_center_ignores_point_density() {
        let mut cache = RouteCache::default();
        assert!(cache.update(&[[0.0, 0.0], [0.0, 0.0], [1.0, 0.0], [10.0, 0.0]]));
        assert_bounds(&cache, (5.0, 0.0, 5.0));
    }

    #[test]
    fn client_cpu_route_preserves_order_and_duplicates() {
        let mut cache = RouteCache::default();
        assert!(cache.update(&[[8.0, -2.0], [2.0, 6.0], [8.0, -2.0], [5.0, 2.0]]));
        assert_eq!(
            cache.points(),
            &[[3.0, -4.0], [-3.0, 4.0], [3.0, -4.0], [0.0, 0.0]]
        );
    }

    #[test]
    fn client_cpu_route_enforces_minimum_radius() {
        let mut cache = RouteCache::default();
        assert!(cache.update(&[[7.0, -9.0]]));
        assert_bounds(&cache, (7.0, -9.0, 1.0));
        assert_eq!(cache.points(), &[[0.0, 0.0]]);

        assert!(cache.update(&[[0.0, 0.0], [1.0, 0.0]]));
        assert_bounds(&cache, (0.5, 0.0, 1.0));
        assert_eq!(cache.points(), &[[-0.5, 0.0], [0.5, 0.0]]);
    }

    #[test]
    fn client_cpu_route_skips_unchanged_content() {
        let mut cache = RouteCache::default();
        let route = vec![[0.0, 0.0], [6.0, 8.0]];
        assert!(cache.update(&route));
        assert!(!cache.update(&route));
        let copy = route.clone();
        assert!(!cache.update(&copy));
        assert_bounds(&cache, (3.0, 4.0, 5.0));
    }

    #[test]
    fn client_cpu_route_detects_in_place_changes() {
        let mut cache = RouteCache::default();
        let mut route = [[0.0, 0.0], [6.0, 8.0]];
        assert!(cache.update(&route));

        route[1][0] = 12.0;
        assert!(cache.update(&route));
        assert_bounds(&cache, (6.0, 4.0, 52.0_f64.sqrt()));

        route[1][1] = 16.0;
        assert!(cache.update(&route));
        assert_bounds(&cache, (6.0, 8.0, 10.0));
        assert_eq!(cache.points(), &[[-6.0, -8.0], [6.0, 8.0]]);

        route.swap(0, 1);
        assert!(cache.update(&route));
        assert_eq!(cache.points(), &[[6.0, 8.0], [-6.0, -8.0]]);
    }

    #[test]
    fn client_cpu_route_detects_length_changes() {
        let mut cache = RouteCache::default();
        let mut route = vec![[0.0, 0.0], [6.0, 8.0]];
        assert!(cache.update(&route));

        route.push([12.0, 16.0]);
        assert!(cache.update(&route));
        assert_eq!(cache.points().len(), 3);
        assert_bounds(&cache, (6.0, 8.0, 10.0));

        assert!(cache.update(&route[..2]));
        assert_eq!(cache.points().len(), 2);
        assert_bounds(&cache, (3.0, 4.0, 5.0));

        assert!(cache.update(&[]));
        assert_bounds(&cache, (0.0, 0.0, 1.0));
        assert!(cache.points().is_empty());
        assert!(!cache.update(&[]));
    }

    #[test]
    fn client_cpu_route_ignores_nonfinite_points() {
        let mut cache = RouteCache::default();
        let route = [
            [f64::NAN, 100.0],
            [0.0, 0.0],
            [100.0, f64::INFINITY],
            [f64::NEG_INFINITY, 0.0],
            [6.0, 8.0],
            [0.0, f64::NAN],
        ];
        assert!(cache.update(&route));
        assert_bounds(&cache, (3.0, 4.0, 5.0));
        assert_eq!(cache.points(), &[[-3.0, -4.0], [3.0, 4.0]]);
        assert!(!cache.update(&route));
    }

    #[test]
    fn client_cpu_route_all_nonfinite_clears_previous() {
        let mut cache = RouteCache::default();
        assert!(cache.update(&[[10.0, 10.0], [20.0, 20.0]]));
        assert!(cache.update(&[[f64::INFINITY, 1.0], [1.0, f64::NAN]]));
        assert_bounds(&cache, (0.0, 0.0, 1.0));
        assert!(cache.points().is_empty());
    }

    #[test]
    fn client_cpu_route_keeps_precision_far_from_origin() {
        let mut cache = RouteCache::default();
        let far = 1.0e10;
        assert!(cache.update(&[[far, -far], [far + 6.0, -far + 8.0]]));
        assert_bounds(&cache, (far + 3.0, -far + 4.0, 5.0));
        assert_eq!(cache.points(), &[[-3.0, -4.0], [3.0, 4.0]]);
    }
}

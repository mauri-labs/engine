//! Cached route geometry, projection and mesh placement for minimaps.

use crate::egui::{self, pos2, vec2, Id, Pos2, Stroke, Vec2};
use std::sync::Arc;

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

/// Radius in logical screen points. Strokes are painted in order; use
/// Stroke::NONE for an unused layer.
#[derive(Clone, Copy, PartialEq)]
pub struct RouteStyle {
    pub radius: f32,
    pub strokes: [Stroke; 2],
    pub closed: bool,
}

/// Placement of scaled, centered map offsets on screen.
#[derive(Clone, Copy)]
pub struct MapView {
    pub center: Pos2,
    phi: f32,
    sin: f32,
    cos: f32,
}

impl MapView {
    pub fn new(center: Pos2, phi: f32) -> Self {
        let (sin, cos) = phi.sin_cos();
        Self {
            center,
            phi,
            sin,
            cos,
        }
    }

    /// Place a screen offset using the inverse rotation, e.g. for a compass.
    pub fn inverse_place(self, p: Vec2) -> Pos2 {
        self.center
            + vec2(
                p.x * self.cos + p.y * self.sin,
                -p.x * self.sin + p.y * self.cos,
            )
    }

    pub fn place(self, p: Vec2) -> Pos2 {
        if self.phi != 0.0 {
            let (sin, cos) = (self.sin, self.cos);
            self.center + vec2(p.x * cos - p.y * sin, p.x * sin + p.y * cos)
        } else {
            self.center + p
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct RoadKey {
    style: RouteStyle,
    pixels_per_point: f32,
    options: egui::epaint::TessellationOptions,
}

#[derive(Clone)]
struct RoadMesh {
    key: RoadKey,
    /// Unrotated road around the origin.
    base: egui::Mesh,
    /// `base` with its vertices moved into the last view.
    placed: Arc<egui::Mesh>,
    center: Pos2,
    phi: f32,
}

impl RoadMesh {
    fn build(ctx: &egui::Context, key: RoadKey, points: &[[f32; 2]], scale: f32) -> Self {
        let mut pts = Vec::with_capacity(points.len() + 1);
        pts.extend(points.iter().map(|p| pos2(p[0] * scale, p[1] * scale)));
        if key.style.closed {
            pts.push(pts[0]);
        }
        // The destination painter clips after translation and rotation.
        let shapes = key
            .style
            .strokes
            .into_iter()
            .filter(|stroke| !stroke.is_empty())
            .map(|stroke| egui::epaint::ClippedShape {
                clip_rect: egui::Rect::EVERYTHING,
                shape: egui::Shape::line(pts.clone(), stroke),
            })
            .collect();
        let mut base = egui::Mesh::default();
        for clipped in ctx.tessellate(shapes, key.pixels_per_point) {
            if let egui::epaint::Primitive::Mesh(mesh) = clipped.primitive {
                base.append(mesh);
            }
        }
        Self {
            key,
            placed: Arc::new(base.clone()),
            base,
            center: Pos2::ZERO,
            phi: 0.0,
        }
    }

    fn placed(&mut self, view: MapView) -> Arc<egui::Mesh> {
        if self.center != view.center || self.phi != view.phi {
            let mesh = Arc::make_mut(&mut self.placed);
            for (out, base) in mesh.vertices.iter_mut().zip(&self.base.vertices) {
                out.pos = view.place(base.pos.to_vec2());
            }
            self.center = view.center;
            self.phi = view.phi;
        }
        self.placed.clone()
    }
}

#[derive(Default, Clone)]
struct CachedMap {
    route: RouteCache,
    road: Option<RoadMesh>,
}

/// Projected polyline and the mapping for independently drawn markers.
pub struct MappedRoute {
    pub bounds: (f64, f64, f64),
    pub scale: f32,
    pub mesh: Option<Arc<egui::Mesh>>,
    /// First two finite points in screen coordinates, in source order.
    pub lead: Option<[Pos2; 2]>,
    pub route_changed: bool,
    pub mesh_rebuilt: bool,
    view: MapView,
}

impl MappedRoute {
    pub fn project(&self, x: f64, z: f64) -> Pos2 {
        self.view
            .place(vec2((x - self.bounds.0) as f32, (z - self.bounds.1) as f32) * self.scale)
    }
}

/// Retain one route per context and map id. Rotation and translation only
/// reposition vertices. Input content, style, display density and tessellation
/// changes invalidate the base mesh. Call after the first egui pass has begun.
pub fn map_route(
    ctx: &egui::Context,
    id: Id,
    route: &[[f64; 2]],
    style: RouteStyle,
    view: MapView,
) -> MappedRoute {
    let key = RoadKey {
        style,
        pixels_per_point: ctx.pixels_per_point(),
        options: ctx.tessellation_options(|options| *options),
    };
    // Move storage out briefly so no egui data guard overlaps tessellation.
    let mut cache =
        ctx.data_mut(|data| std::mem::take(data.get_temp_mut_or_default::<CachedMap>(id)));
    let route_changed = cache.route.update(route);
    if route_changed {
        cache.road = None;
    }
    let bounds = cache.route.bounds();
    let scale = (style.radius as f64 / bounds.2) as f32;
    let points = cache.route.points();
    let mut result = MappedRoute {
        bounds,
        scale,
        view,
        mesh: None,
        lead: None,
        route_changed,
        mesh_rebuilt: false,
    };
    if points.len() >= 2 && scale.is_finite() && scale > 0. {
        if cache.road.as_ref().map(|road| road.key) != Some(key) {
            cache.road = Some(RoadMesh::build(ctx, key, points, scale));
            result.mesh_rebuilt = true;
        }
        let place = |p: [f32; 2]| view.place(vec2(p[0], p[1]) * scale);
        result.lead = Some([place(points[0]), place(points[1])]);
        result.mesh = cache.road.as_mut().map(|road| road.placed(view));
    }
    ctx.data_mut(|data| *data.get_temp_mut_or_default::<CachedMap>(id) = cache);
    result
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

#[cfg(test)]
mod mesh_tests {
    use super::*;

    #[test]
    fn cache_is_per_map_and_view_changes_preserve_old_meshes() {
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |_| {});
        let points = [[f64::NAN, 1.], [0., 0.], [6., 8.]];
        let style = RouteStyle {
            radius: 50.,
            closed: false,
            strokes: [Stroke::new(2., egui::Color32::WHITE), Stroke::NONE],
        };
        let view = MapView::new(Pos2::ZERO, 0.);
        let draw = |id, view, style| map_route(&ctx, Id::new(id), &points, style, view);
        let first = draw(0, view, style);
        assert!(first.route_changed && first.mesh_rebuilt);
        assert_eq!(first.lead, Some([pos2(-30., -40.), pos2(30., 40.)]));
        let mesh = first.mesh.unwrap();
        let saved = mesh.vertices[0].pos;
        let second = draw(0, view, style);
        assert!(!second.route_changed && !second.mesh_rebuilt);
        assert!(Arc::ptr_eq(&mesh, &second.mesh.unwrap()));
        let rotated = draw(
            0,
            MapView::new(pos2(5., 5.), std::f32::consts::FRAC_PI_2),
            style,
        );
        assert!(!rotated.mesh_rebuilt);
        assert!(rotated.project(6., 8.).distance(pos2(-35., 35.)) < 1e-4);
        assert_eq!(mesh.vertices[0].pos, saved);
        assert_ne!(rotated.mesh.unwrap().vertices[0].pos, saved);
        assert!(draw(1, view, style).mesh_rebuilt);
        let mut new_style = style;
        new_style.strokes[0].width = 3.;
        assert!(draw(0, view, new_style).mesh_rebuilt);
        new_style.closed = true;
        assert!(draw(0, view, new_style).mesh_rebuilt);
        let invalid = map_route(&ctx, Id::new(0), &points[..2], style, view);
        assert!(invalid.mesh.is_none() && invalid.lead.is_none());
    }
}

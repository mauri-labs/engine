use glam::{Mat4, Vec2, Vec3, Vec4};

/// XZ streaming distances and the vertical extent used for camera prefetch.
#[derive(Clone, Copy)]
pub struct StreamingPolicy {
    pub prefetch: f32,
    pub retain: f32,
    pub max_pending: usize,
    pub vertical_bounds: [f32; 2],
    pub view_prefetch_margin: f32,
    pub view_retain_margin: f32,
    pub retry_seconds: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Absent,
    Pending,
    Resident,
    Retry(f32),
}
struct Region {
    bounds: [f32; 4],
    state: State,
    bytes: u64,
    preview: bool,
    refine_after: f32,
}
impl Region {
    // Test the district volume against the six WebGPU clip planes. Extra space
    // around the walking bounds covers overhanging roofs and preloads at the edges.
    fn in_view(&self, planes: &[Vec4; 6], margin: f32, vertical: [f32; 2]) -> bool {
        let [left, back, right, front] = self.bounds;
        let centre = Vec3::new(
            (left + right) * 0.5,
            (vertical[0] + vertical[1]) * 0.5,
            (back + front) * 0.5,
        );
        let extent = Vec3::new(
            (right - left) * 0.5 + margin,
            (vertical[1] - vertical[0]) * 0.5,
            (front - back) * 0.5 + margin,
        );
        planes
            .iter()
            .all(|plane| plane.dot(centre.extend(1.)) + plane.truncate().abs().dot(extent) >= 0.)
    }
    fn distance(&self, p: Vec2) -> f32 {
        let [l, b, r, f] = self.bounds;
        Vec2::new(
            (l - p.x).max(p.x - r).max(0.),
            (b - p.y).max(p.y - f).max(0.),
        )
        .length_squared()
    }
}

pub struct Paging {
    policy: StreamingPolicy,
    regions: Vec<Region>,
    clock: f32,
    forecast: crate::forecast::TravelForecast,
    lookahead: Option<(Vec2, Vec2)>,
    budget: Option<(u64, f32)>,
    detail_radius: f32,
    ranked: Vec<(usize, f32)>,
    settled: Option<(Vec2, Option<Mat4>, f32)>,
    boundary: Option<(Vec2, bool)>,
    pub blocked: bool,
}
impl Paging {
    pub fn new(policy: StreamingPolicy) -> Self {
        Self {
            policy,
            regions: Vec::new(),
            clock: 0.,
            forecast: Default::default(),
            lookahead: None,
            budget: None,
            detail_radius: f32::INFINITY,
            ranked: Vec::new(),
            settled: None,
            boundary: None,
            blocked: false,
        }
    }

    pub fn enable(&mut self, bounds: impl IntoIterator<Item = [f32; 4]>) -> bool {
        if !self.regions.is_empty() {
            return false;
        }
        let regions: Vec<_> = bounds
            .into_iter()
            .map(|bounds| Region {
                bounds,
                state: State::Absent,
                bytes: 0,
                preview: false,
                refine_after: 0.,
            })
            .collect();
        if regions.is_empty()
            || regions.iter().any(|region| {
                let [l, b, r, f] = region.bounds;
                !region.bounds.iter().all(|v| v.is_finite()) || l >= r || b >= f
            })
        {
            return false;
        }
        self.invalidate();
        self.regions = regions;
        true
    }

    pub fn resident_count(&self) -> usize {
        self.regions
            .iter()
            .filter(|r| r.state == State::Resident)
            .count()
    }
    pub fn tick(&mut self, dt: f32, p: Vec2, check_boundary: bool) {
        if !dt.is_finite() || dt < 0. || !p.is_finite() {
            return;
        }
        self.clock += dt;
        // Retain the entire prediction envelope. A region must never be both
        // requested for the next step and immediately evicted for this one.
        let margin = (self.policy.retain - self.policy.prefetch).max(0.);
        let ahead = self.forecast.advance(p, dt, 0.35, margin, 40.);
        let next = (ahead != p).then_some((p, ahead));
        if next != self.lookahead {
            self.lookahead = next;
            self.settled = None;
        }
        if check_boundary {
            self.blocked = self.missing_at(p);
        }
    }
    fn invalidate(&mut self) {
        self.settled = None;
        self.boundary = None;
    }
    fn missing_at(&mut self, p: Vec2) -> bool {
        if let Some((last, missing)) = self.boundary {
            if last == p {
                return missing;
            }
        }
        let missing = self
            .regions
            .iter()
            .any(|r| (r.preview || r.state != State::Resident) && r.distance(p) == 0.);
        self.boundary = Some((p, missing));
        missing
    }
    pub fn allow(&mut self, p: Vec2) -> bool {
        let missing = self.missing_at(p);
        self.blocked |= missing;
        !missing
    }
    /// Soft limit for streamed buffers. Always admit regions touching the
    /// protected radius, so a small budget cannot block movement at a seam.
    /// First loads have unknown cost. Remember sizes across eviction.
    pub fn set_budget(&mut self, bytes: u64, protected_radius: f32) {
        let budget = Some((bytes, protected_radius.max(0.).powi(2)));
        if self.budget != budget {
            self.settled = None;
            self.budget = budget;
        }
    }
    /// Beyond this distance the host may satisfy requests with a visual
    /// preview. Keep it visible during refinement, including transient failures.
    /// Once upgraded, retain full geometry until ordinary eviction.
    pub fn set_detail_radius(&mut self, radius: f32) {
        let squared = radius.max(0.).powi(2);
        if self.detail_radius != squared {
            self.settled = None;
            self.detail_radius = squared;
        }
    }

    pub fn wants_preview(&self, id: usize, p: Vec2) -> bool {
        self.regions.get(id).is_some_and(|r| {
            r.state == State::Pending && !r.preview && r.distance(p) > self.detail_radius
        })
    }

    pub fn finish_preview(&mut self, id: usize, bytes: u64) {
        if self.pending(id) {
            self.finish_sized(id, bytes);
            self.regions[id].preview = true;
            self.regions[id].refine_after = 0.;
        }
    }

    pub fn finish_sized(&mut self, id: usize, bytes: u64) {
        if self.pending(id) {
            self.regions[id].bytes = bytes;
            self.finish(id, true);
        }
    }

    /// A settled plan stays valid until movement, configuration or residency
    /// changes, or the first retry deadline. Hosts must still drain completed IO.
    pub fn needs_update(&self, p: Vec2, view: Option<Mat4>) -> bool {
        !self
            .settled
            .is_some_and(|(last, camera, until)| last == p && camera == view && self.clock < until)
    }
    // Positive actions request index+1, negative actions cancel or evict it.
    pub fn next(&mut self, p: Vec2, view: Option<Mat4>) -> i32 {
        if !self.needs_update(p, view) {
            return 0;
        }
        self.invalidate();
        let mut until = f32::INFINITY;
        let planes = view.map(|view| {
            let [x, y, z, w] = view.transpose().to_cols_array_2d().map(Vec4::from_array);
            [w + x, w - x, w + y, w - y, z, w - z]
        });
        if let Some((i, r)) = self.regions.iter_mut().enumerate().find(|(_, r)| {
            r.state != State::Absent
                && r.distance(p) > self.policy.retain.powi(2)
                && !planes.as_ref().is_some_and(|v| {
                    r.in_view(
                        v,
                        self.policy.view_retain_margin,
                        self.policy.vertical_bounds,
                    )
                })
        }) {
            r.preview = false;
            r.state = State::Absent;
            return -(i as i32 + 1);
        }
        let full = self
            .regions
            .iter()
            .filter(|r| r.state == State::Pending)
            .count()
            >= self.policy.max_pending;
        self.ranked.clear();
        let ahead = self
            .lookahead
            .filter(|(last, _)| *last == p)
            .map(|(_, q)| q);
        for (i, r) in self.regions.iter().enumerate() {
            let distance = r.distance(p);
            // Use the real position for authorizing a crossing, protection
            // and refinement. Motion only ranks speculative requests.
            let priority = ahead.map_or(distance, |q| {
                if distance > self.policy.retain.powi(2) {
                    return distance;
                }
                distance.min(r.distance(q) + p.distance_squared(q) * 0.25)
            });
            let wanted = priority <= self.policy.prefetch.powi(2)
                || planes.as_ref().is_some_and(|v| {
                    r.in_view(
                        v,
                        self.policy.view_prefetch_margin,
                        self.policy.vertical_bounds,
                    )
                });
            if r.preview && r.refine_after > self.clock {
                until = until.min(r.refine_after);
            }
            let refine = r.preview && distance <= self.detail_radius;
            match r.state {
                State::Retry(at) if at > self.clock => {
                    until = until.min(at);
                    continue;
                }
                State::Resident if refine => (),
                State::Resident | State::Pending if self.budget.is_some() => (),
                State::Resident | State::Pending => continue,
                _ if !wanted => continue,
                _ => (),
            }
            // Retained regions outside the request volume lose priority first.
            self.ranked
                .push((i, if wanted { priority } else { f32::INFINITY }));
        }
        self.ranked
            .sort_unstable_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let (mut remaining, protected) = self.budget.unwrap_or((u64::MAX, 0.));
        let mut closest = None;
        for &(i, distance) in &self.ranked {
            let r = &mut self.regions[i];
            if self.budget.is_some()
                && r.distance(p) > protected
                && (remaining == 0 || r.bytes > remaining)
            {
                if matches!(r.state, State::Resident | State::Pending) {
                    r.preview = false;
                    r.state = State::Absent;
                    return -(i as i32 + 1);
                }
                continue;
            }
            remaining = remaining.saturating_sub(r.bytes);
            if !full
                && closest.is_none()
                && (!r.preview || self.clock >= r.refine_after)
                && distance.is_finite()
                && (matches!(r.state, State::Absent | State::Retry(_))
                    || (r.state == State::Resident
                        && r.preview
                        && r.distance(p) <= self.detail_radius))
            {
                closest = Some((i, distance));
            }
        }
        if let Some((i, _)) = closest {
            self.regions[i].state = State::Pending;
            return i as i32 + 1;
        }
        self.settled = Some((p, view, until));
        0
    }
    pub fn pending(&self, id: usize) -> bool {
        self.regions
            .get(id)
            .is_some_and(|r| r.state == State::Pending)
    }
    pub fn finish(&mut self, id: usize, ok: bool) {
        if self.pending(id) {
            self.invalidate();
            self.regions[id].state = if ok {
                self.regions[id].preview = false;
                State::Resident
            } else if self.regions[id].preview {
                self.regions[id].refine_after = self.clock + self.policy.retry_seconds;
                State::Resident
            } else {
                State::Retry(self.clock + self.policy.retry_seconds)
            };
        }
    }
}

/// Limit prefetch depth for a conventional perspective view (clip w is
/// forward distance). Preserve the original near plane and orthographic views.
pub fn limited_view(mut view: Mat4, depth: f32) -> Mat4 {
    let w = view.row(3);
    if w.truncate().length() > 0.5 && depth.is_finite() && depth > 0. {
        // Preserve the near plane by scaling its entire equation so that
        // z=w at depth. For oblique projections leave the matrix alone.
        let z = view.row(2);
        let axis = w.truncate();
        let a = z.truncate().dot(axis) / axis.length_squared();
        let b = z.w - a * w.w;
        let denom = a * depth + b;
        if (z.truncate() - axis * a).length() < 1e-5 && b < 0. && denom > 0. && denom < depth {
            let row = z * (depth / denom);
            view.x_axis.z = row.x;
            view.y_axis.z = row.y;
            view.z_axis.z = row.z;
            view.w_axis.z = row.w;
        }
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    fn paging() -> Paging {
        let mut p = Paging::new(StreamingPolicy {
            prefetch: 40.,
            retain: 45.,
            max_pending: 2,
            vertical_bounds: [0., 4.],
            view_prefetch_margin: 0.,
            view_retain_margin: 0.,
            retry_seconds: 1.,
        });
        assert!(p.enable([[0., 0., 10., 10.], [10., 0., 20., 10.], [20., 0., 30., 10.]]));
        p
    }
    #[test]
    fn walking_advances_loading_but_never_unlocks_a_missing_region() {
        let mut p = paging();
        p.policy.prefetch = 4.;
        p.policy.retain = 9.;
        let here = Vec2::new(5., 5.);
        p.tick(0.1, Vec2::new(4., 5.), true);
        p.tick(0.1, here, true);
        assert_eq!(p.next(here, None), 1);
        p.finish(0, true);
        assert_eq!(p.next(here, None), 2);
        assert!(!p.allow(Vec2::new(10.1, 5.)));
        p.finish(1, false);
        assert!(!p.allow(Vec2::new(10.1, 5.)));
        p.tick(0.1, Vec2::new(25., 5.), true);
        assert!(p.lookahead.is_none());
        assert!(p.blocked);
    }

    #[test]
    fn settled_plans_wake_on_events_and_retry_without_motion() {
        let mut p = paging();
        let a = Vec2::splat(5.);
        p.set_budget(1000, 1.);
        assert_eq!(p.next(a, None), 1);
        assert_eq!(p.next(a, None), 2);
        assert_eq!(p.next(a, None), 0);
        p.set_budget(1000, 1.);
        assert!(!p.needs_update(a, None));
        assert!(p.needs_update(a, Some(Mat4::IDENTITY)));
        assert!(p.needs_update(Vec2::ZERO, None));
        assert!(!p.allow(a));
        p.finish(0, true);
        assert!(p.allow(a));
        p.finish(1, false);
        assert_eq!(p.next(a, None), 3);
        assert_eq!(p.next(a, None), 0);
        p.tick(0.5, a, true);
        assert!(!p.needs_update(a, None));
        p.tick(0.5, a, true);
        assert_eq!(p.next(a, None), 2);
        assert_eq!(p.next(a, None), 0);
        p.set_detail_radius(1.);
        assert!(p.needs_update(a, None));
        assert_eq!(p.next(a, None), 0);
        p.set_budget(500, 1.);
        assert!(p.needs_update(a, None));
    }
    #[test]
    fn preview_never_unlocks_motion_and_retries_upgrade() {
        let mut p = paging();
        let a = Vec2::splat(5.);
        let b = Vec2::new(15., 5.);
        p.set_detail_radius(3.);
        assert_eq!(p.next(a, None), 1);
        p.finish_sized(0, 100);
        assert_eq!(p.next(a, None), 2);
        assert!(p.wants_preview(1, a));
        p.finish_preview(1, 20);
        assert_eq!(p.next(a, None), 3);
        p.finish_preview(2, 20);
        assert_eq!(p.next(a, None), 0);
        assert!(!p.allow(b));
        assert_eq!(p.next(b, None), 2);
        assert!(!p.wants_preview(1, b));
        p.finish(1, false);
        assert_eq!(p.next(b, None), 0);
        p.tick(2., b, true);
        assert_eq!(p.next(b, None), 2);
        p.finish_sized(1, 100);
        assert!(p.allow(b));
        assert_eq!(p.next(a, None), 0);
        assert_eq!(p.next(Vec2::splat(200.), None), -1);
        assert_eq!(p.next(Vec2::splat(200.), None), -2);
        assert_eq!(p.next(Vec2::splat(200.), None), -3);
    }
    #[test]
    fn remembers_cost_without_churn_and_protects_crossings() {
        let mut p = paging();
        p.set_budget(10, 1.);
        let a = Vec2::splat(5.);
        assert_eq!(p.next(a, None), 1);
        p.finish_sized(0, 6);
        assert_eq!(p.next(a, None), 2);
        p.finish_sized(1, 6);
        assert_eq!(p.next(a, None), -2);
        assert_eq!(p.next(a, None), 3);
        p.finish_sized(2, 5);
        assert_eq!(p.next(a, None), -3);
        assert_eq!(p.next(a, None), 0);
        let edge = Vec2::new(10., 5.);
        assert_eq!(p.next(edge, None), 2);
        p.finish_sized(1, 6);
        assert_eq!(p.next(edge, None), 0);
        assert!(p.allow(edge));
        assert_eq!(p.next(Vec2::new(16., 5.), None), -1);
    }
    #[test]
    fn cap_projection_preserves_near_and_never_extends_far() {
        let v = Mat4::perspective_rh(1., 1., 0.2, 500.);
        let short = limited_view(v, 55.);
        assert!(short.project_point3(Vec3::NEG_Z * 0.2).z.abs() < 1e-5);
        assert!((short.project_point3(Vec3::NEG_Z * 55.).z - 1.).abs() < 1e-5);
        assert_eq!(limited_view(v, 900.), v);
        assert_eq!(limited_view(Mat4::IDENTITY, 5.), Mat4::IDENTITY);
    }
}

/// Three quality tiers. Feed one mean frame time per sampling window
/// (roughly half a second). Require sustained headroom before increasing.
#[derive(Default)]
pub struct AdaptiveQuality {
    slow: u8,
    fast: u8,
}
impl AdaptiveQuality {
    pub fn sample(&mut self, level: u8, ms: f32, stable: bool) -> u8 {
        let level = level.min(2);
        if !stable || !ms.is_finite() || ms <= 0. {
            *self = Self::default();
            return level;
        }
        self.slow = if ms > 35. {
            self.slow.saturating_add(1)
        } else {
            0
        };
        self.fast = if ms < 19. {
            self.fast.saturating_add(1)
        } else {
            0
        };
        if self.slow >= 5 {
            self.slow = 0;
            level.saturating_sub(1)
        } else if self.fast >= 16 {
            self.fast = 0;
            (level + 1).min(2)
        } else {
            level
        }
    }
}
#[test]
fn quality_recovers_more_slowly_and_ignores_loading() {
    let mut q = AdaptiveQuality::default();
    for _ in 0..4 {
        assert_eq!(q.sample(1, 40., true), 1);
    }
    assert_eq!(q.sample(1, 40., false), 1);
    for _ in 0..4 {
        assert_eq!(q.sample(1, 40., true), 1);
    }
    assert_eq!(q.sample(1, 40., true), 0);
    for _ in 0..15 {
        assert_eq!(q.sample(0, 16., true), 0);
    }
    assert_eq!(q.sample(0, 16., true), 1);
}

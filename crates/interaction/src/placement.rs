//! Placement queries over a floor and upright oriented fixtures. Y is up.

const MAX_SLABS: usize = 1024;
const AXIS_TOLERANCE: f64 = 1e-4;
const MAX_PICK_STEPS: f64 = 2048.;
const PICK_REFINEMENTS: usize = 10;
const PICK_SURFACE_GAP: f64 = 0.04;
const MAX_ARC_TIME: f64 = 3.;
const MIN_ARC_STEP: f64 = 0.001;

/// Upright fixture. `u` and `v` are unit axes in XZ for `half[0]` and `half[2]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slab {
    pub center: [f64; 3],
    pub half: [f64; 3],
    pub u: [f64; 2],
    pub v: [f64; 2],
    pub support: bool,
}

/// Horizontal extent of a placed object. A round footprint uses `half[0]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Footprint {
    pub half: [f64; 2],
    pub yaw: f64,
    pub round: bool,
}

/// Validated floor and fixtures for placement queries.
#[derive(Clone, Debug)]
/// Height queries (`height`, `pick`, `arc`) conservatively project footprints
/// onto the fixture axes. `intersects` tests exact horizontal clearance.
/// These placement hints do not replace a physics query for final authorization.
pub struct Field {
    floor: f64,
    boxes: Vec<Slab>,
}

fn finite(values: &[f64]) -> bool {
    values.iter().all(|v| v.is_finite())
}

fn extent(value: f64) -> bool {
    value.is_finite() && value >= 0.
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn unit(axis: [f64; 2]) -> bool {
    finite(&axis) && (axis[0].hypot(axis[1]) - 1.).abs() <= AXIS_TOLERANCE
}

impl Slab {
    fn valid(&self) -> bool {
        finite(&self.center)
            && self.half.iter().all(|h| h.is_finite() && *h > 0.)
            && unit(self.u)
            && unit(self.v)
            && dot(self.u, self.v).abs() <= AXIS_TOLERANCE
    }

    fn top(&self) -> f64 {
        self.center[1] + self.half[1]
    }
}

/// Footprint with its world axes resolved once per query.
#[derive(Clone, Copy)]
struct Shape {
    half: [f64; 2],
    x: [f64; 2],
    z: [f64; 2],
    round: bool,
}

impl Shape {
    const POINT: Shape = Shape {
        half: [0., 0.],
        x: [1., 0.],
        z: [0., 1.],
        round: false,
    };

    fn new(p: Footprint) -> Option<Self> {
        if !p.yaw.is_finite() || !extent(p.half[0]) || !extent(p.half[1]) {
            return None;
        }
        let (s, c) = p.yaw.sin_cos();
        Some(Shape {
            half: p.half,
            x: [c, -s],
            z: [s, c],
            round: p.round,
        })
    }

    fn reach(&self, axis: [f64; 2]) -> f64 {
        if self.round {
            self.half[0]
        } else {
            dot(self.x, axis).abs() * self.half[0] + dot(self.z, axis).abs() * self.half[1]
        }
    }

    /// Conservative overlap on the fixture axes, used for heights and as a broadphase.
    fn overlaps(&self, x: f64, z: f64, slab: &Slab) -> bool {
        let d = [x - slab.center[0], z - slab.center[2]];
        dot(d, slab.u).abs() < slab.half[0] + self.reach(slab.u)
            && dot(d, slab.v).abs() < slab.half[2] + self.reach(slab.v)
    }

    /// Exact horizontal overlap. Touching boundaries count as clear.
    fn penetrates(&self, x: f64, z: f64, slab: &Slab) -> bool {
        // The broadphase already covers the fixture's own separating axes.
        if !self.overlaps(x, z, slab) {
            return false;
        }
        let d = [x - slab.center[0], z - slab.center[2]];
        if self.round {
            let a = dot(d, slab.u);
            let b = dot(d, slab.v);
            let closest = [
                a.clamp(-slab.half[0], slab.half[0]),
                b.clamp(-slab.half[2], slab.half[2]),
            ];
            let gap = (a - closest[0]).hypot(b - closest[1]);
            // A zero gap past the broadphase means the center lies on the fixture,
            // which also covers a zero-radius disk.
            return gap == 0. || gap < self.half[0];
        }
        let crosses = |axis: [f64; 2], half: f64| {
            let reach =
                dot(slab.u, axis).abs() * slab.half[0] + dot(slab.v, axis).abs() * slab.half[2];
            dot(d, axis).abs() < reach + half
        };
        crosses(self.x, self.half[0]) && crosses(self.z, self.half[1])
    }
}

impl Field {
    pub fn new(floor: f64, boxes: Vec<Slab>) -> Option<Self> {
        if !floor.is_finite() || boxes.len() > MAX_SLABS || !boxes.iter().all(Slab::valid) {
            return None;
        }
        Some(Field { floor, boxes })
    }

    fn surface(&self, x: f64, z: f64, shape: &Shape, barriers: bool) -> Option<f64> {
        if !x.is_finite() || !z.is_finite() {
            return None;
        }
        let mut height = self.floor;
        for slab in &self.boxes {
            if !barriers && !slab.support {
                continue;
            }
            let top = slab.top();
            if top > height && shape.overlaps(x, z, slab) {
                height = top;
            }
        }
        height.is_finite().then_some(height)
    }

    /// Highest fixture top under the conservative footprint projection,
    /// never below the floor.
    pub fn height(&self, x: f64, z: f64, p: Footprint, barriers: bool) -> Option<f64> {
        let shape = Shape::new(p)?;
        self.surface(x, z, &shape, barriers)
    }

    /// Whether an upright volume penetrates any fixture by more than `tolerance` vertically.
    /// Horizontal clearance is exact, and `tolerance` applies only to height.
    pub fn intersects(
        &self,
        center: [f64; 3],
        half_y: f64,
        p: Footprint,
        tolerance: f64,
    ) -> Option<bool> {
        if !finite(&center) || !extent(half_y) || !extent(tolerance) {
            return None;
        }
        let shape = Shape::new(p)?;
        let [x, y, z] = center;
        let bottom = y - half_y + tolerance;
        let top = y + half_y - tolerance;
        if !bottom.is_finite() || !top.is_finite() {
            return None;
        }
        Some(self.boxes.iter().any(|slab| {
            bottom < slab.top()
                && slab.center[1] - slab.half[1] < top
                && shape.penetrates(x, z, slab)
        }))
    }

    /// First support surface hit by a ray `[origin xyz, direction xyz]`.
    pub fn pick(&self, ray: [f64; 6], max: f64, stride: f64) -> Option<[f64; 3]> {
        if !finite(&ray) || !max.is_finite() || !stride.is_finite() || stride <= 0. || max <= 0. {
            return None;
        }
        let [x, y, z, u, v, w] = ray;
        let sample = |t: f64| self.surface(x + u * t, z + w * t, &Shape::POINT, false);
        let steps = (max / stride).ceil().min(MAX_PICK_STEPS) as u32;
        for i in 1..=steps {
            let mut hi = max.min(i as f64 * stride);
            let ry = y + v * hi;
            if !ry.is_finite() {
                return None;
            }
            if ry > sample(hi)? {
                continue;
            }
            let mut lo = (i - 1) as f64 * stride;
            for _ in 0..PICK_REFINEMENTS {
                let t = (lo + hi) / 2.;
                if y + v * t <= sample(t)? {
                    hi = t;
                } else {
                    lo = t;
                }
            }
            let h = sample(hi)?;
            // A vertical face isn't a placement surface.
            return ((h - y - v * hi).abs() < PICK_SURFACE_GAP).then_some([
                x + u * hi,
                h,
                z + w * hi,
            ]);
        }
        None
    }

    /// Ballistic path ending where it meets the fixtures raised by `radius`.
    /// Contact uses the same conservative footprint projection as `height`.
    pub fn arc(
        &self,
        origin: [f64; 3],
        velocity: [f64; 3],
        gravity: f64,
        p: Footprint,
        radius: f64,
        step: f64,
    ) -> Vec<[f64; 3]> {
        if !finite(&origin)
            || !finite(&velocity)
            || !gravity.is_finite()
            || !extent(radius)
            || !step.is_finite()
            || step < MIN_ARC_STEP
        {
            return Vec::new();
        }
        let Some(shape) = Shape::new(p) else {
            return Vec::new();
        };
        let [ox, oy, oz] = origin;
        let [vx, vy, vz] = velocity;
        let mut path = Vec::with_capacity((MAX_ARC_TIME / step).ceil() as usize + 2);
        let mut prev: Option<[f64; 3]> = None;
        let mut prev_h = 0.;
        let mut i = 0u32;
        let mut t = 0.;
        loop {
            let x = ox + vx * t;
            let y = oy + vy * t - 0.5 * gravity * t * t;
            let z = oz + vz * t;
            let Some(ground) = self.surface(x, z, &shape, true) else {
                return Vec::new();
            };
            let gy = ground + radius;
            let h = y - gy;
            if !gy.is_finite() || !h.is_finite() {
                return Vec::new();
            }
            if h <= 0. {
                match prev {
                    None => path.push([x, gy, z]),
                    Some(prev) => {
                        let a = prev_h / (prev_h - h);
                        let hit = [
                            prev[0] + (x - prev[0]) * a,
                            prev[1] + (y - prev[1]) * a,
                            prev[2] + (z - prev[2]) * a,
                        ];
                        if !finite(&hit) {
                            return Vec::new();
                        }
                        path.push(hit);
                    }
                }
                return path;
            }
            let point = [x, y, z];
            path.push(point);
            prev = Some(point);
            prev_h = h;
            if t >= MAX_ARC_TIME {
                return path;
            }
            i += 1;
            t = (i as f64 * step).min(MAX_ARC_TIME);
        }
    }
}

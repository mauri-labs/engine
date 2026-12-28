use engine_interaction::placement::*;
use std::f64::consts::FRAC_PI_2;

fn slab(center: [f64; 3], half: [f64; 3], yaw: f64, support: bool) -> Slab {
    let (s, c) = yaw.sin_cos();
    Slab {
        center,
        half,
        u: [c, -s],
        v: [s, c],
        support,
    }
}

fn block(center: [f64; 3], half: [f64; 3]) -> Slab {
    slab(center, half, 0., true)
}

fn rect(x: f64, z: f64, yaw: f64) -> Footprint {
    Footprint {
        half: [x, z],
        yaw,
        round: false,
    }
}

fn disk(r: f64) -> Footprint {
    Footprint {
        half: [r, r],
        yaw: 0.,
        round: true,
    }
}

fn field(boxes: Vec<Slab>) -> Field {
    Field::new(0., boxes).unwrap()
}

fn near(a: f64, b: f64, eps: f64) {
    assert!((a - b).abs() <= eps, "{a} != {b}");
}

#[test]
fn height_takes_highest_support_above_floor() {
    let p = rect(0.25, 0.25, 0.);
    let f = field(vec![
        block([0., 0.5, 0.], [1., 0.5, 1.]),
        block([0., 1., 0.], [0.5, 1., 0.5]),
        slab([0., 1.5, 0.], [0.25, 1.5, 0.25], 0., false),
        block([10., -1., 0.], [1., 0.5, 1.]),
    ]);
    assert_eq!(f.height(0., 0., p, false), Some(2.));
    assert_eq!(f.height(0., 0., p, true), Some(3.));
    assert_eq!(f.height(1., 0., p, false), Some(1.));
    assert_eq!(f.height(10., 0., p, false), Some(0.));
    // Touching edges is not a strict overlap.
    assert_eq!(f.height(1.25, 0., p, false), Some(0.));
    assert_eq!(f.height(1.24, 0., p, false), Some(1.));
}

#[test]
fn rotated_oblong_slab_and_footprint() {
    let yaw = 0.6;
    let (s, c) = f64::sin_cos(yaw);
    let (u, v) = ([c, -s], [s, c]);
    let at = |a: f64, b: f64| [u[0] * a + v[0] * b, u[1] * a + v[1] * b];

    let f = field(vec![slab([0., 0.5, 0.], [2., 0.5, 0.25], yaw, true)]);
    let small = rect(0.05, 0.05, 0.);
    let [x, z] = at(1.5, 0.);
    assert_eq!(f.height(x, z, small, false), Some(1.));
    assert_eq!(f.height(x, -z, small, false), Some(0.));

    let oblong = rect(1., 0.2, yaw);
    let [x, z] = at(0., 0.4);
    assert_eq!(f.height(x, z, oblong, false), Some(1.));
    let [x, z] = at(0., 0.5);
    assert_eq!(f.height(x, z, oblong, false), Some(0.));
    assert_eq!(
        f.height(x, z, rect(1., 0.2, yaw + FRAC_PI_2), false),
        Some(1.)
    );

    let [x, z] = at(0.8, 0.);
    // Mirror angles have identical projections on an axis-aligned post.
    // The placement hint is conservative in the fixture's frame.
    let aligned = field(vec![block([x, 0.5, z], [0.05, 0.5, 0.05])]);
    for a in [yaw, -yaw] {
        assert_eq!(aligned.height(0., 0., rect(1., 0.05, a), false), Some(1.));
    }
    // A post rotated with the item distinguishes the two directions.
    let post = field(vec![slab([x, 0.5, z], [0.05, 0.5, 0.05], yaw, true)]);
    assert_eq!(post.height(0., 0., rect(1., 0.05, yaw), false), Some(1.));
    assert_eq!(post.height(0., 0., rect(1., 0.05, -yaw), false), Some(0.));
    assert_eq!(
        post.intersects([0., 0.5, 0.], 0.2, rect(1., 0.05, yaw), 0.),
        Some(true)
    );
    assert_eq!(
        post.intersects([0., 0.5, 0.], 0.2, rect(1., 0.05, -yaw), 0.),
        Some(false)
    );
}

fn hit(f: &Field, x: f64, z: f64, p: Footprint) -> bool {
    f.intersects([x, 0.5, z], 0.2, p, 0.).unwrap()
}

#[test]
fn intersects_distinguishes_mirrored_yaw_on_aligned_post() {
    let yaw = 0.6;
    let (s, c) = f64::sin_cos(yaw);
    let aligned = field(vec![block([0.8 * c, 0.5, -0.8 * s], [0.05, 0.5, 0.05])]);
    let along = rect(1., 0.05, yaw);
    let mirrored = rect(1., 0.05, -yaw);
    // Heights stay conservative for both directions.
    assert_eq!(aligned.height(0., 0., along, false), Some(1.));
    assert_eq!(aligned.height(0., 0., mirrored, false), Some(1.));
    // Exact clearance separates the mirrored footprint.
    assert!(hit(&aligned, 0., 0., along));
    assert!(!hit(&aligned, 0., 0., mirrored));
    let path = aligned.arc([0., 2., 0.], [0., -1., 0.], 0., mirrored, 0., 0.1);
    assert_eq!(path.last().unwrap()[1], 1.);
}

#[test]
fn round_corner_tangency_is_clear_and_slight_overlap_intersects() {
    let f = field(vec![block([0., 0.5, 0.], [1., 0.5, 1.])]);
    let ball = disk(5.);
    for (sx, sz) in [(1., 1.), (-1., 1.), (1., -1.), (-1., -1.)] {
        // A 3-4 offset puts the corner exactly one radius away.
        let (x, z) = (4. * sx, 5. * sz);
        assert_eq!(f.height(x, z, ball, false), Some(1.));
        assert!(!hit(&f, x, z, ball));
        assert!(hit(&f, x, 4.99 * sz, ball));
        assert!(hit(&f, x, z, disk(5.01)));
        assert!(!hit(&f, 4.01 * sx, z, ball));
    }
    // Face contact keeps the strict-overlap convention.
    assert!(!hit(&f, 6., 0., ball));
    assert!(hit(&f, 5.99, 0., ball));
}

#[test]
fn intersects_uses_both_frames_on_rotated_slabs() {
    let yaw = 0.5;
    let post = slab([2., 0.5, -3.], [1., 0.5, 0.5], yaw, true);
    let f = field(vec![post]);
    let world = |a: f64, b: f64| {
        (
            post.center[0] + post.u[0] * a + post.v[0] * b,
            post.center[2] + post.u[1] * a + post.v[1] * b,
        )
    };

    let tilt = 0.6;
    let (s, c) = f64::sin_cos(tilt);
    let bar = rect(1., 0.05, yaw + tilt);
    // Slide the bar along its own short axis, expressed in the slab frame.
    let limit = s * post.half[0] + c * post.half[2] + bar.half[1];
    let (x, z) = world(s * (limit + 0.02), c * (limit + 0.02));
    assert_eq!(f.height(x, z, bar, false), Some(1.));
    assert!(!hit(&f, x, z, bar));
    let (x, z) = world(s * (limit - 0.02), c * (limit - 0.02));
    assert!(hit(&f, x, z, bar));

    // The slab's own axes still reject separation along them.
    let (x, z) = world(2.5, 0.);
    assert!(!hit(&f, x, z, bar));

    let ball = disk(0.5);
    let (x, z) = world(1. + 0.4, 0.5 + 0.4);
    assert_eq!(f.height(x, z, ball, false), Some(1.));
    assert!(!hit(&f, x, z, ball));
    let (x, z) = world(1. + 0.3, 0.5 + 0.39);
    assert!(hit(&f, x, z, ball));
    let (x, z) = world(-1. - 0.4, -0.5 - 0.4);
    assert!(!hit(&f, x, z, ball));
}

#[test]
fn degenerate_point_intersects_only_inside_slab() {
    let f = field(vec![block([0., 0.5, 0.], [1., 0.5, 0.5])]);
    for p in [rect(0., 0., 0.), rect(0., 0., 0.7), disk(0.)] {
        assert!(hit(&f, 0., 0., p));
        assert!(hit(&f, 0.99, -0.49, p));
        assert!(!hit(&f, 1., 0., p));
        assert!(!hit(&f, 0., 0.5, p));
        assert!(!hit(&f, 1., 0.5, p));
        assert!(!hit(&f, 1.01, 0., p));
    }

    let post = slab([1., 0.5, 2.], [1., 0.5, 0.5], 0.8, true);
    let f = field(vec![post]);
    for p in [rect(0., 0., -0.3), disk(0.)] {
        let at = |a: f64| (1. + post.u[0] * a, 2. + post.u[1] * a);
        let (x, z) = at(0.9);
        assert!(hit(&f, x, z, p));
        let (x, z) = at(1.1);
        assert!(!hit(&f, x, z, p));
    }
}

#[test]
fn vertical_tolerance_applies_only_to_height() {
    let post = slab([0., 1., 0.], [1., 0.5, 1.], 0.4, true);
    let f = field(vec![post]);
    for p in [rect(0.25, 0.25, 0.4), disk(0.25)] {
        // A horizontal overlap smaller than the tolerance still counts.
        let x = post.u[0] * 1.24;
        let z = post.u[1] * 1.24;
        let at = |y: f64, tol: f64| f.intersects([x, y, z], 0.25, p, tol);
        assert_eq!(at(1., 0.05), Some(true));
        assert_eq!(at(1.74, 0.), Some(true));
        assert_eq!(at(1.74, 0.05), Some(false));
        assert_eq!(at(1.6, 0.05), Some(true));
        assert_eq!(at(0.26, 0.), Some(true));
        assert_eq!(at(0.26, 0.05), Some(false));
        assert_eq!(at(0.4, 0.05), Some(true));
    }
}

#[test]
fn doorway_clearance_depends_on_yaw_and_height() {
    let f = field(vec![
        slab([-1.5, 1., 0.], [1., 1., 0.1], 0., false),
        slab([1.5, 1., 0.], [1., 1., 0.1], 0., false),
        slab([0., 2.25, 0.], [0.5, 0.25, 0.1], 0., false),
    ]);
    let along = rect(0.8, 0.2, FRAC_PI_2);
    let across = rect(0.8, 0.2, 0.);
    assert_eq!(f.intersects([0., 1., 0.], 0.8, along, 0.), Some(false));
    assert_eq!(f.intersects([0., 1., 0.], 0.8, across, 0.), Some(true));
    assert_eq!(f.intersects([0., 1.5, 0.], 0.8, along, 0.), Some(true));
    assert_eq!(f.height(0., 0., along, false), Some(0.));
    assert_eq!(f.height(0., 0., along, true), Some(2.5));
}

#[test]
fn sphere_uses_first_half_extent() {
    let f = field(vec![block([0., 0.5, 0.], [1., 0.5, 1.])]);
    let ball = Footprint {
        half: [0.5, 2.],
        yaw: 0.7,
        round: true,
    };
    for (x, z) in [(1., 0.), (0., 1.), (-1., 0.), (0., -1.)] {
        assert_eq!(f.height(1.4 * x, 1.4 * z, ball, false), Some(1.));
        assert_eq!(f.height(1.5 * x, 1.5 * z, ball, false), Some(0.));
        assert_eq!(f.height(1.6 * x, 1.6 * z, ball, false), Some(0.));
    }
    assert_eq!(f.intersects([1.4, 0.5, 0.], 0.5, ball, 0.), Some(true));
    assert_eq!(f.intersects([1.6, 0.5, 0.], 0.5, ball, 0.), Some(false));
}

#[test]
fn resting_is_clear_and_embedded_intersects() {
    let f = field(vec![block([0., 1., 0.], [1., 0.5, 1.])]);
    let p = rect(0.25, 0.25, 0.);
    let hit = |y, tol| f.intersects([0., y, 0.], 0.25, p, tol);
    assert_eq!(hit(1.75, 0.), Some(false));
    assert_eq!(hit(0.25, 0.), Some(false));
    assert_eq!(hit(1.74, 0.), Some(true));
    assert_eq!(hit(1.74, 0.05), Some(false));
    assert_eq!(hit(1.6, 0.05), Some(true));
    assert_eq!(hit(1., 0.05), Some(true));
    assert_eq!(
        field(vec![]).intersects([0., -1., 0.], 0.5, p, 0.),
        Some(false)
    );
}

#[test]
fn pick_finds_support_and_rejects_misses() {
    let f = field(vec![
        block([0., 0.5, 0.], [1., 0.5, 1.]),
        slab([4., 0.5, 0.], [1., 0.5, 1.], 0., false),
    ]);
    assert_eq!(
        f.pick([0., 2., 0., 0., -1., 0.], 40., 0.12),
        Some([0., 1., 0.])
    );
    // A point sample just outside the edge lands on the floor.
    assert_eq!(
        f.pick([1.01, 2., 0., 0., -1., 0.], 40., 0.12),
        Some([1.01, 0., 0.])
    );
    assert_eq!(
        f.pick([4., 2., 0., 0., -1., 0.], 40., 0.12),
        Some([4., 0., 0.])
    );

    let [x, y, z] = f.pick([-1.5, 3., 0., 0.6, -0.8, 0.], 40., 0.12).unwrap();
    near(x, 0., 1e-3);
    assert_eq!((y, z), (1., 0.));

    assert_eq!(f.pick([0., 2., 0., 0., 1., 0.], 40., 0.12), None);
    assert_eq!(f.pick([-3., 0.5, 0., 1., 0., 0.], 40., 0.12), None);
    assert_eq!(f.pick([0., 2., 0., 0., -1., 0.], 0.5, 0.12), None);
    assert_eq!(f.pick([0., 3000., 0., 0., -1., 0.], 4000., 1.), None);
}

#[test]
fn arc_lands_on_barriers_plus_radius() {
    let ball = disk(0.2);
    let open = field(vec![]);
    let path = open.arc([0., 1., 0.], [2., 0., 0.], 10., ball, 0.2, 0.05);
    assert_eq!(path[0], [0., 1., 0.]);
    near(path[2][0], 0.2, 1e-9);
    near(path[2][1], 0.95, 1e-9);
    let end = *path.last().unwrap();
    near(end[0], 0.8, 1e-6);
    near(end[1], 0.2, 1e-6);

    let table = field(vec![slab([1., 0.25, 0.], [1., 0.25, 1.], 0., false)]);
    let path = table.arc([0., 2., 0.], [1., 1., 0.], 10., ball, 0.2, 0.01);
    assert!(path.iter().any(|q| q[1] > 2.));
    near(path.last().unwrap()[1], 0.7, 1e-6);

    let wall = field(vec![slab([2., 2., 0.], [0.25, 2., 1.], 0., false)]);
    let path = wall.arc([0., 1., 0.], [4., 0., 0.], 1., ball, 0.2, 0.01);
    let end = *path.last().unwrap();
    near(end[0], 1.55, 0.05);

    assert_eq!(
        open.arc([0., 0.1, 0.], [1., 0., 0.], 10., ball, 0.2, 0.05),
        vec![[0., 0.2, 0.]]
    );

    let long = open.arc([0., 1000., 0.], [1., 0., 0.], 10., ball, 0.2, 0.1);
    assert_eq!(long.len(), 31);
    near(long[30][0], 3., 1e-9);
    near(long[30][1], 955., 1e-9);
    assert!(!open
        .arc([0., 1., 0.], [1., 0., 0.], 10., ball, 0.2, 0.001)
        .is_empty());
}

#[test]
fn field_validates_bounds_and_axes() {
    let many = |n: usize| {
        (0..n)
            .map(|i| block([i as f64 * 2., 0.5, 0.], [0.5; 3]))
            .collect()
    };
    let full = Field::new(0., many(1024)).unwrap();
    assert_eq!(full.height(2046., 0., disk(0.1), false), Some(1.));
    assert!(Field::new(0., many(1025)).is_none());

    let empty = Field::new(1.5, vec![]).unwrap();
    assert_eq!(empty.height(3., -2., disk(0.1), true), Some(1.5));
    assert_eq!(
        empty.pick([0., 3., 0., 0., -1., 0.], 10., 0.1),
        Some([0., 1.5, 0.])
    );

    assert!(Field::new(f64::NAN, vec![]).is_none());
    let base = || block([0., 0.5, 0.], [0.5; 3]);
    let check = |s: Slab| Field::new(0., vec![s]).is_some();
    assert!(check(Slab {
        u: [1.00002, 0.],
        ..base()
    }));
    assert!(!check(Slab {
        u: [1.001, 0.],
        ..base()
    }));
    assert!(!check(Slab {
        v: [0.001, 1.],
        ..base()
    }));
    assert!(!check(Slab {
        v: [1., 0.],
        ..base()
    }));
    assert!(!check(Slab {
        u: [f64::NAN, 0.],
        ..base()
    }));
    assert!(!check(Slab {
        center: [f64::INFINITY, 0., 0.],
        ..base()
    }));
    for half in [[0., 1., 1.], [1., -1., 1.], [1., 1., f64::NAN]] {
        assert!(!check(Slab { half, ..base() }));
    }
}

#[test]
fn malformed_queries_fail_safely() {
    let f = field(vec![block([0., 0.5, 0.], [1., 0.5, 1.])]);
    let p = disk(0.2);
    let bad = rect(-1., 1., 0.);
    let nan = f64::NAN;
    assert_eq!(f.height(nan, 0., p, false), None);
    assert_eq!(f.height(0., f64::INFINITY, p, true), None);
    assert_eq!(f.height(0., 0., bad, false), None);
    assert_eq!(f.height(0., 0., rect(1., 1., nan), false), None);

    assert_eq!(f.intersects([0., nan, 0.], 0.5, p, 0.), None);
    assert_eq!(f.intersects([0.; 3], -0.5, p, 0.), None);
    assert_eq!(f.intersects([0.; 3], 0.5, bad, 0.), None);
    assert_eq!(f.intersects([0.; 3], 0.5, p, nan), None);
    assert_eq!(f.intersects([0.; 3], 0.5, p, -0.1), None);

    let down = [0., 2., 0., 0., -1., 0.];
    assert_eq!(f.pick([nan, 2., 0., 0., -1., 0.], 10., 0.1), None);
    assert_eq!(f.pick(down, nan, 0.1), None);
    assert_eq!(f.pick(down, 10., 0.), None);
    assert_eq!(f.pick(down, 10., nan), None);

    let (o, v) = ([0., 3., 0.], [1., 0., 0.]);
    assert!(f.arc([nan, 3., 0.], v, 10., p, 0.2, 0.05).is_empty());
    assert!(f.arc(o, [nan, 0., 0.], 10., p, 0.2, 0.05).is_empty());
    assert!(f.arc(o, v, nan, p, 0.2, 0.05).is_empty());
    assert!(f.arc(o, v, 10., bad, 0.2, 0.05).is_empty());
    assert!(f.arc(o, v, 10., p, -0.2, 0.05).is_empty());
    assert!(f.arc(o, v, 10., p, 0.2, 0.0005).is_empty());
    assert!(f.arc(o, v, 10., p, 0.2, nan).is_empty());
}

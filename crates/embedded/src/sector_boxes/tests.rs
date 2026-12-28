use super::*;
use engine_streaming::sectors::SectorPolicy;
use glam::Vec2;

type Row = ([f32; 3], [f32; 3]);

const RADIUS: f32 = 0.2;

fn policy() -> SectorPolicy {
    SectorPolicy {
        origin: Vec2::ZERO,
        cell: 8.,
        footprint: 0.25,
        speed: 0.,
        latency: 1.,
        braking: 1000.,
        max_cells: 64,
        max_pending: 64,
    }
}

fn cube(x: f32, z: f32) -> Row {
    ([x, 0., z], [0.5, 0.5, 0.5])
}

fn world(rows: &[Row]) -> SectorBoxes {
    SectorBoxes::new(rows.iter().copied(), policy()).expect("valid sector boxes")
}

fn hits(boxes: &SectorBoxes, x: f32, z: f32) -> bool {
    boxes.overlaps_ball([x, 0., z], RADIUS)
}

fn resident_at(boxes: &SectorBoxes, x: f32, z: f32) -> bool {
    let point = Vec2::new(x, z);
    boxes.allows(point, point)
}

#[test]
fn seam_crossing_box_is_resident_once() {
    let mut boxes = world(&[([8., 0., 8.], [1., 1., 1.])]);

    assert!(boxes.update(Vec2::new(4., 4.), Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), 1);
    assert!(hits(&boxes, 7.5, 7.5));

    assert!(boxes.update(Vec2::new(8., 8.), Vec2::ZERO));
    for (x, z) in [(4., 4.), (12., 4.), (4., 12.), (12., 12.)] {
        assert!(resident_at(&boxes, x, z));
    }
    assert_eq!(boxes.resident_boxes(), 1);
    assert!(hits(&boxes, 8., 8.));
    assert!(hits(&boxes, 8.5, 7.5));
    assert!(!hits(&boxes, 10., 10.));

    assert!(boxes.update(Vec2::new(12., 12.), Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), 1);
    assert!(hits(&boxes, 8.5, 8.5));
}

#[test]
fn large_aabb_covers_cells_away_from_its_centre() {
    let slab: Row = ([60., 0., 4.], [58., 1., 1.]);
    let mut boxes = world(&[slab]);

    assert!(boxes.update(Vec2::new(4., 4.), Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), 1);
    assert!(hits(&boxes, 4., 4.));
    assert!(!hits(&boxes, 4., 6.));

    assert!(boxes.update(Vec2::new(4., 4.), Vec2::new(16., 0.)));
    assert!(resident_at(&boxes, 20., 4.));
    assert_eq!(boxes.resident_boxes(), 1);
    assert!(hits(&boxes, 20., 4.));

    assert!(boxes.update(Vec2::new(116., 4.), Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), 1);
    assert!(hits(&boxes, 116., 4.));
    assert!(!hits(&boxes, 119., 4.));
}

#[test]
fn far_cells_unload_after_walking_away() {
    let mut boxes = world(&[cube(4., 4.), cube(84., 4.), cube(86., 6.)]);
    let velocity = Vec2::new(4., 0.);

    assert!(boxes.update(Vec2::new(4., 4.), velocity));
    assert_eq!(boxes.resident_boxes(), 1);

    for step in 1..=20 {
        let position = Vec2::new(4. + 4. * step as f32, 4.);
        assert!(boxes.update(position, velocity));
        assert!(boxes.allows(position, position));
    }

    assert_eq!(boxes.resident_boxes(), 2);
    assert!(!resident_at(&boxes, 4., 4.));
    assert!(hits(&boxes, 84., 4.));
    assert!(hits(&boxes, 86., 6.));
    assert!(!hits(&boxes, 82., 2.));
}

#[test]
fn reversing_moves_lookahead_to_the_new_heading() {
    let mut boxes = world(&[cube(4., 4.), cube(20., 4.), cube(-12., 4.), cube(-10., 6.)]);
    let here = Vec2::new(4., 4.);

    assert!(boxes.update(here, Vec2::new(16., 0.)));
    assert_eq!(boxes.resident_boxes(), 2);
    assert!(resident_at(&boxes, 20., 4.));
    assert!(!resident_at(&boxes, -12., 4.));

    assert!(boxes.update(here, Vec2::new(-16., 0.)));
    assert_eq!(boxes.resident_boxes(), 3);
    assert!(boxes.allows(here, Vec2::new(-12., 4.)));
    assert!(!resident_at(&boxes, 20., 4.));
    assert!(hits(&boxes, 4., 4.));
    assert!(hits(&boxes, -12., 4.));
    assert!(!hits(&boxes, -14., 2.));

    let back = Vec2::new(-12., 4.);
    assert!(boxes.update(back, Vec2::new(-16., 0.)));
    assert_eq!(boxes.resident_boxes(), 2);
    assert!(!resident_at(&boxes, 4., 4.));
    assert!(hits(&boxes, -10., 6.));
}

#[test]
fn fast_sweep_loads_cells_ahead() {
    let rows: Vec<Row> = (0..6).map(|i| cube(4. + 8. * i as f32, 4.)).collect();
    let mut boxes = world(&rows);
    let start = Vec2::new(4., 4.);

    assert!(boxes.update(start, Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), 1);
    assert!(!boxes.allows(start, Vec2::new(28., 4.)));

    assert!(boxes.update(start, Vec2::new(24., 0.)));
    assert_eq!(boxes.resident_boxes(), 4);
    assert!(boxes.allows(start, Vec2::new(28., 4.)));
    for i in 0..4 {
        let x = 4. + 8. * i as f32;
        assert!(hits(&boxes, x, 4.));
        assert!(!hits(&boxes, x, 6.));
    }
    assert!(!resident_at(&boxes, 36., 4.));
    assert!(!resident_at(&boxes, 4., 12.));
}

#[test]
fn teleport_loads_destination_and_skips_the_path() {
    let mut boxes = world(&[cube(4., 4.), cube(44., 4.), cube(84., 4.), cube(86., 6.)]);
    let start = Vec2::new(4., 4.);
    let destination = Vec2::new(84., 4.);

    assert!(boxes.update(start, Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), 1);

    assert!(boxes.update(destination, Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), 2);
    assert!(boxes.allows(destination, destination + Vec2::new(1., 0.)));
    assert!(!resident_at(&boxes, 4., 4.));
    assert!(!resident_at(&boxes, 44., 4.));
    assert!(!boxes.allows(start, destination));
    assert!(hits(&boxes, 84., 4.));
    assert!(hits(&boxes, 86., 6.));
    assert!(!hits(&boxes, 82., 2.));

    assert!(boxes.update(start, Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), 1);
    assert!(resident_at(&boxes, 4., 4.));
    assert!(!resident_at(&boxes, 84., 4.));
}

#[cfg(feature = "physics")]
#[test]
fn resident_queries_match_static_collision() {
    use engine_physics::collision::StaticCollision;

    let rows: [Row; 5] = [
        ([3., 0., 3.], [1., 0.5, 0.75]),
        ([8., 0.5, 8.], [1.5, 1., 0.5]),
        ([12., -0.5, 4.], [0.5, 1.5, 2.]),
        ([4., 1., 12.], [2., 0.25, 1.]),
        ([12., 0., 12.], [0.25, 0.25, 0.25]),
    ];
    let reference = StaticCollision::from_boxes(rows).expect("valid static collision");
    let mut boxes = SectorBoxes::new(
        rows,
        SectorPolicy {
            footprint: 0.25,
            ..policy()
        },
    )
    .expect("valid sector boxes");
    assert!(boxes.update(Vec2::new(8., 8.), Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), rows.len());

    let mut probes = Vec::new();
    for (centre, half) in rows {
        probes.push(centre);
        for axis in 0..3 {
            for side in [-1., 1.] {
                for gap in [0.1, 0.3] {
                    let mut probe = centre;
                    probe[axis] += side * (half[axis] + gap);
                    probes.push(probe);
                }
            }
        }
        for gap in [0.1, 0.17] {
            probes.push([
                centre[0] + half[0] + gap,
                centre[1],
                centre[2] + half[2] + gap,
            ]);
            probes.push([
                centre[0] - half[0] - gap,
                centre[1] + half[1] + gap,
                centre[2] - half[2] - gap,
            ]);
        }
    }
    for x in 1..15 {
        for z in 1..15 {
            probes.push([x as f32 + 0.37, 0.13, z as f32 + 0.41]);
        }
    }

    let (mut blocked, mut clear) = (0, 0);
    for probe in probes {
        let expected = reference.overlaps_ball(probe, RADIUS);
        assert_eq!(
            boxes.overlaps_ball(probe, RADIUS),
            expected,
            "probe {probe:?}"
        );
        if expected {
            blocked += 1;
        } else {
            clear += 1;
        }
    }
    assert!(blocked > 0 && clear > 0);
}

#[test]
fn malformed_rows_are_rejected() {
    let valid = cube(4., 4.);
    let malformed: [Row; 9] = [
        ([f32::NAN, 0., 0.], [1., 1., 1.]),
        ([0., f32::INFINITY, 0.], [1., 1., 1.]),
        ([0., 0., f32::NEG_INFINITY], [1., 1., 1.]),
        ([0., 0., 0.], [0., 1., 1.]),
        ([0., 0., 0.], [1., 0., 1.]),
        ([0., 0., 0.], [1., 1., 0.]),
        ([0., 0., 0.], [-1., 1., 1.]),
        ([0., 0., 0.], [1., f32::NAN, 1.]),
        ([0., 0., 0.], [1., 1., f32::INFINITY]),
    ];
    for row in malformed {
        assert!(SectorBoxes::new([row], policy()).is_err(), "row {row:?}");
        assert!(
            SectorBoxes::new([valid, row], policy()).is_err(),
            "row {row:?}"
        );
    }

    let invalid_policy = SectorPolicy {
        cell: 0.,
        ..policy()
    };
    assert!(SectorBoxes::new([valid], invalid_policy).is_err());
}

#[test]
fn movement_outside_resident_cells_is_blocked() {
    let mut boxes = world(&[cube(2., 2.)]);
    let here = Vec2::new(4., 4.);

    assert!(!boxes.allows(here, here));
    assert!(hits(&boxes, 4., 4.));

    assert!(boxes.update(here, Vec2::ZERO));
    assert!(boxes.allows(here, Vec2::new(7.5, 4.)));
    assert!(!hits(&boxes, 4., 4.));
    assert!(!hits(&boxes, 7.5, 4.));

    for outside in [
        Vec2::new(7.9, 4.),
        Vec2::new(12., 4.),
        Vec2::new(4., 12.),
        Vec2::new(-4., 4.),
        Vec2::new(4., -4.),
        Vec2::new(100., 100.),
    ] {
        assert!(!boxes.allows(here, outside), "to {outside:?}");
        assert!(!boxes.allows(outside, here), "from {outside:?}");
        assert!(hits(&boxes, outside.x, outside.y), "ball at {outside:?}");
    }
}

#[test]
fn invalid_queries_fail_closed() {
    let mut boxes = world(&[cube(2., 2.)]);
    let here = Vec2::new(4., 4.);
    assert!(boxes.update(here, Vec2::ZERO));

    for bad in [Vec2::splat(f32::NAN), Vec2::new(f32::INFINITY, 4.)] {
        assert!(!boxes.allows(here, bad));
        assert!(!boxes.allows(bad, here));
    }
    for centre in [[f32::NAN, 0., 4.], [4., f32::INFINITY, 4.]] {
        assert!(boxes.overlaps_ball(centre, RADIUS));
    }
    for radius in [0., -RADIUS, f32::NAN, f32::INFINITY] {
        assert!(boxes.overlaps_ball([4., 0., 4.], radius), "radius {radius}");
    }

    assert!(!boxes.update(Vec2::splat(f32::NAN), Vec2::ZERO));
    assert!(!boxes.update(here, Vec2::splat(f32::INFINITY)));
    assert!(!boxes.update(Vec2::new(1.0e20, 0.), Vec2::ZERO));
}

#[test]
fn policy_origin_offsets_the_grid() {
    let offset = SectorPolicy {
        origin: Vec2::new(3., -5.),
        ..policy()
    };
    let rows = [cube(7., -1.), cube(15., -1.)];
    let mut boxes = SectorBoxes::new(rows, offset).expect("valid sector boxes");
    let here = Vec2::new(7., -1.);

    assert!(boxes.update(here, Vec2::ZERO));
    assert_eq!(boxes.resident_boxes(), 1);
    assert!(boxes.allows(here, Vec2::new(10.5, 2.5)));
    assert!(!boxes.allows(here, Vec2::new(10.9, -1.)));
    assert!(!boxes.allows(here, Vec2::new(7., 2.9)));
    assert!(hits(&boxes, 7., -1.));
    assert!(!hits(&boxes, 10.5, 2.5));
}

#[test]
fn deferred_page_needs_a_verified_event_and_commit_at_a_tick() {
    let mut boxes = world(&[cube(7.9, 4.), cube(67., 4.)]);
    let start = Vec2::new(4., 4.);
    let edge = Vec2::new(8., 4.);
    let far = Vec2::new(67., 4.);
    let mut late = None;
    assert!(boxes.update_with(start, Vec2::X * 7., |cell, id| {
        if cell.x == 1 {
            late = Some((cell, id));
            false
        } else {
            true
        }
    }));
    assert!(!boxes.allows(start, edge));
    for _ in 0..100 {
        assert!(boxes.update_with(start, Vec2::X * 7., |_, _| panic!("duplicate request")));
    }
    let (cell, id) = late.unwrap();
    boxes.ready(cell, id);
    assert!(!boxes.allows(start, edge));
    assert!(boxes.update(start, Vec2::X * 7.));
    assert!(boxes.allows(start, edge));
    assert!(hits(&boxes, 8., 4.));
    assert_eq!(boxes.resident_boxes(), 1);
    let mut destination = None;
    assert!(!boxes.update_with(far, Vec2::ZERO, |c, g| {
        destination = Some((c, g));
        false
    }));
    assert!(boxes.allows(start, start));
    assert!(!boxes.allows(far, far));
    let (c, g) = destination.unwrap();
    assert!(boxes.update(start, Vec2::ZERO));
    boxes.ready(c, g);
    assert!(boxes.update(start, Vec2::ZERO));
    assert!(!boxes.allows(far, far));
    assert!(boxes.update(far, Vec2::ZERO));
    assert!(hits(&boxes, 67., 4.));
    assert!(!boxes.allows(start, start));
}

#[test]
fn stress_sweep_matches_static_collision_and_survives_a_stale_page() {
    use crate::collision::StaticCollision;
    use std::collections::BTreeSet;

    struct Sweep {
        boxes: SectorBoxes,
        policy: SectorPolicy,
        reference: StaticCollision,
        rows: Vec<Row>,
        position: Vec2,
        generations: BTreeSet<u32>,
        visited: BTreeSet<SectorCell>,
        hold: Option<SectorCell>,
        held: Option<(SectorCell, u32)>,
        admitted: usize,
        stalled: usize,
        blocked: usize,
        clear: usize,
    }

    impl Sweep {
        fn centre(&self, cell: SectorCell) -> Vec2 {
            self.policy.origin
                + Vec2::new(cell.x as f32 + 0.5, cell.z as f32 + 0.5) * self.policy.cell
        }

        fn resident(&self, cell: SectorCell) -> bool {
            let centre = self.centre(cell);
            self.boxes.allows(centre, centre)
        }

        fn tick(&mut self, velocity: Vec2) -> Vec<SectorCell> {
            let here = self.policy.cell_at(self.position).expect("on grid");
            let mut before = BTreeSet::new();
            for dz in -8..=8 {
                for dx in -8..=8 {
                    let cell = SectorCell {
                        x: here.x + dx,
                        z: here.z + dz,
                    };
                    if self.resident(cell) {
                        before.insert(cell);
                    }
                }
            }

            let mut submitted = Vec::new();
            let generations = &mut self.generations;
            let hold = self.hold;
            let held = &mut self.held;
            let admitted = self.boxes.update_with(self.position, velocity, |cell, id| {
                assert!(generations.insert(id), "repeated generation {id}");
                assert!(!before.contains(&cell), "resubmitted resident {cell:?}");
                submitted.push(cell);
                if hold == Some(cell) {
                    assert!(held.is_none(), "repeated delayed submission {cell:?}");
                    *held = Some((cell, id));
                    false
                } else {
                    true
                }
            });
            assert!(admitted, "tick at {:?} was not admitted", self.position);
            assert!(self.boxes.allows(self.position, self.position));
            assert!(self.boxes.resident_boxes() > 0);
            assert!(self.boxes.resident_boxes() < self.rows.len());
            self.admitted += 1;
            self.visited.insert(here);
            self.compare();
            submitted
        }

        fn compare(&mut self) {
            let p = self.position;
            let mut probes = vec![[p.x, 0., p.y], [p.x, 2., p.y]];
            for &(centre, _) in &self.rows {
                let point = Vec2::new(centre[0], centre[2]);
                if p.distance_squared(point) <= 36. && self.boxes.allows(point, point) {
                    probes.push(centre);
                }
            }
            for probe in probes {
                let expected = self.reference.overlaps_ball(probe, RADIUS);
                assert_eq!(
                    self.boxes.overlaps_ball(probe, RADIUS),
                    expected,
                    "probe {probe:?} from {:?}",
                    self.position
                );
                if expected {
                    self.blocked += 1;
                } else {
                    self.clear += 1;
                }
            }
        }

        fn advance(&mut self, step: Vec2) -> bool {
            let next = self.position + step;
            if self.boxes.allows(self.position, next) {
                self.position = next;
                true
            } else {
                self.stalled += 1;
                false
            }
        }

        fn drive(&mut self, velocity: Vec2, step: Vec2, ticks: usize) {
            for _ in 0..ticks {
                self.tick(velocity);
                assert!(
                    self.advance(step),
                    "unexpected stall at {:?} moving {step:?}",
                    self.position
                );
            }
        }
    }

    let policy = SectorPolicy {
        origin: Vec2::ZERO,
        cell: 8.,
        footprint: 0.25,
        speed: 32.,
        latency: 0.5,
        braking: 32.,
        max_cells: 64,
        max_pending: 64,
    };
    let max_speed = policy.speed;

    // Obstacles on the swept line, along the diagonal and at the remote landing.
    let mut rows = Vec::new();
    for i in 0..=21 {
        let x = i as f32 * 8.;
        rows.push(cube(x, 4.));
        if i >= 10 {
            rows.push(cube(x, x - 80.));
        }
    }
    for z in 6..=10 {
        rows.push(cube(164., z as f32 * 8.));
    }
    rows.extend([cube(-156., -156.), cube(-152., -156.), cube(-144., -156.)]);
    rows.push(([80., -1., 6.], [80., 0.25, 0.5]));

    let mut sweep = Sweep {
        boxes: SectorBoxes::new(rows.iter().copied(), policy).expect("valid sector boxes"),
        policy,
        reference: StaticCollision::from_boxes(rows.iter().copied())
            .expect("valid static collision"),
        rows,
        position: Vec2::new(4., 4.),
        generations: BTreeSet::new(),
        visited: BTreeSet::new(),
        hold: None,
        held: None,
        admitted: 0,
        stalled: 0,
        blocked: 0,
        clear: 0,
    };

    let dt = 1. / 16.;
    let forward = Vec2::X * max_speed;
    sweep.drive(forward, forward * dt, 80);
    assert_eq!(sweep.position, Vec2::new(164., 4.));
    assert!(!resident_at(&sweep.boxes, 4., 4.));

    let reverse = -forward;
    sweep.tick(reverse);
    let turnaround = sweep.position;
    assert!(sweep.boxes.allows(turnaround, turnaround - Vec2::X * 24.));
    assert!(!sweep.boxes.allows(turnaround, turnaround + Vec2::X * 24.));
    sweep.drive(reverse, reverse * dt, 40);
    assert_eq!(sweep.position, Vec2::new(84., 4.));

    let diagonal = Vec2::ONE.normalize() * max_speed;
    assert!((diagonal.length() - max_speed).abs() < 1e-4);
    let mut corners = 0;
    for _ in 0..40 {
        sweep.tick(diagonal);
        let p = sweep.position;
        if p.x.rem_euclid(8.) == 0. && p.y.rem_euclid(8.) == 0. {
            corners += 1;
            let corner = policy.cell_at(p).expect("on grid");
            for (dx, dz) in [(-1, -1), (0, -1), (-1, 0), (0, 0)] {
                let cell = SectorCell {
                    x: corner.x + dx,
                    z: corner.z + dz,
                };
                assert!(sweep.resident(cell), "corner {cell:?}");
            }
        }
        assert!(sweep.advance(Vec2::splat(2.)));
    }
    assert_eq!(corners, 10);
    assert_eq!(sweep.position, Vec2::new(164., 84.));

    let walk = -Vec2::Y * 2.;
    sweep.drive(walk, walk * 0.25, 64);
    assert_eq!(sweep.position, Vec2::new(164., 52.));
    assert_eq!(sweep.stalled, 0);

    let origin = sweep.position;
    let destination = Vec2::new(-156., -156.);
    let landing = policy.cell_at(destination).expect("on grid");
    sweep.position = destination;
    assert_eq!(sweep.tick(Vec2::ZERO), vec![landing]);
    assert!(!sweep.boxes.allows(origin, origin));
    assert!(!sweep.boxes.allows(origin, destination));
    let midway = origin.lerp(destination, 0.5);
    assert!(!sweep.boxes.allows(midway, midway));

    let delayed = SectorCell {
        x: landing.x + 1,
        z: landing.z,
    };
    sweep.hold = Some(delayed);
    sweep.tick(forward);
    let (cell, stale) = sweep.held.expect("delayed page was requested");
    assert_eq!(cell, delayed);
    assert!(!sweep.resident(delayed));

    let creep = Vec2::X;
    for _ in 0..3 {
        assert!(sweep.advance(creep));
        assert!(sweep.tick(forward).is_empty());
    }
    assert!(!sweep.advance(creep));
    let waiting = sweep.position;
    assert_eq!(waiting, Vec2::new(-153., -156.));
    assert_eq!(sweep.stalled, 1);
    for i in 0..8 {
        let side = if i % 2 == 0 { 0.05 } else { -0.05 };
        sweep.position = waiting + Vec2::Y * side;
        assert!(sweep.tick(forward).is_empty());
        assert!(!sweep.advance(creep));
        assert_eq!(sweep.position, waiting + Vec2::Y * side);
    }
    sweep.position = waiting;
    assert_eq!(sweep.stalled, 9);

    let turn = Vec2::Y * max_speed;
    let turned = sweep.tick(turn);
    assert!(!turned.contains(&delayed));
    sweep.boxes.ready(delayed, stale);
    sweep.tick(turn);
    assert!(!sweep.resident(delayed));
    assert!(sweep.advance(Vec2::Y * 0.5));
    sweep.tick(turn);
    assert!(!sweep.resident(delayed));

    sweep.held = None;
    assert!(sweep.tick(forward).contains(&delayed));
    let (cell, fresh) = sweep.held.expect("delayed page was requested again");
    assert_eq!(cell, delayed);
    assert!(fresh > stale);
    sweep.boxes.ready(delayed, stale);
    assert!(sweep.tick(forward).is_empty());
    assert!(!sweep.resident(delayed));
    let parked = sweep.position;
    assert!(!sweep.advance(creep));
    assert_eq!(sweep.position, parked);

    sweep.hold = None;
    sweep.boxes.ready(delayed, fresh);
    assert!(!sweep.resident(delayed));
    assert!(sweep.tick(forward).is_empty());
    assert!(sweep.resident(delayed));
    assert!(sweep.advance(creep));
    sweep.drive(forward, forward * dt, 8);
    assert!(policy.cell_at(sweep.position).expect("on grid").x > delayed.x);

    assert!(sweep.visited.len() >= 30, "visited {}", sweep.visited.len());
    assert!(sweep.admitted > 240);
    assert!(sweep.blocked > 0 && sweep.clear > 0);
}

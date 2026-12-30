#![cfg(feature = "physics")]

use engine_physics::{Body, BodyInput, BodyKind, DynamicBodyState, Mass, Physics};
use glam::{Quat, Vec3};
use mauri_vehicle::{Car, Config, Controls};

fn world(config: Config, slope: f32) -> Physics {
    let mut world = Physics::new([0., -config.gravity, 0.]);
    let q = Quat::from_rotation_z(slope);
    for (id, kind, height, scale, layer) in [
        ("support", BodyKind::Fixed, -0.5, [20., 1., 60.], 1),
        (
            "body",
            BodyKind::Dynamic,
            config.static_distance,
            [1.6, 0.55, 3.5],
            2,
        ),
    ] {
        world
            .add(BodyInput {
                id,
                body: &Body {
                    kind,
                    collision_layers: layer,
                    collision_mask: u32::MAX,
                    character: None,
                    colliders: None,
                    sensor: false,
                    restitution: 0.,
                    friction: 0.4,
                    velocity: [0.; 3],
                    lock_rotation: false,
                    ccd: true,
                },
                position: (q * glam::Vec3::Y * height).into(),
                rotation: q.to_array(),
                scale,
                sphere: false,
            })
            .unwrap();
    }
    world
        .set_mass("body", Mass::Kilograms(config.mass))
        .unwrap();
    world
}

#[test]
fn slope_contacts_apply_normal_impulses_without_advancing_time() {
    let mut car = Car::default();
    let mut world = world(*car.config(), 0.25);
    let before = world.dynamic_body_state("body").unwrap();
    let mut seen = [false; 4];
    let wheels = car
        .apply_on_static_ground(&mut world, "body", 1, Controls::default(), |i, p| {
            seen[i] = true;
            assert!((p.y - p.x * 0.25_f32.tan()).abs() < 1e-4);
            1.
        })
        .unwrap();
    assert_eq!(seen, [true; 4]);
    for w in wheels {
        assert!(w.load > 0.);
        assert!((w.force.x / w.load + 0.25_f32.sin()).abs() < 1e-4);
    }
    let after = world.dynamic_body_state("body").unwrap();
    assert_eq!(after.position, before.position);
    assert!(after.linear_velocity[0] < 0.);
    assert!(after.linear_velocity[1] > 0.);
}

#[test]
fn missing_chassis_and_no_support_are_distinct() {
    let mut car = Car::default();
    let mut world = world(*car.config(), 0.);
    assert!(car
        .apply_on_static_ground(&mut world, "missing", 1, Controls::default(), |_, _| 1.)
        .is_err());
    let wheels = car
        .apply_on_static_ground(&mut world, "body", 2, Controls::default(), |_, _| {
            panic!("self hit")
        })
        .unwrap();
    assert!(wheels.iter().all(|w| w.load == 0.));
    assert_eq!(world.velocity("body").unwrap(), [0.; 3]);
}

#[test]
fn drive_presets_accelerate_and_brake_at_rest_on_fixed_ground() {
    for config in [Config::default(), Config::front_drive()] {
        let mut car = Car::new(config).unwrap();
        let mut world = world(config, 0.);
        let mut events = vec![];
        for tick in 0..180 {
            let controls = if tick < 60 {
                Controls {
                    throttle: 1.,
                    ..Default::default()
                }
            } else {
                Controls {
                    brake: 1.,
                    ..Default::default()
                }
            };
            car.apply_on_static_ground(&mut world, "body", 1, controls, |_, _| 1.)
                .unwrap();
            world.step(&mut events);
            if tick == 59 {
                assert!(world.velocity("body").unwrap()[2] < -3.);
            }
        }
        assert!(world.velocity("body").unwrap()[2].abs() < 0.001);
    }
}

fn launch_once(config: Config) -> (DynamicBodyState, [Vec3; 4]) {
    let mut car = Car::new(config).unwrap();
    let mut world = world(config, 0.);
    let mut hits = [Vec3::ZERO; 4];
    car.apply_on_static_ground(
        &mut world,
        "body",
        1,
        Controls {
            throttle: 1.,
            ..Default::default()
        },
        |i, p| {
            hits[i] = p;
            1.
        },
    )
    .unwrap();
    (world.dynamic_body_state("body").unwrap(), hits)
}

fn spin(state: DynamicBodyState) -> f32 {
    Vec3::from(state.angular_velocity).length()
}

#[test]
fn force_height_reduces_angular_response_with_the_same_linear_impulse() {
    let (low, hits) = launch_once(Config::default());
    let (raised, raised_hits) = launch_once(Config {
        force_height: 0.25,
        ..Config::default()
    });
    assert_eq!(hits, raised_hits);
    for hit in hits {
        assert!(hit.y.abs() < 1e-4);
    }
    for i in 0..3 {
        assert!((low.linear_velocity[i] - raised.linear_velocity[i]).abs() < 1e-5);
    }
    assert!(spin(low) > 0.05);
    assert!(spin(raised) < spin(low));
}

#[test]
fn force_height_is_capped_at_chassis_clearance() {
    let config = Config::default();
    let mut car = Car::new(config).unwrap();
    let mut world = world(config, 0.);
    let pos = Vec3::from(world.dynamic_body_state("body").unwrap().position);
    let mut clearance = f32::INFINITY;
    car.apply_on_static_ground(
        &mut world,
        "body",
        1,
        Controls {
            throttle: 1.,
            ..Default::default()
        },
        |_, p| {
            clearance = clearance.min((pos - p).dot(Vec3::Y));
            1.
        },
    )
    .unwrap();
    assert!(clearance > 0.2);

    let (ground, _) = launch_once(config);
    let (at_cap, _) = launch_once(Config {
        force_height: clearance,
        ..config
    });
    let (over_cap, over_hits) = launch_once(Config {
        force_height: clearance + 8.,
        ..config
    });
    for hit in over_hits {
        assert!(hit.y.abs() < 1e-4);
    }
    for i in 0..3 {
        assert!((at_cap.linear_velocity[i] - over_cap.linear_velocity[i]).abs() < 1e-5);
        assert!((at_cap.angular_velocity[i] - over_cap.angular_velocity[i]).abs() < 1e-5);
        assert!((ground.linear_velocity[i] - over_cap.linear_velocity[i]).abs() < 1e-5);
    }
    assert!(spin(over_cap) < spin(ground));
}

#[test]
fn invalid_force_height_is_rejected() {
    for force_height in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.1] {
        assert!(Car::new(Config {
            force_height,
            ..Config::default()
        })
        .is_err());
    }
    assert!(Car::new(Config {
        force_height: 0.2,
        ..Config::default()
    })
    .is_ok());
}

fn bits(state: DynamicBodyState) -> Vec<u32> {
    state
        .position
        .into_iter()
        .chain(state.rotation)
        .chain(state.linear_velocity)
        .chain(state.angular_velocity)
        .map(f32::to_bits)
        .collect()
}

#[test]
fn static_ground_replay_preserves_order_impulses_and_complete_trajectory() {
    let mut car = Car::default();
    let mut baseline = world(*car.config(), 0.12);
    let mut record = baseline.checkpoint().into_physics();
    let mut replay = baseline.checkpoint().into_physics();
    let mut recorder = car;
    let mut reader = car;
    let mut events = Vec::new();
    for tick in 0..60 {
        let controls = Controls {
            throttle: 0.7,
            steer: if tick < 20 { 0.2 } else { -0.1 },
            ..Default::default()
        };
        let mut trace = Vec::new();
        let expected = car
            .apply_on_static_ground(&mut baseline, "body", 1, controls, |i, p| {
                trace.push((i, p.to_array().map(f32::to_bits)));
                if i == 0 {
                    0.95
                } else {
                    1.0
                }
            })
            .unwrap();
        let mut cache = mauri_vehicle::GroundReplay::default();
        for (branch, solver) in [(&mut recorder, &mut record), (&mut reader, &mut replay)] {
            let mut calls = Vec::new();
            let wheels = branch
                .apply_on_static_ground_cached(
                    solver,
                    "body",
                    1,
                    controls,
                    |i, p| {
                        calls.push((i, p.to_array().map(f32::to_bits)));
                        if i == 0 {
                            0.95
                        } else {
                            1.0
                        }
                    },
                    &mut cache,
                )
                .unwrap();
            assert_eq!(calls, trace);
            assert_eq!(expected, wheels);
            assert_eq!(car, *branch);
            assert_eq!(
                bits(baseline.dynamic_body_state("body").unwrap()),
                bits(solver.dynamic_body_state("body").unwrap())
            );
            solver.step(&mut events);
        }
        assert_eq!((cache.ray_hits, cache.force_hits), (1, 1));
        baseline.step(&mut events);
        assert_eq!(
            bits(baseline.dynamic_body_state("body").unwrap()),
            bits(replay.dynamic_body_state("body").unwrap())
        );
    }
}

#[test]
fn ground_cache_respects_signed_zero_grip_trajectory_and_fixed_geometry_identity() {
    let base = world(Config::default(), 0.);
    let mut cache = mauri_vehicle::GroundReplay::default();
    let mut solve = |mut w: Physics, throttle: f32, grip: f32, mask: u32| {
        Car::default()
            .apply_on_static_ground_cached(
                &mut w,
                "body",
                mask,
                Controls {
                    throttle,
                    ..Default::default()
                },
                |_, _| grip,
                &mut cache,
            )
            .unwrap();
        (cache.ray_hits, cache.force_hits)
    };
    let fork = || base.checkpoint().into_physics();
    assert_eq!(solve(fork(), 0., 1., 1), (0, 0));
    assert_eq!(solve(fork(), -0., 1., 1), (1, 0));
    assert_eq!(solve(fork(), -0., 0.6, 1), (2, 0));
    let mut faster = fork();
    faster.set_velocity("body", [0., 0., 1.]);
    assert_eq!(solve(faster, -0., 0.6, 1), (3, 0));
    let mut moved = fork();
    moved.move_to("body", [0.1, 0.56, 0.]);
    assert_eq!(solve(moved, -0., 0.6, 1), (3, 0));
    assert_eq!(solve(fork(), 0., 1., 1), (3, 0));
    let mut other = fork();
    other.move_to("support", [0., -2., 0.]);
    assert_eq!(solve(other, 0., 1., 1), (3, 0));
    assert_eq!(solve(world(Config::default(), 0.), 0., 1., 1), (3, 0));
    assert_eq!(solve(fork(), 0., 1., 3), (3, 0));
    assert_eq!(solve(fork(), 0., 1., 3), (3, 0));
    for kind in [BodyKind::Dynamic, BodyKind::Kinematic, BodyKind::Fixed] {
        let mut changed = fork();
        changed
            .add(BodyInput {
                id: "second",
                body: &Body {
                    kind,
                    collision_layers: 1,
                    collision_mask: u32::MAX,
                    character: None,
                    colliders: None,
                    sensor: false,
                    restitution: 0.,
                    friction: 0.4,
                    velocity: [0.; 3],
                    lock_rotation: false,
                    ccd: false,
                },
                position: [0., -0.5, 0.],
                rotation: Quat::IDENTITY.to_array(),
                scale: [20., 1., 60.],
                sphere: false,
            })
            .unwrap();
        assert_eq!(
            solve(changed.checkpoint().into_physics(), 0., 1., 1),
            (3, 0)
        );
        assert_eq!(solve(changed, 0., 1., 1), (3, 0));
    }
}

#[test]
#[ignore = "timing probe, run in release with --ignored --nocapture"]
fn ground_replay_cpu_probe() {
    use std::{hint::black_box, time::Instant};
    for mode in ["direct", "cold", "warm", "warm", "cold", "direct"] {
        let mut w = world(Config::default(), 0.05);
        let state = w.dynamic_body_state("body").unwrap();
        let mut cache = mauri_vehicle::GroundReplay::default();
        let start = Instant::now();
        for _ in 0..30000 {
            w.restore_dynamic_body("body", state).unwrap();
            let mut car = Car::default();
            if mode == "cold" {
                cache.clear();
            }
            let wheels = if mode != "direct" {
                car.apply_on_static_ground_cached(
                    &mut w,
                    "body",
                    1,
                    Controls::default(),
                    |_, _| 1.,
                    &mut cache,
                )
            } else {
                car.apply_on_static_ground(&mut w, "body", 1, Controls::default(), |_, _| 1.)
            };
            black_box(wheels.unwrap());
        }
        eprintln!(
            "mode={mode} hits={} elapsed={:?}",
            cache.force_hits,
            start.elapsed()
        );
    }
}

#[test]
fn cached_misses_survive_unrelated_motion_but_never_new_support() {
    let mut base = world(Config::default(), 0.);
    base.move_to("support", [0., -3., 0.]);
    let mut cache = mauri_vehicle::GroundReplay::default();
    let mut fork = base.checkpoint().into_physics();
    for w in [&mut base, &mut fork] {
        // Restore the same pose on a dynamic layer, excluded from the ground mask.
        let pose = w.dynamic_body_state("body").unwrap();
        w.restore_dynamic_body("body", pose).unwrap();
        let wheels = Car::default()
            .apply_on_static_ground_cached(
                w,
                "body",
                1,
                Controls::default(),
                |_, _| panic!("expected no grip samples"),
                &mut cache,
            )
            .unwrap();
        assert!(wheels.iter().all(|wheel| wheel.load == 0.));
    }
    assert_eq!((cache.ray_hits, cache.force_hits), (1, 1));
    fork.move_to("support", [0., -0.5, 0.]);
    let wheels = Car::default()
        .apply_on_static_ground_cached(
            &mut fork,
            "body",
            1,
            Controls::default(),
            |_, _| 1.,
            &mut cache,
        )
        .unwrap();
    assert!(wheels.iter().all(|wheel| wheel.load > 0.));
    assert_eq!((cache.ray_hits, cache.force_hits), (1, 1));
    fork.remove("support");
    let wheels = Car::default()
        .apply_on_static_ground_cached(
            &mut fork,
            "body",
            1,
            Controls::default(),
            |_, _| panic!("removed support"),
            &mut cache,
        )
        .unwrap();
    assert!(wheels.iter().all(|wheel| wheel.load == 0.));
    assert_eq!((cache.ray_hits, cache.force_hits), (1, 1));
}

#[test]
fn parallel_ground_probes_match_individual_rays_after_scene_changes() {
    use engine_physics::RayFilter;
    let mut world = world(Config::default(), 0.1);
    let filter = RayFilter {
        exclude: Some("body"),
        ..Default::default()
    };
    let origins = [
        [0., 2., 0.],
        [1., 2., 1.],
        [30., 2., 1.],
        [f32::NAN, 2., 0.],
    ];
    for height in [-0.5, -10., -1.] {
        world.move_to("support", [0., height, 0.]);
        for direction in [[0., -3., 0.], [0.01, -1., 0.], [0.; 3]] {
            let batch = world.parallel_rays(origins, direction, 4., filter);
            let scalar = origins.map(|origin| {
                world
                    .raycast_with_normal(origin, direction, 4., filter)
                    .map(|(_, distance, normal)| (distance, normal))
            });
            assert_eq!(batch, scalar);
        }
    }
}

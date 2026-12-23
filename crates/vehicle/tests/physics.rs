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

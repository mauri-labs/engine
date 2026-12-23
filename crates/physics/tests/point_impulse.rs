#![cfg(feature = "simulation")]
use engine_physics::*;

fn body(kind: BodyKind, layers: u32, mask: u32) -> Body {
    Body {
        kind,
        collision_layers: layers,
        collision_mask: mask,
        character: None,
        colliders: None,
        sensor: false,
        restitution: 0.,
        friction: 0.5,
        velocity: [0.; 3],
        lock_rotation: false,
        ccd: true,
    }
}

fn spawn(
    world: &mut Physics,
    id: &str,
    kind: BodyKind,
    position: V3,
    rotation: [f32; 4],
    scale: V3,
    layers: u32,
    mask: u32,
) {
    world
        .add(BodyInput {
            id,
            body: &body(kind, layers, mask),
            position,
            rotation,
            scale,
            sphere: false,
        })
        .unwrap();
}

#[test]
fn offset_impulse_spins_while_central_impulse_does_not() {
    let mut world = Physics::new([0.; 3]);
    spawn(
        &mut world,
        "crate",
        BodyKind::Dynamic,
        [0.; 3],
        [0., 0., 0., 1.],
        [1.; 3],
        u32::MAX,
        u32::MAX,
    );
    world.set_mass("crate", Mass::Kilograms(2.)).unwrap();

    world
        .impulse_at_point("crate", [4., 0., 0.], [0.; 3])
        .unwrap();
    let central = world.dynamic_body_state("crate").unwrap();
    assert!(
        (central.linear_velocity[0] - 2.).abs() < 0.01,
        "{central:?}"
    );
    assert!(
        glam::Vec3::from(central.angular_velocity).length() < 0.01,
        "{central:?}"
    );

    world
        .restore_dynamic_body(
            "crate",
            DynamicBodyState {
                position: [0.; 3],
                rotation: [0., 0., 0., 1.],
                linear_velocity: [0.; 3],
                angular_velocity: [0.; 3],
            },
        )
        .unwrap();
    world
        .impulse_at_point("crate", [4., 0., 0.], [0., 0.4, 0.])
        .unwrap();
    let offset = world.dynamic_body_state("crate").unwrap();
    assert!((offset.linear_velocity[0] - 2.).abs() < 0.01, "{offset:?}");
    assert!(
        offset.angular_velocity[2] < -0.5,
        "offset +X impulse above COM should spin about -Z: {offset:?}"
    );
}

#[test]
fn impulse_at_point_rejects_invalid_inputs_without_changing_motion() {
    let mut world = Physics::new([0.; 3]);
    spawn(
        &mut world,
        "crate",
        BodyKind::Dynamic,
        [0.; 3],
        [0., 0., 0., 1.],
        [1.; 3],
        u32::MAX,
        u32::MAX,
    );
    spawn(
        &mut world,
        "wall",
        BodyKind::Fixed,
        [4., 0., 0.],
        [0., 0., 0., 1.],
        [1.; 3],
        u32::MAX,
        u32::MAX,
    );
    let before = world.dynamic_body_state("crate").unwrap();
    assert!(world
        .impulse_at_point("missing", [1., 0., 0.], [0.; 3])
        .is_err());
    assert!(world
        .impulse_at_point("wall", [1., 0., 0.], [4., 0., 0.])
        .is_err());
    assert!(world
        .impulse_at_point("crate", [f32::NAN, 0., 0.], [0.; 3])
        .is_err());
    assert!(world
        .impulse_at_point("crate", [1., 0., 0.], [0., f32::INFINITY, 0.])
        .is_err());
    assert_eq!(world.dynamic_body_state("crate").unwrap(), before);
}

#[test]
fn filtered_ray_returns_world_normal_on_slope() {
    let mut world = Physics::new([0.; 3]);
    let half = std::f32::consts::FRAC_PI_2 / 6.;
    spawn(
        &mut world,
        "slope",
        BodyKind::Fixed,
        [0.; 3],
        [0., 0., half.sin(), half.cos()],
        [8., 0.4, 8.],
        2,
        u32::MAX,
    );
    spawn(
        &mut world,
        "cover",
        BodyKind::Fixed,
        [0., 2., 0.],
        [0., 0., 0., 1.],
        [4., 0.2, 4.],
        1,
        u32::MAX,
    );

    let unfiltered = world
        .raycast_with_normal([0., 5., 0.], [0., -1., 0.], 8., RayFilter::default())
        .expect("cover");
    assert_eq!(unfiltered.0, "cover");
    assert!(unfiltered.2[1] > 0.9, "{unfiltered:?}");

    let filter = RayFilter {
        layers: u32::MAX,
        mask: 2,
        exclude: Some("cover"),
        ..Default::default()
    };
    let hit = world
        .raycast_with_normal([0., 5., 0.], [0., -1., 0.], 8., filter)
        .expect("slope");
    assert_eq!(hit.0, "slope");
    let (_, distance, normal) = hit;
    assert_eq!(
        world.raycast([0., 5., 0.], [0., -1., 0.], 8., filter),
        Some(("slope", distance))
    );
    let expected = [-0.5, 3f32.sqrt() / 2., 0.];
    for i in 0..3 {
        assert!(
            (normal[i] - expected[i]).abs() < 0.05,
            "world normal {:?} expected {:?}",
            normal,
            expected
        );
    }
    assert!(world
        .raycast_with_normal([0., f32::NAN, 0.], [0., -1., 0.], 8., filter)
        .is_none());
}

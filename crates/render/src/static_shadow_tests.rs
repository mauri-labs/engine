use super::*;
use crate::render_to_asset_tests::build_quad_glb;
use crate::view_target::ViewTarget;

fn pixels(r: &mut Renderer, target: &mut ViewTarget, frame: &Frame) -> Vec<u8> {
    target.render(r, frame, 0., None, None).unwrap();
    assert_eq!(target.size(), (64, 48));
    let pitch = 256;
    let buffer = r.device.create_buffer(&BufferDescriptor {
        label: Some("Forward pixel check"),
        size: u64::from(pitch) * 48,
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = r.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        target.texture().as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &buffer,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch),
                rows_per_image: None,
            },
        },
        target.texture().size(),
    );
    r.queue.submit(Some(encoder.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(MapMode::Read, move |res| tx.send(res).unwrap());
    r.device.poll(PollType::Wait).unwrap();
    rx.recv().unwrap().unwrap();
    let bytes = buffer.slice(..).get_mapped_range().to_vec();
    buffer.unmap();
    bytes
}

fn renderer() -> Renderer {
    let instance = Instance::new(&InstanceDescriptor {
        backends: Backends::PRIMARY,
        ..Default::default()
    });
    pollster::block_on(Renderer::new(&instance, None, 64, 48)).unwrap()
}

#[test]
#[ignore = "requires GPU"]
fn gpu_material_specialization_matches_generic() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    let mut frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.,4.]},
        "entities": [{"id":"test","asset":"test","color":[0.8,0.5,0.2,0.7]}]
    }))
    .unwrap();
    for (unlit, mode, variant) in [
        (true, "OPAQUE", 4),
        (true, "BLEND", 6),
        (true, "MASK", 4),
        (false, "OPAQUE", 8),
        (false, "MASK", 0),
        (false, "BLEND", 2),
    ] {
        r.install_glb("test", &build_quad_glb(unlit, mode, false))
            .unwrap();
        assert_eq!(r.models["test"].mats[0].pipeline, variant);
        let optimized = pixels(&mut r, &mut target, &frame);
        assert_ne!(&optimized[..4], &optimized[24 * 256 + 128..24 * 256 + 132]);
        let mat = &mut r.models.get_mut("test").unwrap().mats[0];
        mat.pipeline = mat.mode;
        let baseline = pixels(&mut r, &mut target, &frame);
        let delta = baseline
            .iter()
            .zip(&optimized)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(delta <= 1, "{unlit} {mode}: max channel delta {delta}");
        if mode == "MASK" {
            r.models.get_mut("test").unwrap().mats[0].pipeline = variant;
            frame.entities[0].color[3] = 0.2;
            let masked = pixels(&mut r, &mut target, &frame);
            assert!(masked.chunks_exact(4).all(|p| p == &masked[..4]));
            frame.entities[0].color[3] = 0.7;
        }
    }
}

#[test]
#[ignore = "requires GPU"]
fn gpu_static_shadow_matches_dynamic_and_invalidates() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    let mut frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,2.,5.]},
        "lighting": {"shadows":true, "shadow_bounds":[[-10.,-10.,-10.],[10.,10.,10.]]},
        "entities": [
            {"id":"floor","shape":"box","position":[0.,-0.6,0.],"scale":[6.,0.15,6.]},
            {"id":"wall","shape":"box","position":[-0.8,0.,0.]},
            {"id":"car","shape":"box","position":[0.8,0.,0.]}
        ]
    }))
    .unwrap();
    r.set_static_shadow_entities(["floor".into(), "wall".into()]);
    r.install_glb("mirror", &build_quad_glb(true, "OPAQUE", false))
        .unwrap();
    let initial = pixels(&mut r, &mut target, &frame);
    let atlas = r.shadow.view.clone();
    r.render_to_asset("mirror", 32, 24, &Frame::default(), 0.)
        .unwrap();
    assert!(!r.shadow.enabled);
    assert_eq!(r.shadow.view, atlas);
    assert!(!r.static_shadow.hit);
    frame.entities[2].position[0] = 1.2;
    frame.camera.eye[0] = 0.5;
    let cached = pixels(&mut r, &mut target, &frame);
    assert!(r.static_shadow.hit);
    assert_eq!(r.shadow.view, atlas);
    let hits = r.last_triangles;
    assert!(initial != cached);
    r.set_static_shadow_entities([]);
    let direct = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.static_shadow.bytes(), 0);
    assert_eq!(r.last_triangles, hits + 24);
    assert!(
        cached == direct,
        "moving camera and caster must match a full redraw"
    );
    frame.lighting.shadows = false;
    assert!(
        pixels(&mut r, &mut target, &frame) != direct,
        "fixture must include visible shadows"
    );
    frame.lighting.shadows = true;
    r.set_static_shadow_entities(["floor".into(), "wall".into()]);
    let check = |r: &mut Renderer, t: &mut ViewTarget, f: &Frame| {
        let first = pixels(r, t, f);
        assert!(!r.static_shadow.hit);
        assert!(first == pixels(r, t, f));
        assert!(r.static_shadow.hit);
    };
    check(&mut r, &mut target, &frame);
    frame.entities[1].position[2] = 0.3;
    check(&mut r, &mut target, &frame);
    frame.lighting.direction = [-0.5, 1., 0.5];
    check(&mut r, &mut target, &frame);
    r.set_near_shadow_radius(Some(2.));
    check(&mut r, &mut target, &frame);
    frame.entities[1].visible = false;
    check(&mut r, &mut target, &frame);
    frame.entities[1].visible = true;
    frame.entities[1].asset = Some("mesh".into());
    let mesh = build_quad_glb(false, "OPAQUE", true);
    for _ in 0..2 {
        r.install_glb("mesh", &mesh).unwrap();
        check(&mut r, &mut target, &frame);
    }
    r.install_index_lod("mesh", 1, &[3, 0, 2, 1, 0]).unwrap();
    r.select_index_lod("mesh", 1).unwrap();
    check(&mut r, &mut target, &frame);
    r.select_index_lod("mesh", 0).unwrap();
    check(&mut r, &mut target, &frame);
    r.unload_glb("mesh");
    assert_eq!(r.static_shadow.bytes(), 0);
}

#[test]
#[ignore = "requires GPU"]
fn gpu_shadow_instances_cross_visibility_only_after_tile_culling() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    let mut frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.,5.]},
        "lighting": {"shadows":true, "direction":[1.,0.,0.]},
        "entities": [
            {"id":"visible","shape":"box"},
            {"id":"hidden","shape":"box","position":[8.,0.,0.]}
        ]
    }))
    .unwrap();
    target.render(&mut r, &frame, 0., None, None).unwrap();
    assert_eq!(r.last_instances, 1);
    assert_eq!(r.last_triangles, 36, "visible forward and both casters");
    assert_eq!(r.last_draws, 2, "one forward and one shadow batch");
    frame.entities[1].position[0] = -8.;
    target.render(&mut r, &frame, 0., None, None).unwrap();
    assert_eq!(r.last_draws, 2);
    assert_eq!(
        r.last_triangles, 24,
        "do not pull a culled caster into a surviving batch"
    );
}

#[test]
#[ignore = "requires GPU"]
fn gpu_msaa_opaque_matches_generic() {
    let instance = Instance::new(&InstanceDescriptor {
        backends: Backends::PRIMARY,
        ..Default::default()
    });
    let mut r = pollster::block_on(Renderer::with_samples(&instance, None, 64, 48, 4)).unwrap();
    r.install_glb("opaque", &build_quad_glb(false, "OPAQUE", false))
        .unwrap();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    let frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.,4.]},
        "entities": [{"id":"test","asset":"opaque","color":[0.8,0.5,0.2,0.7]}]
    }))
    .unwrap();
    let specialized = pixels(&mut r, &mut target, &frame);
    let mat = &mut r.models.get_mut("opaque").unwrap().mats[0];
    assert_eq!(mat.pipeline, 8);
    mat.pipeline = mat.mode;
    assert!(specialized == pixels(&mut r, &mut target, &frame));
}

#[test]
#[ignore = "requires GPU"]
fn gpu_opaque_order_moves_only_separated_batches() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    let mesh = build_quad_glb(true, "OPAQUE", false);
    for id in ["red", "blue"] {
        r.install_glb(id, &mesh).unwrap();
    }
    let mut frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.,4.]},
        "entities": [
            {"id":"red","asset":"red","color":[1.,0.,0.,1.]},
            {"id":"blue","asset":"blue","color":[0.,0.,1.,1.]}
        ]
    }))
    .unwrap();
    // Move the first batch behind the other regardless of map allocation order.
    let first =
        usize::from(std::ptr::from_ref(&r.models["red"]) > std::ptr::from_ref(&r.models["blue"]));
    let tied = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.forward_order.swaps, 0);
    frame.entities[first].position[2] = -1.;
    let separated = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.forward_order.swaps, 1);
    assert!(separated == tied);
    frame.entities[first].position[2] = 1.;
    let closer = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.forward_order.swaps, 0);
    assert!(closer != tied);
}

#[test]
#[ignore = "requires GPU"]
fn gpu_static_hint_does_not_reorder_coplanar_instances() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    r.install_glb("panel", &build_quad_glb(true, "OPAQUE", false))
        .unwrap();
    let frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.,4.]},
        "lighting":{"shadows":true},
        "entities": [
            {"id":"red","asset":"panel","color":[1.,0.,0.,1.]},
            {"id":"blue","asset":"panel","color":[0.,0.,1.,1.]}
        ]
    }))
    .unwrap();
    let reference = pixels(&mut r, &mut target, &frame);
    r.set_static_shadow_entities(["red".into()]);
    assert!(pixels(&mut r, &mut target, &frame) == reference);
    assert!(pixels(&mut r, &mut target, &frame) == reference);
}

fn triangle_count(primitive: &crate::asset::Primitive) -> usize {
    primitive.indices.len() / 3
}

fn primitive_aabb(primitive: &crate::asset::Primitive) -> (Vec3, Vec3) {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for vertex in &primitive.vertices {
        let p = Vec3::from(vertex.position);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    (lo, hi)
}

#[test]
fn shadow_proxy_geometry_stays_within_car_triangle_budget() {
    let hull = shape::hull(Vec3::new(0.9, 0.55, 2.1));
    let wheel = shape::cylinder_x(0.32, 0.12, 10);
    let car = shape::car(
        Vec3::new(0.9, 0.55, 2.1),
        0.32,
        0.12,
        [
            Vec3::new(-0.75, -0.35, 1.2),
            Vec3::new(0.75, -0.35, 1.2),
            Vec3::new(-0.75, -0.35, -1.2),
            Vec3::new(0.75, -0.35, -1.2),
        ],
    );
    let hull_tris = triangle_count(&hull);
    let wheel_tris = triangle_count(&wheel);
    let car_tris = triangle_count(&car);
    assert!(hull_tris > 12 && hull_tris <= 120, "hull tris {hull_tris}");
    assert!(wheel_tris > 12 && wheel_tris <= 48, "wheel tris {wheel_tris}");
    assert_eq!(car_tris, hull_tris + 4 * wheel_tris);
    assert!(
        (100..=300).contains(&car_tris) || car_tris < 100,
        "car proxy tris {car_tris}"
    );
    assert!(car_tris <= 300, "car proxy tris {car_tris}");
    let (lo, hi) = primitive_aabb(&hull);
    assert!((hi.x - 0.9).abs() < 1e-5 && (lo.x + 0.9).abs() < 1e-5);
    assert!((hi.y - 0.55).abs() < 1e-5 && (lo.y + 0.55).abs() < 1e-5);
    assert!((hi.z - 2.1).abs() < 1e-5 && (lo.z + 2.1).abs() < 1e-5);
    let boxed = shape::box_half(Vec3::new(0.5, 0.5, 0.5));
    assert_eq!(triangle_count(&boxed), 12);
}

#[test]
fn shadow_proxy_defaults_leave_entity_deserialization_unchanged() {
    let frame: Frame = serde_json::from_value(serde_json::json!({
        "entities": [{"id":"car","shape":"box"}]
    }))
    .unwrap();
    assert_eq!(frame.entities[0].id, "car");
    assert!(frame.entities[0].visible);
}

#[test]
#[ignore = "requires GPU"]
fn gpu_shadow_caster_proxy_keeps_color_and_skips_original_casters() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    let frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,1.4,4.2]},
        "lighting": {"shadows":true, "shadow_bounds":[[-8.,-2.,-8.],[8.,6.,8.]]},
        "entities": [
            {"id":"floor","shape":"box","position":[0.,-0.6,0.],"scale":[6.,0.15,6.]},
            {"id":"body","shape":"sphere","position":[0.,0.2,0.]},
            {"id":"wheel","shape":"sphere","position":[0.7,-0.15,0.4],"scale":[0.28,0.28,0.28]}
        ]
    }))
    .unwrap();
    let detailed = pixels(&mut r, &mut target, &frame);
    let sphere_tris = triangle_count(&shape::sphere()) as u64;
    assert_eq!(r.last_instances, 3);
    assert_eq!(
        r.last_triangles,
        (12 + sphere_tris + sphere_tris) * 2,
        "forward and one shadow tile still use the original meshes by default"
    );
    assert!(r
        .set_shadow_caster_proxy("", Some(ShadowCasterProxy::Box { half_extents: [0.5; 3] }))
        .is_err());
    assert!(r
        .set_shadow_caster_proxy(
            "body",
            Some(ShadowCasterProxy::Hull {
                half_extents: [0., 0.5, 0.5]
            })
        )
        .is_err());
    r.set_shadow_caster_proxy(
        "body",
        Some(ShadowCasterProxy::Hull {
            half_extents: [0.5, 0.5, 0.5],
        }),
    )
    .unwrap();
    r.set_shadow_caster_proxy(
        "wheel",
        Some(ShadowCasterProxy::Wheel {
            radius: 0.14,
            half_width: 0.08,
        }),
    )
    .unwrap();
    let proxied = pixels(&mut r, &mut target, &frame);
    let hull_tris = triangle_count(&shape::hull(Vec3::splat(0.5))) as u64;
    let wheel_tris = triangle_count(&shape::cylinder_x(0.14, 0.08, 10)) as u64;
    assert_eq!(r.last_instances, 3, "colour pass still draws the detailed meshes");
    assert_eq!(
        r.last_triangles,
        12 + sphere_tris + sphere_tris + 12 + hull_tris + wheel_tris,
        "near-less shadow tile must submit proxies instead of original spheres"
    );
    assert_ne!(detailed, proxied, "proxy casters should change the shadow, not skip lighting");
    r.set_near_shadow_radius(Some(3.));
    let _ = pixels(&mut r, &mut target, &frame);
    assert_eq!(
        r.last_triangles,
        12 + sphere_tris + sphere_tris + (12 + hull_tris + wheel_tris) * 2,
        "original spheres stay out of both near and far tiles"
    );
    r.set_shadow_caster_proxy("body", None).unwrap();
    r.set_shadow_caster_proxy("wheel", None).unwrap();
    r.set_near_shadow_radius(None);
    let restored = pixels(&mut r, &mut target, &frame);
    assert_eq!(restored, detailed);
    assert_eq!(r.last_triangles, (12 + sphere_tris + sphere_tris) * 2);
}

#[test]
#[ignore = "requires GPU"]
fn gpu_shadow_caster_proxy_preserves_static_cache_grouping_and_car_budget() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    let mut frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,2.,5.]},
        "lighting": {"shadows":true, "shadow_bounds":[[-10.,-10.,-10.],[10.,10.,10.]]},
        "entities": [
            {"id":"floor","shape":"box","position":[0.,-0.6,0.],"scale":[6.,0.15,6.]},
            {"id":"wall","shape":"box","position":[-0.8,0.,0.]},
            {"id":"car","shape":"sphere","position":[0.8,0.,0.]}
        ]
    }))
    .unwrap();
    r.set_static_shadow_entities(["floor".into(), "wall".into()]);
    r.set_shadow_caster_proxy(
        "car",
        Some(ShadowCasterProxy::Car {
            hull: [0.45, 0.28, 0.7],
            wheel_radius: 0.16,
            wheel_half_width: 0.07,
            hubs: [
                [-0.32, -0.18, 0.38],
                [0.32, -0.18, 0.38],
                [-0.32, -0.18, -0.38],
                [0.32, -0.18, -0.38],
            ],
        }),
    )
    .unwrap();
    let first = pixels(&mut r, &mut target, &frame);
    assert!(!r.static_shadow.hit);
    frame.entities[2].position[0] = 1.1;
    frame.camera.eye[0] = 0.4;
    let cached = pixels(&mut r, &mut target, &frame);
    assert!(r.static_shadow.hit, "static floor and wall still reuse far depth");
    let car_tris = triangle_count(&shape::car(
        Vec3::new(0.45, 0.28, 0.7),
        0.16,
        0.07,
        [
            Vec3::new(-0.32, -0.18, 0.38),
            Vec3::new(0.32, -0.18, 0.38),
            Vec3::new(-0.32, -0.18, -0.38),
            Vec3::new(0.32, -0.18, -0.38),
        ],
    )) as u64;
    assert!(car_tris <= 300);
    let sphere_tris = triangle_count(&shape::sphere()) as u64;
    assert_eq!(r.last_instances, 3);
    assert_eq!(
        r.last_triangles,
        12 + 12 + sphere_tris + car_tris,
        "cached static boxes skip the far redraw; the moving car uses the proxy"
    );
    r.set_static_shadow_entities([]);
    let direct = pixels(&mut r, &mut target, &frame);
    assert_eq!(cached, direct);
    r.clear_shadow_caster_proxies();
    let original = pixels(&mut r, &mut target, &frame);
    assert_ne!(original, first);
    assert_eq!(r.last_triangles, (12 + 12 + sphere_tris) * 2);
}

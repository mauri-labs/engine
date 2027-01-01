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

#[test]
fn shadow_caster_disabled_validates_without_geometry() {
    assert!(ShadowCasterProxy::Disabled.validate().is_ok());
    assert_eq!(
        ShadowCasterProxy::Disabled.cache_key(),
        ShadowProxyKey::Disabled
    );
}

fn display_target(r: &Renderer, width: u32, height: u32) -> TextureView {
    r.device
        .create_texture(&TextureDescriptor {
            label: Some("Composited display"),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: r.format(),
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

#[test]
#[ignore = "requires GPU"]
fn gpu_runtime_scene_samples_switch_repeatedly() {
    let mut r = renderer();
    assert_eq!(r.samples, 1);
    assert_eq!(r.set_scene_samples(1), 1);
    assert_eq!(r.set_scene_samples(2), 1);
    r.install_glb("quad", &build_quad_glb(false, "OPAQUE", false))
        .unwrap();
    r.install_glb("mirror", &build_quad_glb(true, "OPAQUE", false))
        .unwrap();
    let frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.,4.]},
        "entities": [{"id":"test","asset":"quad","color":[0.8,0.5,0.2,0.7]}]
    }))
    .unwrap();
    let empty: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.,4.]},
        "entities": []
    }))
    .unwrap();
    let mut seen = [None, None];
    for requested in [1, 4, 1, 4, 1, 4] {
        let effective = r.set_scene_samples(requested);
        assert!(effective == 1 || effective == 4);
        if requested == 1 {
            assert_eq!(effective, 1);
        }
        assert_eq!(r.set_scene_samples(requested), effective);
        assert_eq!(r.samples, effective);
        assert_eq!(r.stats()["samples"], effective);
        let mut target = ViewTarget::create(&r, 64, 48).unwrap();
        assert_eq!(target.samples(), effective);
        let px = pixels(&mut r, &mut target, &frame);
        assert_ne!(&px[..4], &px[24 * 256 + 128..24 * 256 + 132]);
        let slot = usize::from(effective == 4);
        if let Some(prev) = seen[slot].as_ref() {
            assert_eq!(prev, &px);
        } else {
            seen[slot] = Some(px);
        }
        r.render_to_asset("mirror", 32, 24, &empty, 0.).unwrap();
        assert_eq!(r.view_targets["mirror"].target.samples(), effective);
        let display = display_target(&r, 80, 60);
        r.draw_composited(&display, [80, 60], &frame, 0., |_| Ok(()))
            .unwrap();
        r.set_edge_smoothing(true);
        r.draw_composited(&display, [80, 60], &frame, 0., |_| Ok(()))
            .unwrap();
        r.set_edge_smoothing(false);
    }
}

#[test]
#[ignore = "requires GPU"]
fn gpu_shadow_caster_disabled_skips_casting_only() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    let frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,1.4,4.2]},
        "lighting": {"shadows":true, "shadow_bounds":[[-8.,-2.,-8.],[8.,6.,8.]]},
        "entities": [
            {"id":"floor","shape":"box","position":[0.,-0.6,0.],"scale":[6.,0.15,6.]},
            {"id":"body","shape":"sphere","position":[0.,0.2,0.]}
        ]
    }))
    .unwrap();
    let detailed = pixels(&mut r, &mut target, &frame);
    let sphere_tris = triangle_count(&shape::sphere()) as u64;
    assert_eq!(r.last_instances, 2);
    assert_eq!(r.last_triangles, (12 + sphere_tris) * 2);
    r.set_static_shadow_entities(["floor".into(), "body".into()]);
    let _ = pixels(&mut r, &mut target, &frame);
    assert!(!r.static_shadow.hit);
    let cached = pixels(&mut r, &mut target, &frame);
    assert!(r.static_shadow.hit);
    r.set_shadow_caster_proxy("body", Some(ShadowCasterProxy::Disabled))
        .unwrap();
    assert!(r.shadow_proxy_models.is_empty());
    let hidden = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_instances, 2, "forward still draws the original mesh");
    assert_eq!(
        r.last_triangles,
        12 + sphere_tris + 12,
        "disabled caster stays out of the shadow tile"
    );
    assert_ne!(detailed, hidden, "removing the body shadow must change the floor");
    assert_ne!(cached, hidden);
    assert!(!r.static_shadow.hit, "static cache must drop the disabled caster");
    r.set_shadow_caster_proxy("body", None).unwrap();
    r.set_shadow_caster_proxy("floor", Some(ShadowCasterProxy::Disabled))
        .unwrap();
    assert!(r.shadow_proxy_models.is_empty());
    let receiver = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_instances, 2, "disabled receiver still draws in colour");
    assert_eq!(
        r.last_triangles,
        12 + sphere_tris + sphere_tris,
        "disabled floor still receives the body shadow"
    );
    assert_ne!(receiver, hidden, "floor must keep receiving after casting is disabled");
    r.set_shadow_caster_proxy("floor", None).unwrap();
    r.set_static_shadow_entities([]);
    let restored = pixels(&mut r, &mut target, &frame);
    assert_eq!(restored, detailed);
    assert_eq!(r.last_triangles, (12 + sphere_tris) * 2);
}

fn push_aligned(bin: &mut Vec<u8>, bytes: &[u8]) -> (usize, usize) {
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let offset = bin.len();
    bin.extend_from_slice(bytes);
    (offset, bytes.len())
}

fn pack_glb(root: serde_json::Value, mut bin: Vec<u8>) -> Vec<u8> {
    let mut json_bytes = serde_json::to_vec(&root).unwrap();
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total_len);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    glb.extend_from_slice(&bin);
    glb
}

fn flag_material(receiver_only: bool) -> serde_json::Value {
    let mut mat = serde_json::json!({
        "pbrMetallicRoughness": { "baseColorFactor": [1.0, 1.0, 1.0, 1.0] }
    });
    if receiver_only {
        mat["extras"] = serde_json::json!({ "shadowReceiverOnly": true });
    }
    mat
}

/// Two adjacent triangles sharing one mesh. `flags` selects shadowReceiverOnly per primitive.
fn mixed_mesh_glb(flags: [bool; 2]) -> Vec<u8> {
    let mut bin = Vec::new();
    let left: [[f32; 3]; 3] = [[-1., 0., 0.], [0., 0., 0.], [-0.5, 1., 0.]];
    let right: [[f32; 3]; 3] = [[0., 0., 0.], [1., 0., 0.], [0.5, 1., 0.]];
    let normals: [[f32; 3]; 3] = [[0., 0., 1.]; 3];
    let (l_off, l_len) = push_aligned(&mut bin, bytemuck::cast_slice(&left));
    let (r_off, r_len) = push_aligned(&mut bin, bytemuck::cast_slice(&right));
    let (n_off, n_len) = push_aligned(&mut bin, bytemuck::cast_slice(&normals));
    pack_glb(
        serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "mesh": 0 }],
            "meshes": [{
                "primitives": [
                    { "attributes": { "POSITION": 0, "NORMAL": 2 }, "material": 0 },
                    { "attributes": { "POSITION": 1, "NORMAL": 2 }, "material": 1 }
                ]
            }],
            "materials": [flag_material(flags[0]), flag_material(flags[1])],
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": l_off, "byteLength": l_len },
                { "buffer": 0, "byteOffset": r_off, "byteLength": r_len },
                { "buffer": 0, "byteOffset": n_off, "byteLength": n_len }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-1.0, 0.0, 0.0], "max": [0.0, 1.0, 0.0] },
                { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0] },
                { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC3" }
            ]
        }),
        bin,
    )
}

fn triangle_glb(receiver_only: bool, floor: bool) -> Vec<u8> {
    let mut bin = Vec::new();
    let (positions, normals, min, max): ([[f32; 3]; 3], [[f32; 3]; 3], [f32; 3], [f32; 3]) = if floor {
        (
            [[-3., 0., -3.], [0., 0., 3.], [3., 0., -3.]],
            [[0., 1., 0.]; 3],
            [-3., 0., -3.],
            [3., 0., 3.],
        )
    } else {
        (
            [[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.]],
            [[0., 0., 1.]; 3],
            [-1., -1., 0.],
            [1., 1., 0.],
        )
    };
    let (p_off, p_len) = push_aligned(&mut bin, bytemuck::cast_slice(&positions));
    let (n_off, n_len) = push_aligned(&mut bin, bytemuck::cast_slice(&normals));
    pack_glb(
        serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "mesh": 0 }],
            "meshes": [{
                "primitives": [{ "attributes": { "POSITION": 0, "NORMAL": 1 }, "material": 0 }]
            }],
            "materials": [flag_material(receiver_only)],
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": p_off, "byteLength": p_len },
                { "buffer": 0, "byteOffset": n_off, "byteLength": n_len }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": min, "max": max },
                { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3" }
            ]
        }),
        bin,
    )
}

fn pack_page_triangles(prims: &[([([f32; 3], [f32; 3]); 3], [u32; 3])]) -> Vec<u8> {
    fn push_u32(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn push_f32(out: &mut Vec<u8>, v: f32) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    let mut out = Vec::new();
    push_u32(&mut out, 0x3147_504d);
    push_u32(&mut out, prims.len() as u32);
    for (vertices, indices) in prims {
        push_u32(&mut out, vertices.len() as u32);
        push_u32(&mut out, indices.len() as u32);
        for (position, normal) in vertices {
            for x in [
                position[0], position[1], position[2],
                normal[0], normal[1], normal[2],
                0., 0., 1., 1., 1., 1., -1., -1.,
            ] {
                push_f32(&mut out, x);
            }
        }
        for i in indices {
            push_u32(&mut out, *i);
        }
    }
    out
}

fn depth_is_single(mesh: &Mesh) -> bool {
    matches!(mesh.depth, Depth::Single)
}

fn depth_is_batch(mesh: &Mesh) -> bool {
    matches!(mesh.depth, Depth::Batch(_))
}

fn depth_is_member(mesh: &Mesh) -> bool {
    matches!(mesh.depth, Depth::Member)
}

#[test]
#[ignore = "requires GPU"]
fn gpu_shadow_receiver_only_draws_receives_and_skips_casting() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    r.install_glb("floor", &triangle_glb(false, true)).unwrap();
    r.install_glb("floor-recv", &triangle_glb(true, true)).unwrap();
    r.install_glb("plain", &triangle_glb(false, false)).unwrap();
    r.install_glb("receiver", &triangle_glb(true, false)).unwrap();
    assert!(r.models["receiver"].mats[0].shadow_receiver_only);
    assert!(!r.models["plain"].mats[0].shadow_receiver_only);
    assert_eq!(
        r.models["receiver"].mats[0].pipeline,
        r.models["plain"].mats[0].pipeline,
        "receiver-only keeps the same forward pipeline"
    );
    assert!(r.models["receiver"].mats[0].opaque_depth);

    let mut frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,1.6,4.2]},
        "lighting": {"shadows":true, "shadow_bounds":[[-8.,-2.,-8.],[8.,6.,8.]]},
        "entities": [
            {"id":"floor","asset":"floor","position":[0.,-0.6,0.]},
            {"id":"body","asset":"plain","position":[0.,0.3,0.]}
        ]
    }))
    .unwrap();
    let detailed = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_instances, 2);
    assert_eq!(r.last_triangles, 4, "plain floor and body each draw in colour and shadow");

    frame.entities[1].asset = Some("receiver".into());
    let skipped = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_instances, 2, "receiver-only still draws in colour");
    assert_eq!(r.last_triangles, 3, "receiver-only body stays out of the shadow tile");
    assert_ne!(detailed, skipped, "removing the body shadow must change the floor");

    frame.entities[0].asset = Some("floor-recv".into());
    frame.entities[1].asset = Some("plain".into());
    let receiving = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_instances, 2);
    assert_eq!(
        r.last_triangles, 3,
        "receiver-only floor still draws and receives the body shadow"
    );
    assert_ne!(receiving, skipped);
    frame.lighting.shadows = false;
    let unshadowed = pixels(&mut r, &mut target, &frame);
    assert_ne!(receiving, unshadowed, "receiver-only floor must keep receiving shadows");
}

#[test]
#[ignore = "requires GPU"]
fn gpu_shadow_receiver_only_mixed_mesh_skips_batch_and_flagged_casters() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    r.install_glb("plain", &mixed_mesh_glb([false, false])).unwrap();
    r.install_glb("mixed", &mixed_mesh_glb([false, true])).unwrap();
    assert!(depth_is_batch(&r.models["plain"].meshes[0]));
    assert!(depth_is_member(&r.models["plain"].meshes[1]));
    assert!(depth_is_single(&r.models["mixed"].meshes[0]));
    assert!(depth_is_single(&r.models["mixed"].meshes[1]));
    assert_eq!(r.models["mixed"].mats[0].pipeline, r.models["plain"].mats[0].pipeline);
    assert_eq!(r.models["mixed"].mats[1].pipeline, r.models["plain"].mats[1].pipeline);

    let mut frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.6,3.2]},
        "lighting": {"shadows":true},
        "entities": [{"id":"panel","asset":"plain"}]
    }))
    .unwrap();
    let _ = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_instances, 2);
    assert_eq!(r.last_triangles, 4, "two forward and two batched shadow triangles");
    assert_eq!(r.last_draws, 3);

    frame.entities[0].asset = Some("mixed".into());
    let _ = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_instances, 2, "both mixed primitives still draw in colour");
    assert_eq!(
        r.last_triangles, 3,
        "flagged primitive stays out of the unbatched shadow submission"
    );
    assert_eq!(r.last_draws, 3);
}

#[test]
#[ignore = "requires GPU"]
fn gpu_shadow_receiver_only_static_cache_and_streamed_page() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    r.install_glb("floor", &triangle_glb(false, true)).unwrap();
    r.install_glb("wall", &mixed_mesh_glb([false, true])).unwrap();
    r.install_glb("body", &triangle_glb(false, false)).unwrap();
    let mut frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,1.4,4.2]},
        "lighting": {"shadows":true, "shadow_bounds":[[-10.,-10.,-10.],[10.,10.,10.]]},
        "entities": [
            {"id":"floor","asset":"floor","position":[0.,-0.6,0.]},
            {"id":"wall","asset":"wall","position":[-0.8,0.4,0.]},
            {"id":"body","asset":"body","position":[0.8,0.3,0.]}
        ]
    }))
    .unwrap();
    r.set_static_shadow_entities(["floor".into(), "wall".into()]);
    let first = pixels(&mut r, &mut target, &frame);
    assert!(!r.static_shadow.hit);
    frame.entities[2].position[0] = 1.1;
    frame.camera.eye[0] = 0.3;
    let cached = pixels(&mut r, &mut target, &frame);
    assert!(r.static_shadow.hit, "static floor and mixed wall still reuse far depth");
    assert_eq!(
        r.last_triangles,
        1 + 2 + 1 + 1,
        "cached statics skip far redraw; mixed wall only cast its unflagged primitive"
    );
    r.set_static_shadow_entities([]);
    let direct = pixels(&mut r, &mut target, &frame);
    assert_eq!(cached, direct);
    assert_ne!(first, cached);

    r.install_virtual_scene("paged", &mixed_mesh_glb([false, true]), 256, 256, 1, &[])
        .unwrap();
    let page = pack_page_triangles(&[
        (
            [
                ([-1., 0., 0.], [0., 0., 1.]),
                ([0., 0., 0.], [0., 0., 1.]),
                ([-0.5, 1., 0.], [0., 0., 1.]),
            ],
            [0, 1, 2],
        ),
        (
            [
                ([0., 0., 0.], [0., 0., 1.]),
                ([1., 0., 0.], [0., 0., 1.]),
                ([0.5, 1., 0.], [0., 0., 1.]),
            ],
            [0, 1, 2],
        ),
    ]);
    r.install_geometry_page("paged", 0, 2, &page).unwrap();
    assert!(depth_is_single(&r.models["paged"].meshes[0]));
    assert!(depth_is_single(&r.models["paged"].meshes[1]));
    assert!(r.models["paged"].mats[1].shadow_receiver_only);
    frame.entities = serde_json::from_value(serde_json::json!([
        {"id":"panel","asset":"paged"}
    ]))
    .unwrap();
    frame.camera.eye = [0., 0.6, 3.2];
    let _ = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_instances, 2);
    assert_eq!(
        r.last_triangles, 3,
        "streamed mixed page keeps the flagged primitive out of shadow batches"
    );
}

fn specialized_quad_glb(alpha_mode: &str, double_sided: bool, contact: bool, unlit: bool) -> Vec<u8> {
    let mut bin = Vec::new();
    let positions: [[f32; 3]; 3] = [[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.]];
    let normals: [[f32; 3]; 3] = [[0., 0., 1.]; 3];
    let uvs: [[f32; 2]; 3] = [[0., 1.], [1., 1.], [0.5, 0.]];
    let indices: [u16; 3] = [0, 1, 2];
    let (p_off, p_len) = push_aligned(&mut bin, bytemuck::cast_slice(&positions));
    let (n_off, n_len) = push_aligned(&mut bin, bytemuck::cast_slice(&normals));
    let (u_off, u_len) = push_aligned(&mut bin, bytemuck::cast_slice(&uvs));
    let (i_off, i_len) = push_aligned(&mut bin, bytemuck::cast_slice(&indices));
    let mut mat = serde_json::json!({
        "alphaMode": alpha_mode,
        "doubleSided": double_sided,
        "pbrMetallicRoughness": { "baseColorFactor": [1.0, 1.0, 1.0, 1.0] }
    });
    if alpha_mode == "MASK" {
        mat["alphaCutoff"] = serde_json::json!(0.5);
    }
    if contact {
        mat["extras"] = serde_json::json!({ "contactCutout": true });
    }
    if unlit {
        mat["extensions"] = serde_json::json!({ "KHR_materials_unlit": {} });
    }
    let mut root = serde_json::json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{
            "primitives": [{
                "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 },
                "indices": 3,
                "material": 0
            }]
        }],
        "materials": [mat],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": p_off, "byteLength": p_len },
            { "buffer": 0, "byteOffset": n_off, "byteLength": n_len },
            { "buffer": 0, "byteOffset": u_off, "byteLength": u_len },
            { "buffer": 0, "byteOffset": i_off, "byteLength": i_len }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-1.0, -1.0, 0.0], "max": [1.0, 1.0, 0.0] },
            { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC2" },
            { "bufferView": 3, "componentType": 5123, "count": 3, "type": "SCALAR" }
        ]
    });
    if unlit {
        root["extensionsUsed"] = serde_json::json!(["KHR_materials_unlit"]);
    }
    pack_glb(root, bin)
}

#[cfg(feature = "opaque-depth-prefill")]
fn large_opaque_glb(index_count: u32, double_sided: bool, mask: bool) -> Vec<u8> {
    let mut bin = Vec::new();
    let positions: [[f32; 3]; 3] = [[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.]];
    let normals: [[f32; 3]; 3] = [[0., 0., 1.]; 3];
    let uvs: [[f32; 2]; 3] = [[0., 1.], [1., 1.], [0.5, 0.]];
    let mut indices = Vec::with_capacity(index_count as usize);
    while indices.len() < index_count as usize {
        indices.extend_from_slice(&[0u16, 1, 2]);
    }
    indices.truncate(index_count as usize);
    let (p_off, p_len) = push_aligned(&mut bin, bytemuck::cast_slice(&positions));
    let (n_off, n_len) = push_aligned(&mut bin, bytemuck::cast_slice(&normals));
    let (u_off, u_len) = push_aligned(&mut bin, bytemuck::cast_slice(&uvs));
    let (i_off, i_len) = push_aligned(&mut bin, bytemuck::cast_slice(&indices));
    let mut mat = serde_json::json!({
        "alphaMode": if mask { "MASK" } else { "OPAQUE" },
        "doubleSided": double_sided,
        "pbrMetallicRoughness": { "baseColorFactor": [1.0, 1.0, 1.0, 1.0] }
    });
    if mask {
        mat["alphaCutoff"] = serde_json::json!(0.5);
    }
    pack_glb(
        serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "mesh": 0 }],
            "meshes": [{
                "primitives": [{
                    "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 },
                    "indices": 3,
                    "material": 0
                }]
            }],
            "materials": [mat],
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": p_off, "byteLength": p_len },
                { "buffer": 0, "byteOffset": n_off, "byteLength": n_len },
                { "buffer": 0, "byteOffset": u_off, "byteLength": u_len },
                { "buffer": 0, "byteOffset": i_off, "byteLength": i_len }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [-1.0, -1.0, 0.0], "max": [1.0, 1.0, 0.0] },
                { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC2" },
                { "bufferView": 3, "componentType": 5123, "count": index_count, "type": "SCALAR" }
            ]
        }),
        bin,
    )
}

#[test]
fn lit_pipeline_selects_contact_paged_and_generic_fallback() {
    assert_eq!(lit_pipeline(0, false, true, false, false), 8);
    assert_eq!(lit_pipeline(1, false, true, false, false), 9);
    assert_eq!(lit_pipeline(0, false, false, true, false), 10);
    assert_eq!(lit_pipeline(3, false, false, true, false), 13);
    assert_eq!(lit_pipeline(0, false, true, false, true), 14);
    assert_eq!(lit_pipeline(2, false, false, false, true), 16);
    assert_eq!(lit_pipeline(0, false, false, true, true), 0);
    assert_eq!(lit_pipeline(1, true, false, true, false), 5);
    assert_eq!(lit_pipeline(0, false, false, false, false), 0);
}

#[test]
#[cfg(feature = "opaque-depth-prefill")]
fn opaque_prefill_eligibility_requires_rigid_visible_large_opaque() {
    assert_eq!(OPAQUE_PREFILL_PIPELINE, 18);
    assert!(opaque_prefill_candidate(true, 0, 8, 6000));
    assert!(opaque_prefill_candidate(true, 0, 9, 6000));
    assert!(!opaque_prefill_candidate(true, 0, 8, 5999));
    assert!(!opaque_prefill_candidate(true, 1, 8, 6000));
    assert!(!opaque_prefill_candidate(false, 0, 8, 6000));
    assert!(!opaque_prefill_candidate(true, 0, 0, 6000));
    assert!(!opaque_prefill_candidate(true, 0, 10, 6000));
    assert!(!opaque_prefill_candidate(true, 0, 14, 6000));
}

#[test]
#[ignore = "requires GPU"]
fn gpu_contact_and_paged_pipelines_match_generic() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    assert_eq!(r.pipelines.len(), 18);
    let frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.,4.]},
        "entities": [{"id":"test","asset":"test","color":[0.8,0.5,0.2,0.7]}]
    }))
    .unwrap();
    for (contact, paged, mode, double, variant) in [
        (true, false, "OPAQUE", false, 10),
        (true, false, "OPAQUE", true, 11),
        (true, false, "BLEND", false, 12),
        (true, false, "BLEND", true, 13),
        (true, false, "MASK", true, 11),
        (false, true, "OPAQUE", false, 14),
        (false, true, "OPAQUE", true, 15),
        (false, true, "BLEND", false, 16),
        (false, true, "BLEND", true, 17),
        (false, true, "MASK", true, 15),
        (true, true, "OPAQUE", false, 0),
        (false, false, "MASK", false, 0),
        (false, false, "OPAQUE", false, 8),
    ] {
        let glb = specialized_quad_glb(mode, double, contact, false);
        if paged {
            r.install_virtual_scene("test", &glb, 256, 256, 1, &[0])
                .unwrap();
        } else {
            r.install_glb("test", &glb).unwrap();
        }
        assert_eq!(
            r.models["test"].mats[0].pipeline, variant,
            "{contact} {paged} {mode} {double}"
        );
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
        assert!(delta <= 1, "{contact} {paged} {mode}: max channel delta {delta}");
    }
    r.install_glb("test", &specialized_quad_glb("OPAQUE", false, true, true))
        .unwrap();
    assert_eq!(r.models["test"].mats[0].pipeline, 4);
}

#[test]
#[ignore = "requires GPU"]
#[cfg(feature = "opaque-depth-prefill")]
fn gpu_opaque_depth_prefill_pixels_and_eligibility() {
    let mut r = renderer();
    let mut target = ViewTarget::create(&r, 64, 48).unwrap();
    r.install_glb("small", &build_quad_glb(false, "OPAQUE", false))
        .unwrap();
    r.install_glb("large", &large_opaque_glb(6000, false, false))
        .unwrap();
    r.install_glb("wide", &large_opaque_glb(6000, true, false))
        .unwrap();
    r.install_glb("mask", &large_opaque_glb(6000, false, true))
        .unwrap();
    assert_eq!(r.models["large"].meshes[0].n, 6000);
    assert_eq!(r.models["large"].mats[0].pipeline, 8);
    assert_eq!(r.models["wide"].mats[0].pipeline, 9);
    assert_eq!(r.models["mask"].mats[0].pipeline, 0);
    assert!(!r.opaque_depth_prefill, "opaque depth prefill stays off by default");
    assert_eq!(r.pipelines.len(), 18);

    let mut frame: Frame = serde_json::from_value(serde_json::json!({
        "camera": {"eye":[0.,0.,4.]},
        "entities": [{"id":"occluder","asset":"small","color":[0.8,0.5,0.2,1.]}]
    }))
    .unwrap();
    let small = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_prefill_draws, 0);
    assert_eq!(r.last_prefill_triangles, 0);

    frame.entities[0].asset = Some("large".into());
    let disabled = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_prefill_draws, 0);
    assert_eq!(r.last_prefill_triangles, 0);
    assert_eq!(r.pipelines.len(), 18);

    r.set_opaque_depth_prefill(true);
    assert!(r.opaque_depth_prefill);
    assert_eq!(r.pipelines.len(), 20);
    let prefills = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_prefill_draws, 1);
    assert_eq!(r.last_prefill_triangles, 2000);
    assert_eq!(r.stats()["opaqueDepthPrefillDraws"], 1);
    assert!(prefills == disabled, "opt-in prefill must keep exact opaque pixels");
    let mat = &mut r.models.get_mut("large").unwrap().mats[0];
    mat.pipeline = mat.mode;
    let generic = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_prefill_draws, 0, "generic fallback skips opaque prefill");
    assert!(prefills == generic, "prefill must keep exact opaque pixels");

    r.models.get_mut("large").unwrap().mats[0].pipeline = 8;
    frame.entities[0].asset = Some("wide".into());
    let wide = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_prefill_draws, 1);
    r.models.get_mut("wide").unwrap().mats[0].pipeline = 1;
    assert!(wide == pixels(&mut r, &mut target, &frame));

    frame.entities[0].asset = Some("mask".into());
    let _ = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_prefill_draws, 0);

    for i in 0..9 {
        r.install_glb(&format!("big{i}"), &large_opaque_glb(6000 + i * 3, false, false))
            .unwrap();
    }
    frame.entities = (0..9)
        .map(|i| {
            serde_json::json!({
                "id": format!("big{i}"),
                "asset": format!("big{i}"),
                "position": [0., 0., -(i as f32) * 0.01]
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|v| serde_json::from_value(v).unwrap())
        .collect();
    let _ = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_prefill_draws, 8, "prefill stays bounded to eight draws");
    assert!(r.last_prefill_triangles >= 2000 * 8);

    frame.entities = serde_json::from_value(serde_json::json!([
        {"id":"occluder","asset":"large","color":[0.8,0.5,0.2,1.]}
    ]))
    .unwrap();
    r.models.get_mut("large").unwrap().mats[0].pipeline = 8;
    r.set_opaque_depth_prefill(false);
    assert!(!r.opaque_depth_prefill);
    let off = pixels(&mut r, &mut target, &frame);
    assert_eq!(r.last_prefill_draws, 0, "disable skips the prefill scan");
    assert_eq!(r.last_prefill_triangles, 0);
    assert!(off == prefills, "disable must keep exact opaque pixels");

    r.set_opaque_depth_prefill(true);
    assert_eq!(r.pipelines.len(), 20);
    let effective = r.set_scene_samples(4);
    assert_eq!(r.pipelines.len(), 20);
    let mut switched_target = ViewTarget::create(&r, 64, 48).unwrap();
    let switched = pixels(&mut r, &mut switched_target, &frame);
    assert_eq!(r.samples, effective);
    assert_eq!(r.last_prefill_draws, 1);
    r.models.get_mut("large").unwrap().mats[0].pipeline = 0;
    assert!(switched == pixels(&mut r, &mut switched_target, &frame));
    r.models.get_mut("large").unwrap().mats[0].pipeline = 8;
    assert_eq!(r.set_scene_samples(1), 1);
    assert_eq!(r.pipelines.len(), 20);
    let mut restored_target = ViewTarget::create(&r, 64, 48).unwrap();
    let restored = pixels(&mut r, &mut restored_target, &frame);
    assert_eq!(r.last_prefill_draws, 1);
    assert!(restored == prefills);
    let _ = small;
}

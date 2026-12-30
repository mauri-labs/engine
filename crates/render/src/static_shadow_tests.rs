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

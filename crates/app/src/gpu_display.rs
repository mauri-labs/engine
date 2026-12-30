use super::{egui, Frame, Renderer};
use engine_ui::Painter;
use wgpu::*;
const SIZE: [u32; 2] = [128, 96];
fn target(r: &Renderer, [width, height]: [u32; 2]) -> Texture {
    r.device.create_texture(&TextureDescriptor {
        label: None,
        size: Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: r.format(),
        usage: TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::TEXTURE_BINDING
            | TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}
fn pixels(r: &Renderer, tex: &Texture) -> Vec<u8> {
    let buf = r.device.create_buffer(&BufferDescriptor {
        label: None,
        size: (4 * SIZE[0] * SIZE[1]) as u64,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = r.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &buf,
            layout: TexelCopyBufferLayout {
                bytes_per_row: Some(4 * SIZE[0]),
                ..Default::default()
            },
        },
        tex.size(),
    );
    r.queue.submit([enc.finish()]);
    buf.slice(..).map_async(MapMode::Read, |v| v.unwrap());
    r.device.poll(PollType::Wait).unwrap();
    let result = buf.slice(..).get_mapped_range().to_vec();
    result
}

#[test]
fn fused_upscale_and_translucent_hud_match_separate_passes() {
    for samples in [1, 4] {
        let Ok(mut r) = pollster::block_on(Renderer::profiled(
            &Instance::default(),
            None,
            64,
            48,
            samples,
            samples == 4,
        )) else {
            eprintln!("no GPU");
            return;
        };
        let frame: Frame = serde_json::from_str(
            r#"{"entities":[{"shape":"box","scale":[3,2,2],"position":[1,0,0]}]}"#,
        )
        .unwrap();
        let ctx = egui::Context::default();
        let mut painter = Painter::new(&r.device, r.format());
        let actual = target(&r, SIZE);
        let expected = target(&r, SIZE);
        let linear = util::TextureBlitterBuilder::new(&r.device, r.format())
            .sample_type(FilterMode::Linear)
            .build();
        for (i, size) in [[64, 48], [80, 60], SIZE, [64, 48]].into_iter().enumerate() {
            r.resize(size[0], size[1]);
            let src = target(&r, size);
            let out = expected.create_view(&Default::default());
            if size == SIZE {
                r.draw(&out, &frame, 0.).unwrap();
            } else {
                let source = src.create_view(&Default::default());
                r.draw(&source, &frame, 0.).unwrap();
                let mut encoder = r.device.create_command_encoder(&Default::default());
                linear.copy(&r.device, &mut encoder, &source, &out);
                r.queue.submit([encoder.finish()]);
            }
            let hud = || {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(128., 96.),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        ctx.debug_painter().rect_filled(
                            egui::Rect::from_min_max(egui::pos2(5., 17.), egui::pos2(81., 64.)),
                            3.,
                            egui::Color32::from_rgba_unmultiplied(255, 30, 150, 138),
                        );
                    },
                )
            };
            painter
                .paint(&ctx, hud(), &r.device, &r.queue, &out, SIZE)
                .unwrap();
            r.begin_player_frame(i as u32, 0.);
            painter
                .paint_with(
                    &ctx,
                    hud(),
                    &r.device.clone(),
                    &r.queue.clone(),
                    SIZE,
                    |ui| {
                        assert!(!ui.is_empty());
                        r.draw_composited(
                            &actual.create_view(&Default::default()),
                            SIZE,
                            &frame,
                            0.,
                            |pass| ui.draw(pass),
                        )
                    },
                )
                .unwrap();
            let a = pixels(&r, &actual);
            let b = pixels(&r, &expected);
            assert!(
                a.iter().zip(&b).all(|(x, y)| x == y),
                "{} differing channels",
                a.iter().zip(&b).filter(|(x, y)| x != y).count()
            );
        }
        if let Some(report) = r.finish_gpu_report().unwrap() {
            assert_eq!(report["invalid"], 0, "{report}");
            assert_eq!(report["pending"], 0);
            let samples = report["samples"].as_array().unwrap();
            assert_eq!(samples.len(), 4);
            for sample in samples {
                assert_eq!(sample["district"], "main");
                assert!(sample["presentationMs"].is_number());
                assert!(
                    sample["ms"].as_f64().unwrap() + 1e-9 >= sample["sceneMs"].as_f64().unwrap()
                );
            }
        }
    }
}

#[test]
fn in_flight_scene_and_display_samples_do_not_reuse_pending_counters() {
    let Ok(mut r) = pollster::block_on(Renderer::profiled(
        &Instance::default(),
        None,
        64,
        48,
        1,
        true,
    )) else {
        return;
    };
    if !r.gpu_timing_enabled() {
        return;
    }
    let scene = target(&r, [64, 48]).create_view(&Default::default());
    let display = target(&r, SIZE).create_view(&Default::default());
    let frame: Frame = serde_json::from_str(r#"{"entities":[{"shape":"box"}]}"#).unwrap();
    for i in 0..32 {
        r.tag_gpu_frame(i, 0., Some("secondary".into()));
        r.draw(&scene, &frame, 0.).unwrap();
        r.tag_gpu_frame(i, 0., Some("main".into()));
        r.draw_composited(&display, SIZE, &frame, 0., |_| Ok(()))
            .unwrap();
    }
    let report = r.finish_gpu_report().unwrap().unwrap();
    assert_eq!(report["pending"], 0);
    assert_eq!(report["invalid"], 0, "{report}");
    let samples = report["samples"].as_array().unwrap();
    assert_eq!(
        samples.len() as u64 + report["skipped"].as_u64().unwrap(),
        64
    );
    assert!(samples.len() >= 8);
    for sample in samples {
        assert_eq!(
            sample["district"] == "main",
            sample["presentationMs"].is_number()
        );
    }
}

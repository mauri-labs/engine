use engine_render::asset::{Asset, Material};
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::json;
use std::io::Cursor;

const UV0: [[f32; 2]; 3] = [[0.1, 0.2], [0.3, 0.4], [0.5, 0.6]];
const UV1: [[f32; 2]; 3] = [[0.8, 0.9], [0.7, 0.6], [0.5, 0.4]];

fn png_1x1() -> Vec<u8> {
    let img = RgbaImage::from_pixel(1, 1, Rgba([255, 255, 255, 255]));
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    out
}

fn push_aligned(bin: &mut Vec<u8>, bytes: &[u8]) -> (usize, usize) {
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let offset = bin.len();
    bin.extend_from_slice(bytes);
    (offset, bytes.len())
}

fn build_glb(
    uv0: Option<[[f32; 2]; 3]>,
    uv1: Option<[[f32; 2]; 3]>,
    with_texture: bool,
    material: serde_json::Value,
) -> Vec<u8> {
    let mut bin = Vec::new();
    let positions: [[f32; 3]; 3] = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
    let (pos_off, pos_len) = push_aligned(&mut bin, bytemuck::cast_slice(&positions));

    let mut buffer_views = vec![json!({
        "buffer": 0,
        "byteOffset": pos_off,
        "byteLength": pos_len,
    })];
    let mut accessors = vec![json!({
        "bufferView": 0,
        "componentType": 5126,
        "count": 3,
        "type": "VEC3",
        "min": [0.0, 0.0, 0.0],
        "max": [1.0, 1.0, 0.0],
    })];
    let mut attributes = serde_json::Map::new();
    attributes.insert("POSITION".into(), json!(0));

    if let Some(coords) = uv0 {
        let (off, len) = push_aligned(&mut bin, bytemuck::cast_slice(&coords));
        let bv = buffer_views.len();
        buffer_views.push(json!({
            "buffer": 0,
            "byteOffset": off,
            "byteLength": len,
        }));
        let acc = accessors.len();
        accessors.push(json!({
            "bufferView": bv,
            "componentType": 5126,
            "count": 3,
            "type": "VEC2",
        }));
        attributes.insert("TEXCOORD_0".into(), json!(acc));
    }

    if let Some(coords) = uv1 {
        let (off, len) = push_aligned(&mut bin, bytemuck::cast_slice(&coords));
        let bv = buffer_views.len();
        buffer_views.push(json!({
            "buffer": 0,
            "byteOffset": off,
            "byteLength": len,
        }));
        let acc = accessors.len();
        accessors.push(json!({
            "bufferView": bv,
            "componentType": 5126,
            "count": 3,
            "type": "VEC2",
        }));
        attributes.insert("TEXCOORD_1".into(), json!(acc));
    }

    let mut root = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{
            "primitives": [{
                "attributes": attributes,
                "material": 0,
            }]
        }],
        "materials": [material],
    });

    if with_texture {
        let png = png_1x1();
        let (off, len) = push_aligned(&mut bin, &png);
        let bv = buffer_views.len();
        buffer_views.push(json!({
            "buffer": 0,
            "byteOffset": off,
            "byteLength": len,
        }));
        let obj = root.as_object_mut().unwrap();
        obj.insert(
            "images".into(),
            json!([{ "bufferView": bv, "mimeType": "image/png" }]),
        );
        obj.insert("textures".into(), json!([{ "source": 0 }]));
    }

    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let obj = root.as_object_mut().unwrap();
    obj.insert("buffers".into(), json!([{ "byteLength": bin.len() }]));
    obj.insert("bufferViews".into(), json!(buffer_views));
    obj.insert("accessors".into(), json!(accessors));

    let mut json_bytes = serde_json::to_vec(&root).unwrap();
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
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

#[test]
fn default_material_and_uniform_layout() {
    let mat = Material::default();
    assert!(mat.validate().is_ok());
    assert_eq!(mat.color, [1.; 4]);
    assert_eq!(mat.emissive, [0.; 3]);
    assert_eq!(mat.base_uv, 0);
    assert_eq!(mat.mr_uv, 0);
    assert_eq!(mat.normal_uv, 0);
    assert_eq!(mat.normal_scale, 1.);
    assert_eq!(
        mat.uniform_data(),
        [
            [1., 1., 1., 1.],
            [1., 0., 0., -1.],
            [0., 0., 0., 0.],
            [0., 0., 0., 1.],
            [0.; 4],
        ]
    );
    assert_eq!(std::mem::size_of_val(&mat.uniform_data()), 80);
}

#[test]
fn imports_emissive_factor_normal_scale_and_independent_uv_sets() {
    let glb = build_glb(
        Some(UV0),
        Some(UV1),
        true,
        json!({
            "emissiveFactor": [0.25, 0.5, 0.75],
            "alphaMode": "MASK",
            "alphaCutoff": 0.4,
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0, "texCoord": 1 },
                "metallicRoughnessTexture": { "index": 0, "texCoord": 0 },
                "roughnessFactor": 0.6,
                "metallicFactor": 0.2
            },
            "normalTexture": { "index": 0, "texCoord": 1, "scale": 0.35 }
        }),
    );
    let asset = Asset::load(&glb).unwrap();
    let mat = asset.materials[0];
    assert_eq!(mat.emissive, [0.25, 0.5, 0.75]);
    assert_eq!(mat.normal_scale, 0.35);
    assert_eq!(mat.base_uv, 1);
    assert_eq!(mat.mr_uv, 0);
    assert_eq!(mat.normal_uv, 1);
    assert_eq!(mat.cutoff, 0.4);
    assert!(mat.base.is_some());
    assert!(mat.mr.is_some());
    assert!(mat.normal.is_some());
    assert_eq!(
        mat.uniform_data(),
        [
            [1., 1., 1., 1.],
            [0.6, 0.2, 0., 0.4],
            [1., 1., 0., 1.],
            [0.25, 0.5, 0.75, 0.35],
            [0.; 4],
        ]
    );
    let verts = &asset.primitives[0].vertices;
    assert_eq!(verts[0].uv, UV0[0]);
    assert_eq!(verts[0].atlas_uv, UV1[0]);
}

#[test]
fn uv1_only_primitive_succeeds_and_uv0_only_preserves_lightmap_sentinel() {
    let uv1_only = build_glb(
        None,
        Some(UV1),
        true,
        json!({
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0, "texCoord": 1 }
            }
        }),
    );
    let asset = Asset::load(&uv1_only).unwrap();
    assert_eq!(asset.materials[0].base_uv, 1);
    assert_eq!(asset.primitives[0].vertices[0].atlas_uv, UV1[0]);

    let uv0_only = build_glb(
        Some(UV0),
        None,
        true,
        json!({
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0, "texCoord": 0 }
            }
        }),
    );
    let asset = Asset::load(&uv0_only).unwrap();
    assert_eq!(asset.materials[0].base_uv, 0);
    assert_eq!(asset.primitives[0].vertices[0].uv, UV0[0]);
    assert_eq!(asset.primitives[0].vertices[0].atlas_uv, [-1., -1.]);

    let textureless = build_glb(
        None,
        None,
        false,
        json!({
            "emissiveFactor": [0.1, 0.2, 0.3]
        }),
    );
    let asset = Asset::load(&textureless).unwrap();
    assert_eq!(asset.materials[0].emissive, [0.1, 0.2, 0.3]);
}

#[test]
fn rejects_missing_requested_uv_sets() {
    for material in [
        json!({
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0, "texCoord": 1 }
            }
        }),
        json!({
            "pbrMetallicRoughness": {
                "metallicRoughnessTexture": { "index": 0, "texCoord": 1 }
            }
        }),
        json!({
            "normalTexture": { "index": 0, "texCoord": 1 }
        }),
    ] {
        let glb = build_glb(Some(UV0), None, true, material);
        assert!(Asset::load(&glb).is_err());
    }

    let missing_uv0 = build_glb(
        None,
        Some(UV1),
        true,
        json!({
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0, "texCoord": 0 }
            }
        }),
    );
    assert!(Asset::load(&missing_uv0).is_err());

    let missing_all_uv = build_glb(
        None,
        None,
        true,
        json!({
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0 }
            }
        }),
    );
    assert!(Asset::load(&missing_all_uv).is_err());
}

#[test]
fn rejects_uv_sets_greater_than_one() {
    for material in [
        json!({
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0, "texCoord": 2 }
            }
        }),
        json!({
            "pbrMetallicRoughness": {
                "metallicRoughnessTexture": { "index": 0, "texCoord": 2 }
            }
        }),
        json!({
            "normalTexture": { "index": 0, "texCoord": 2 }
        }),
    ] {
        let glb = build_glb(Some(UV0), Some(UV1), true, material);
        assert!(Asset::load(&glb).is_err());
    }
}

#[test]
fn rejects_non_finite_uv_and_material_values() {
    let nan_uv1 = build_glb(
        Some(UV0),
        Some([[f32::NAN, 0.], [0., 1.], [1., 0.]]),
        true,
        json!({
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0, "texCoord": 1 }
            }
        }),
    );
    assert!(Asset::load(&nan_uv1).is_err());

    let inf_uv0 = build_glb(
        Some([[f32::INFINITY, 0.], [0., 1.], [1., 0.]]),
        None,
        true,
        json!({
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0, "texCoord": 0 }
            }
        }),
    );
    assert!(Asset::load(&inf_uv0).is_err());

    for bad in [
        Material {
            emissive: [f32::NAN, 0., 0.],
            ..Default::default()
        },
        Material {
            emissive: [-0.1, 0., 0.],
            ..Default::default()
        },
        Material {
            normal_scale: f32::INFINITY,
            ..Default::default()
        },
        Material {
            color: [1., 1., 1., f32::NAN],
            ..Default::default()
        },
        Material {
            roughness: f32::NAN,
            ..Default::default()
        },
        Material {
            metallic: f32::NEG_INFINITY,
            ..Default::default()
        },
        Material {
            cutoff: f32::NAN,
            ..Default::default()
        },
        Material {
            base_uv: 2,
            ..Default::default()
        },
    ] {
        assert!(bad.validate().is_err());
    }
}

#[test]
fn existing_surveyor_asset_keeps_default_material_channels() {
    let asset = Asset::load(include_bytes!(
        "../../../examples/switchpost/assets/surveyor.glb"
    ))
    .unwrap();
    assert!(!asset.materials.is_empty());
    for mat in &asset.materials {
        assert!(mat.validate().is_ok());
        assert_eq!(mat.emissive, [0.; 3]);
        assert_eq!(mat.normal_scale, 1.);
        assert_eq!(mat.base_uv, 0);
        assert_eq!(mat.mr_uv, 0);
        assert_eq!(mat.normal_uv, 0);
    }
}

#[test]
fn imports_clearcoat_without_replacing_the_base_lobe() {
    let make = |factor: f32| build_glb(None, None, false, json!({
        "pbrMetallicRoughness": {"roughnessFactor": 0.4, "metallicFactor": 0.1},
        "extensions": {"KHR_materials_clearcoat": {
            "clearcoatFactor": factor, "clearcoatRoughnessFactor": 0.2
        }}
    }));
    let mat = Asset::load(&make(0.75)).unwrap().materials[0];
    assert_eq!(mat.uniform_data()[4], [0.75, 0.2, 0., 0.]);
    assert_eq!((mat.roughness, mat.metallic), (0.4, 0.1));
    assert!(Asset::load(&make(2.)).is_err());
}

#[test]
fn close_up_normal_mapping_is_opt_in() {
    for enabled in [true, false] {
        let glb = build_glb(Some(UV0), None, true, json!({
            "normalTexture": {"index": 0, "scale": 0.35},
            "extras": {"stableNormalMap": enabled}
        }));
        let material = Asset::load(&glb).unwrap().materials[0];
        assert_eq!(material.uniform_data()[4][2], enabled as u8 as f32);
        assert_eq!(material.normal_scale, 0.35);
    }
}

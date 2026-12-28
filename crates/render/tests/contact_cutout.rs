//! Opt-in foliage contact cutouts: GLTF extras, packed boxes, scene uniform size.
use engine_render::asset::{Asset, Material};
use engine_render::pack_contact_cutouts;
use serde_json::json;

fn push_aligned(bin: &mut Vec<u8>, bytes: &[u8]) -> (usize, usize) {
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let offset = bin.len();
    bin.extend_from_slice(bytes);
    (offset, bytes.len())
}

fn build_glb(material: serde_json::Value) -> Vec<u8> {
    let mut bin = Vec::new();
    let positions: [[f32; 3]; 3] = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
    let (pos_off, pos_len) = push_aligned(&mut bin, bytemuck::cast_slice(&positions));
    let root = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 }, "material": 0 }] }],
        "materials": [material],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [{ "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len }],
        "accessors": [{
            "bufferView": 0,
            "componentType": 5126,
            "count": 3,
            "type": "VEC3",
            "min": [0.0, 0.0, 0.0],
            "max": [1.0, 1.0, 0.0]
        }]
    });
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

#[test]
fn contact_cutout_extras_pack_into_unused_clearcoat_w() {
    let flagged = Asset::load(&build_glb(json!({ "extras": { "contactCutout": true } })))
        .unwrap()
        .materials[0];
    assert!(flagged.contact_cutout);
    assert_eq!(flagged.uniform_data()[4][3], 1.);

    let plain = Asset::load(&build_glb(json!({}))).unwrap().materials[0];
    assert!(!plain.contact_cutout);
    assert_eq!(plain.uniform_data()[4], [0.; 4]);
    assert_eq!(Material::default().uniform_data()[4][3], 0.);
}

#[test]
fn contact_cutout_boxes_validate_and_clear() {
    assert_eq!(pack_contact_cutouts(&[]).unwrap(), [0.; 68]);

    let one = [
        1., 2., 3., 0.5, 1., 0., 0.4, 0.8,
    ];
    let packed = pack_contact_cutouts(&one).unwrap();
    assert_eq!(packed[0], 1.);
    assert_eq!(&packed[4..12], &one);

    let mut eight = Vec::new();
    for i in 0..8 {
        eight.extend_from_slice(&[i as f32, 0., 0., 1., 0., 1., 1., 1.]);
    }
    assert_eq!(pack_contact_cutouts(&eight).unwrap()[0], 8.);

    assert!(pack_contact_cutouts(&[0.; 7]).is_err());
    assert!(pack_contact_cutouts(&[0.; 72]).is_err());
    assert!(pack_contact_cutouts(&[0., 0., 0., 1., 1., 0., 1., f32::NAN]).is_err());
    assert!(pack_contact_cutouts(&[0., 0., 0., 0., 1., 0., 1., 1.]).is_err());
    assert!(pack_contact_cutouts(&[0., 0., 0., 1., 0.5, 0., 1., 1.]).is_err());
}

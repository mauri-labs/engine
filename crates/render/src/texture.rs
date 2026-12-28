//! Upload ordinary glTF images a mip at a time. Only the preceding reduction is retained.
use crate::asset::Image;
use crate::compressed_texture::{self, CompressedFormat, Error as Ktx2Error, Ktx2Texture};
use gltf::texture::{MagFilter, MinFilter, WrappingMode};
use std::borrow::Cow;
use std::sync::OnceLock;
use wgpu::*;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sampling {
    u: AddressMode,
    v: AddressMode,
    mag: FilterMode,
    min: FilterMode,
    mip: FilterMode,
    pub use_mips: bool,
}
impl Sampling {
    pub fn from_gltf(s: gltf::texture::Sampler<'_>) -> Self {
        let wrap = |mode| match mode {
            WrappingMode::ClampToEdge => AddressMode::ClampToEdge,
            WrappingMode::Repeat => AddressMode::Repeat,
            WrappingMode::MirroredRepeat => AddressMode::MirrorRepeat,
        };
        let min = s.min_filter().unwrap_or(MinFilter::LinearMipmapLinear);
        Self {
            u: wrap(s.wrap_s()),
            v: wrap(s.wrap_t()),
            mag: if s.mag_filter() == Some(MagFilter::Nearest) {
                FilterMode::Nearest
            } else {
                FilterMode::Linear
            },
            min: match min {
                MinFilter::Nearest
                | MinFilter::NearestMipmapLinear
                | MinFilter::NearestMipmapNearest => FilterMode::Nearest,
                _ => FilterMode::Linear,
            },
            mip: match min {
                MinFilter::NearestMipmapLinear | MinFilter::LinearMipmapLinear => {
                    FilterMode::Linear
                }
                _ => FilterMode::Nearest,
            },
            use_mips: !matches!(min, MinFilter::Linear | MinFilter::Nearest),
        }
    }
    pub fn create(self, device: &Device) -> Sampler {
        device.create_sampler(&SamplerDescriptor {
            label: Some("glTF sampler"),
            address_mode_u: self.u,
            address_mode_v: self.v,
            mag_filter: self.mag,
            min_filter: self.min,
            mipmap_filter: self.mip,
            lod_max_clamp: if self.use_mips { 32. } else { 0. },
            ..Default::default()
        })
    }
}
#[derive(Clone, Copy)]
pub struct Map {
    pub image: usize,
    pub sampling: Sampling,
}
impl Map {
    pub fn from_gltf(t: gltf::Texture<'_>) -> Self {
        Self {
            image: t.source().index(),
            sampling: Sampling::from_gltf(t.sampler()),
        }
    }
}

fn reduced(src: &[u8], w: u32, h: u32, nw: u32, nh: u32, srgb: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity((nw * nh) as usize * 4);
    reduce_rows(src, w, h, nw, nh, srgb, 0..nh, &mut out);
    out
}

fn reduce_rows(
    src: &[u8],
    w: u32,
    h: u32,
    nw: u32,
    nh: u32,
    srgb: bool,
    rows: std::ops::Range<u32>,
    out: &mut Vec<u8>,
) {
    static LINEAR: OnceLock<[f32; 256]> = OnceLock::new();
    let linear = LINEAR.get_or_init(|| {
        std::array::from_fn(|i| {
            let v = i as f32 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
    });
    for y in rows {
        let (top, bottom) = (y * h, (y + 1) * h);
        for x in 0..nw {
            let (left, right) = (x * w, (x + 1) * w);
            let mut sum = [0.; 4];
            let area = (w * h) as f32;
            for sy in top / nh..bottom.div_ceil(nh) {
                let overlap_y = bottom.min((sy + 1) * nh) - top.max(sy * nh);
                for sx in left / nw..right.div_ceil(nw) {
                    let overlap_x = right.min((sx + 1) * nw) - left.max(sx * nw);
                    let weight = (overlap_x * overlap_y) as f32 / area;
                    let p = &src[((sy * w + sx) * 4) as usize..][..4];
                    let alpha = p[3] as f32 / 255.;
                    for c in 0..3 {
                        sum[c] += weight
                            * if srgb {
                                linear[p[c] as usize] * alpha
                            } else {
                                p[c] as f32 / 255.
                            };
                    }
                    sum[3] += weight * alpha;
                }
            }
            for channel in &sum[..3] {
                let v = if srgb {
                    let c = if sum[3] > 0. { channel / sum[3] } else { 0. };
                    if c <= 0.0031308 {
                        12.92 * c
                    } else {
                        1.055 * c.powf(1. / 2.4) - 0.055
                    }
                } else {
                    *channel
                };
                out.push((v * 255.).round() as u8);
            }
            out.push((sum[3] * 255.).round() as u8);
        }
    }
}

/// When the host has no decode worker, even a single full-size texture can
/// exceed a frame. Keep complete lower levels and the current strip of rows.
#[derive(Default)]
pub(super) struct MipPreparation {
    done: Vec<Vec<u8>>,
    partial: Vec<u8>,
}

impl MipPreparation {
    pub(super) fn advance(
        &mut self,
        image: &Image,
        srgb: bool,
        mut pixels: u32,
    ) -> Option<Vec<Vec<u8>>> {
        let mut width = (image.width >> self.done.len()).max(1);
        let mut height = (image.height >> self.done.len()).max(1);
        while width > 1 || height > 1 {
            if pixels == 0 {
                return None;
            }
            let (nw, nh) = next_mip_size(width, height);
            let start = (self.partial.len() / 4) as u32 / nw;
            let end = (start + (pixels / nw).max(1)).min(nh);
            if start == 0 {
                self.partial.reserve_exact(nw as usize * nh as usize * 4);
            }
            let src = self.done.last().map(Vec::as_slice).unwrap_or(&image.rgba);
            reduce_rows(
                src,
                width,
                height,
                nw,
                nh,
                srgb,
                start..end,
                &mut self.partial,
            );
            if end < nh {
                return None;
            }
            self.done.push(std::mem::take(&mut self.partial));
            pixels = pixels.saturating_sub((end - start) * nw);
            width = nw;
            height = nh;
        }
        Some(std::mem::take(&mut self.done))
    }
}

#[test]
fn staged_mips_match_full_reductions_across_row_boundaries() {
    for (width, height) in [(1, 1), (1, 37), (48, 1), (11, 19), (64, 128)] {
        let img = Image {
            width,
            height,
            rgba: (0..width * height * 4).map(|v| (v * 37) as u8).collect(),
        };
        for srgb in [false, true] {
            let mut builder = MipPreparation::default();
            let chain = (0..width * height + 1)
                .find_map(|_| builder.advance(&img, srgb, 13))
                .unwrap();
            assert_eq!(chain, prepare_mips(&img, srgb, true));
        }
    }
}

fn mip_level_count(img: &Image, mips: bool) -> u32 {
    if mips {
        img.width.max(img.height).ilog2() + 1
    } else {
        1
    }
}

fn next_mip_size(width: u32, height: u32) -> (u32, u32) {
    ((width / 2).max(1), (height / 2).max(1))
}

fn rgba_extent(width: u32, height: u32) -> Extent3d {
    Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

fn create_rgba_texture(
    device: &Device,
    width: u32,
    height: u32,
    levels: u32,
    srgb: bool,
) -> Texture {
    device.create_texture(&TextureDescriptor {
        label: Some("Material texture"),
        size: rgba_extent(width, height),
        mip_level_count: levels,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: if srgb {
            TextureFormat::Rgba8UnormSrgb
        } else {
            TextureFormat::Rgba8Unorm
        },
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn write_rgba_level(
    queue: &Queue,
    texture: &Texture,
    level: u32,
    rgba: &[u8],
    width: u32,
    height: u32,
) {
    queue.write_texture(
        TexelCopyTextureInfo {
            texture,
            mip_level: level,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        },
        rgba,
        TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        rgba_extent(width, height),
    );
}

/// Lower mip RGBA levels excluding the base image. Empty when mips are disabled.
pub(crate) fn prepare_mips(img: &Image, srgb: bool, mips: bool) -> Vec<Vec<u8>> {
    let levels = mip_level_count(img, mips);
    if levels <= 1 {
        return Vec::new();
    }
    let mut lower = Vec::with_capacity((levels - 1) as usize);
    let mut width = img.width;
    let mut height = img.height;
    for _ in 1..levels {
        let (nw, nh) = next_mip_size(width, height);
        let next = {
            let src = lower
                .last()
                .map(Vec::as_slice)
                .unwrap_or(img.rgba.as_slice());
            reduced(src, width, height, nw, nh, srgb)
        };
        lower.push(next);
        width = nw;
        height = nh;
    }
    lower
}

/// Upload a base image and precomputed lower mips without regenerating reductions.
pub(crate) fn upload_prepared(
    device: &Device,
    queue: &Queue,
    img: &Image,
    srgb: bool,
    lower: &[Vec<u8>],
) -> (TextureView, u64) {
    let levels = 1 + lower.len() as u32;
    let texture = create_rgba_texture(device, img.width, img.height, levels, srgb);
    write_rgba_level(queue, &texture, 0, &img.rgba, img.width, img.height);
    let mut total = img.rgba.len() as u64;
    let mut width = img.width;
    let mut height = img.height;
    for (index, mip) in lower.iter().enumerate() {
        let (nw, nh) = next_mip_size(width, height);
        width = nw;
        height = nh;
        write_rgba_level(queue, &texture, (index + 1) as u32, mip, width, height);
        total += mip.len() as u64;
    }
    (texture.create_view(&Default::default()), total)
}

pub fn upload(
    device: &Device,
    queue: &Queue,
    img: &Image,
    srgb: bool,
    mips: bool,
) -> (TextureView, u64) {
    let levels = mip_level_count(img, mips);
    let texture = create_rgba_texture(device, img.width, img.height, levels, srgb);
    let mut width = img.width;
    let mut height = img.height;
    let mut src = Cow::Borrowed(img.rgba.as_slice());
    let mut total = 0;
    for level in 0..levels {
        write_rgba_level(queue, &texture, level, &src, width, height);
        total += src.len() as u64;
        if level + 1 < levels {
            let (nw, nh) = next_mip_size(width, height);
            src = Cow::Owned(reduced(&src, width, height, nw, nh, srgb));
            width = nw;
            height = nh;
        }
    }
    (texture.create_view(&Default::default()), total)
}

/// Validate a selected KTX2 variant against the glTF image and sampling before upload.
fn prepare_ktx2_override<'a>(
    declared: CompressedFormat,
    bytes: &'a [u8],
    img: &Image,
    srgb: bool,
    limit: u32,
) -> Result<Ktx2Texture<'a>, String> {
    let parsed = Ktx2Texture::parse(bytes).map_err(|e| e.to_string())?;
    if parsed.format() != declared {
        return Err(format!(
            "KTX2 format {:?} does not match declared {declared:?}",
            parsed.format()
        ));
    }
    if parsed.format().is_srgb() != srgb {
        return Err(format!(
            "KTX2 format {:?} does not match glTF sampling (srgb={srgb})",
            parsed.format()
        ));
    }
    if parsed.width() != img.width || parsed.height() != img.height {
        return Err(format!(
            "KTX2 dimensions {}x{} do not match glTF image {}x{}",
            parsed.width(),
            parsed.height(),
            img.width,
            img.height
        ));
    }
    if parsed.width() > limit || parsed.height() > limit {
        return Err("Material texture exceeds GPU dimensions".into());
    }
    Ok(parsed)
}

/// Upload a glTF image, optionally replacing it with a verified GPU-ready KTX2 mip chain.
///
/// When `ktx2_variants` lists `(format, bytes)` pairs, the first entry whose
/// [`CompressedFormat`] is enabled on `device` is used. Malformed KTX2 payloads or
/// channel/format mismatches return an error. Missing compression support falls back to
/// [`upload`] using the ordinary RGBA image.
pub fn upload_material_image(
    device: &Device,
    queue: &Queue,
    img: &Image,
    srgb: bool,
    mips: bool,
    ktx2_variants: Option<&[(CompressedFormat, &[u8])]>,
) -> Result<(TextureView, u64), String> {
    let limit = device.limits().max_texture_dimension_2d;
    if img.width > limit || img.height > limit {
        return Err("Material texture exceeds GPU dimensions".into());
    }
    if let Some(variants) = ktx2_variants.filter(|v| !v.is_empty()) {
        if let Some((declared, bytes)) =
            compressed_texture::select_variant(device.features(), variants)
        {
            let parsed = prepare_ktx2_override(declared, bytes, img, srgb, limit)?;
            match parsed.upload(device, queue, Some("Material texture")) {
                Ok(uploaded) => return Ok((uploaded.view, uploaded.uploaded_bytes)),
                Err(Ktx2Error::UnsupportedFeature(_)) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    Ok(upload(device, queue, img, srgb, mips))
}
#[cfg(test)]
mod tests {
    use super::{prepare_ktx2_override, prepare_mips, reduced};
    use crate::asset::Image;
    use crate::compressed_texture::CompressedFormat;

    const KTX2_MAGIC: [u8; 12] = [
        0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
    ];

    fn write_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_u64(buf: &mut [u8], offset: usize, value: u64) {
        buf[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn minimal_ktx2(format: CompressedFormat, width: u32, height: u32) -> Vec<u8> {
        let layout = format.mip_layout(width, height, 0).expect("layout");
        let data_offset = 80 + 24;
        let align = format.block_bytes() as usize;
        let aligned = (data_offset + (align - 1)) & !(align - 1);
        let mut out = vec![0u8; aligned + layout.byte_size as usize];
        out[..12].copy_from_slice(&KTX2_MAGIC);
        write_u32(&mut out, 12, format.vk_format());
        write_u32(&mut out, 16, 1);
        write_u32(&mut out, 20, width);
        write_u32(&mut out, 24, height);
        write_u32(&mut out, 36, 1);
        write_u32(&mut out, 40, 1);
        write_u64(&mut out, 80, aligned as u64);
        write_u64(&mut out, 88, layout.byte_size);
        write_u64(&mut out, 96, layout.byte_size);
        out
    }

    fn image_8x8() -> Image {
        Image {
            rgba: vec![0u8; 8 * 8 * 4],
            width: 8,
            height: 8,
        }
    }

    fn patterned(width: u32, height: u32) -> Image {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                rgba.extend_from_slice(&[
                    (x * 40) as u8,
                    (y * 50) as u8,
                    ((x + y) * 30) as u8,
                    if (x + y) % 2 == 0 { 255 } else { 128 },
                ]);
            }
        }
        Image {
            rgba,
            width,
            height,
        }
    }

    fn expected_lower(img: &Image, srgb: bool) -> Vec<Vec<u8>> {
        let levels = img.width.max(img.height).ilog2() + 1;
        let mut src = img.rgba.clone();
        let mut width = img.width;
        let mut height = img.height;
        let mut lower = Vec::new();
        for _ in 1..levels {
            let nw = (width / 2).max(1);
            let nh = (height / 2).max(1);
            src = reduced(&src, width, height, nw, nh, srgb);
            lower.push(src.clone());
            width = nw;
            height = nh;
        }
        lower
    }

    #[test]
    fn odd_size_energy_and_alpha() {
        let odd = [0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255];
        assert_eq!(reduced(&odd, 3, 1, 1, 1, false), [85, 85, 85, 255]);
        assert_eq!(reduced(&odd, 3, 1, 1, 1, true), [156, 156, 156, 255]);
        assert_eq!(
            reduced(&[255, 0, 0, 0, 0, 0, 255, 255], 2, 1, 1, 1, true),
            [0, 0, 255, 128]
        );
    }

    #[test]
    fn prepare_mips_skips_disabled_and_base_only_images() {
        let img = patterned(8, 8);
        assert!(prepare_mips(&img, false, false).is_empty());
        assert!(prepare_mips(&img, true, false).is_empty());
        let tiny = Image {
            rgba: vec![255, 0, 0, 255],
            width: 1,
            height: 1,
        };
        assert!(prepare_mips(&tiny, false, true).is_empty());
    }

    #[test]
    fn prepare_mips_matches_reduced_chain() {
        for (width, height) in [(8, 8), (4, 2), (3, 1), (5, 3), (1, 8)] {
            let img = patterned(width, height);
            for srgb in [false, true] {
                let lower = prepare_mips(&img, srgb, true);
                let expected = expected_lower(&img, srgb);
                assert_eq!(lower, expected, "{width}x{height} srgb={srgb}");
                assert_eq!(
                    lower.len() as u32,
                    img.width.max(img.height).ilog2(),
                    "{width}x{height}"
                );
                assert_ne!(lower.first().map(Vec::as_slice), Some(img.rgba.as_slice()));
                let mut w = width;
                let mut h = height;
                for mip in &lower {
                    w = (w / 2).max(1);
                    h = (h / 2).max(1);
                    assert_eq!(mip.len(), (w * h * 4) as usize, "{width}x{height}");
                }
                assert_eq!((w, h), (1, 1), "{width}x{height}");
            }
        }
    }

    #[test]
    fn prepare_mips_odd_size_matches_reduced() {
        let img = Image {
            rgba: vec![0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255],
            width: 3,
            height: 1,
        };
        assert_eq!(
            prepare_mips(&img, false, true),
            vec![reduced(&img.rgba, 3, 1, 1, 1, false)]
        );
        assert_eq!(
            prepare_mips(&img, true, true),
            vec![reduced(&img.rgba, 3, 1, 1, 1, true)]
        );
    }

    #[test]
    fn prepare_rejects_malformed_magic() {
        let img = image_8x8();
        let err = prepare_ktx2_override(
            CompressedFormat::Bc7RgbaUnormSrgb,
            &[0u8; 32],
            &img,
            true,
            8192,
        )
        .expect_err("malformed");
        assert!(
            err.contains("magic")
                || err.contains("InvalidMagic")
                || err.contains("Truncated")
                || err.contains("KTX2")
                || err.contains("shorter"),
            "{err}"
        );
    }

    #[test]
    fn prepare_rejects_declared_format_mismatch() {
        let img = image_8x8();
        let ktx = minimal_ktx2(CompressedFormat::Bc7RgbaUnorm, 8, 8);
        let err = prepare_ktx2_override(CompressedFormat::Bc7RgbaUnormSrgb, &ktx, &img, true, 8192)
            .expect_err("declared mismatch");
        assert!(err.contains("does not match declared"), "{err}");
    }

    #[test]
    fn prepare_rejects_srgb_sampling_mismatch() {
        let img = image_8x8();
        let ktx = minimal_ktx2(CompressedFormat::Bc7RgbaUnorm, 8, 8);
        let err = prepare_ktx2_override(CompressedFormat::Bc7RgbaUnorm, &ktx, &img, true, 8192)
            .expect_err("srgb mismatch");
        assert!(err.contains("srgb"), "{err}");
    }

    #[test]
    fn prepare_rejects_dimension_mismatch() {
        let img = image_8x8();
        let ktx = minimal_ktx2(CompressedFormat::Bc7RgbaUnormSrgb, 16, 8);
        let err = prepare_ktx2_override(CompressedFormat::Bc7RgbaUnormSrgb, &ktx, &img, true, 8192)
            .expect_err("size mismatch");
        assert!(err.contains("8") && err.contains("16"), "{err}");
    }

    #[test]
    fn prepare_accepts_matching_srgb_override() {
        let img = image_8x8();
        let ktx = minimal_ktx2(CompressedFormat::Bc7RgbaUnormSrgb, 8, 8);
        prepare_ktx2_override(CompressedFormat::Bc7RgbaUnormSrgb, &ktx, &img, true, 8192)
            .expect("matching override");
    }
}

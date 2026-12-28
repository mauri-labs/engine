//! Virtual-texture page atlas: 260×260 slots (256 interior, 2-texel gutter) and a 256-entry page table.
use wgpu::*;

const PAGE: u32 = 256;
const GUTTER: u32 = 2;
const SLOT: u32 = PAGE + GUTTER * 2;
const MAX_PAGES: u32 = 256;
const MAX_SIDE: u32 = 8;
const TABLE_FLOATS: usize = MAX_PAGES as usize;
const TABLE_BYTES: u64 = (TABLE_FLOATS * size_of::<f32>()) as u64;
const SLOT_BYTES: usize = (SLOT * SLOT * 4) as usize;

pub(super) struct PageAtlas {
    pub(super) view: TextureView,
    pub(super) table: Buffer,
    pub(super) bytes: u64,
    texture: Texture,
    occupancy: Occupancy,
}

impl PageAtlas {
    pub(super) fn new(
        device: &Device,
        width: u32,
        height: u32,
        side: u32,
    ) -> Result<Self, String> {
        let tiles = virtual_tiles(width, height)?;
        let slots = atlas_slots(side)?;
        let extent = side * SLOT;
        let limit = device.limits().max_texture_dimension_2d;
        if extent > limit {
            return Err(format!(
                "Page atlas {extent} exceeds max texture dimension {limit}"
            ));
        }
        let texture = device.create_texture(&TextureDescriptor {
            label: Some("Page atlas"),
            size: Extent3d {
                width: extent,
                height: extent,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8UnormSrgb,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&TextureViewDescriptor::default());
        let table = device.create_buffer(&BufferDescriptor {
            label: Some("Page table"),
            size: TABLE_BYTES,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let texture_bytes = u64::from(extent) * u64::from(extent) * 4;
        Ok(Self {
            view,
            table,
            bytes: texture_bytes + TABLE_BYTES,
            texture,
            occupancy: Occupancy::new(tiles, slots, side),
        })
    }

    pub(super) fn write(
        &mut self,
        queue: &Queue,
        page: u32,
        slot: u32,
        rgba: &[u8],
    ) -> Result<(), String> {
        self.occupancy.validate_write(page, slot, rgba.len())?;
        let (x, y) = slot_origin(self.occupancy.side, slot);
        queue.write_texture(
            TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: Origin3d { x, y, z: 0 },
                aspect: TextureAspect::All,
            },
            rgba,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(SLOT * 4),
                rows_per_image: Some(SLOT),
            },
            Extent3d {
                width: SLOT,
                height: SLOT,
                depth_or_array_layers: 1,
            },
        );
        for (entry, value) in self.occupancy.assign(page, slot) {
            write_table_entry(queue, &self.table, entry, value);
        }
        Ok(())
    }

    pub(super) fn remove(&mut self, queue: &Queue, page: u32, slot: u32) {
        if self.occupancy.unassign(page, slot) {
            write_table_entry(queue, &self.table, page, 0.);
        }
    }
}

fn write_table_entry(queue: &Queue, table: &Buffer, page: u32, value: f32) {
    queue.write_buffer(table, u64::from(page) * 4, bytemuck::bytes_of(&value));
}

fn virtual_tiles(width: u32, height: u32) -> Result<u32, String> {
    if width == 0 || height == 0 {
        return Err("Page atlas virtual size must be non-zero".into());
    }
    let cols = width.div_ceil(PAGE);
    let rows = height.div_ceil(PAGE);
    let tiles = cols
        .checked_mul(rows)
        .ok_or_else(|| "Page atlas tile count overflow".to_string())?;
    if tiles > MAX_PAGES {
        return Err(format!("Page atlas exceeds {MAX_PAGES} tiles"));
    }
    Ok(tiles)
}

fn atlas_slots(side: u32) -> Result<u32, String> {
    if !(1..=MAX_SIDE).contains(&side) {
        return Err(format!("Page atlas side must be 1..={MAX_SIDE}"));
    }
    Ok(side * side)
}

fn slot_origin(side: u32, slot: u32) -> (u32, u32) {
    ((slot % side) * SLOT, (slot / side) * SLOT)
}

struct Occupancy {
    tiles: u32,
    slots: u32,
    side: u32,
    page_to_slot: Vec<Option<u32>>,
    slot_to_page: Vec<Option<u32>>,
    table: [f32; TABLE_FLOATS],
}

impl Occupancy {
    fn new(tiles: u32, slots: u32, side: u32) -> Self {
        Self {
            tiles,
            slots,
            side,
            page_to_slot: vec![None; tiles as usize],
            slot_to_page: vec![None; slots as usize],
            table: [0.; TABLE_FLOATS],
        }
    }

    fn validate_write(&self, page: u32, slot: u32, rgba_len: usize) -> Result<(), String> {
        if page >= self.tiles {
            return Err(format!("Page {page} is outside 0..{}", self.tiles));
        }
        if slot >= self.slots {
            return Err(format!("Slot {slot} is outside 0..{}", self.slots));
        }
        if rgba_len != SLOT_BYTES {
            return Err(format!(
                "Page slot expects {SLOT_BYTES} RGBA bytes, got {rgba_len}"
            ));
        }
        Ok(())
    }

    fn assign(&mut self, page: u32, slot: u32) -> Vec<(u32, f32)> {
        let mut updates = Vec::new();
        if let Some(prev_slot) = self.page_to_slot[page as usize] {
            if prev_slot != slot && self.slot_to_page[prev_slot as usize] == Some(page) {
                self.slot_to_page[prev_slot as usize] = None;
            }
        }
        if let Some(prev_page) = self.slot_to_page[slot as usize] {
            if prev_page != page && self.page_to_slot[prev_page as usize] == Some(slot) {
                self.page_to_slot[prev_page as usize] = None;
                self.table[prev_page as usize] = 0.;
                updates.push((prev_page, 0.));
            }
        }
        self.page_to_slot[page as usize] = Some(slot);
        self.slot_to_page[slot as usize] = Some(page);
        let value = (slot + 1) as f32;
        self.table[page as usize] = value;
        updates.push((page, value));
        updates
    }

    fn unassign(&mut self, page: u32, slot: u32) -> bool {
        if page >= self.tiles || slot >= self.slots {
            return false;
        }
        if self.page_to_slot[page as usize] != Some(slot)
            || self.slot_to_page[slot as usize] != Some(page)
        {
            return false;
        }
        self.page_to_slot[page as usize] = None;
        self.slot_to_page[slot as usize] = None;
        self.table[page as usize] = 0.;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_grid_ceils_to_256_and_caps_at_256_tiles() {
        assert_eq!(virtual_tiles(1, 1).unwrap(), 1);
        assert_eq!(virtual_tiles(256, 256).unwrap(), 1);
        assert_eq!(virtual_tiles(257, 256).unwrap(), 2);
        assert_eq!(virtual_tiles(512, 512).unwrap(), 4);
        assert_eq!(virtual_tiles(4096, 4096).unwrap(), 256);
        assert_eq!(virtual_tiles(256 * 256, 256).unwrap(), 256);
        assert!(virtual_tiles(0, 256).is_err());
        assert!(virtual_tiles(256, 0).is_err());
        assert!(virtual_tiles(4097, 4096).is_err());
        assert!(virtual_tiles(256 * 257, 256).is_err());
    }

    #[test]
    fn atlas_side_is_one_through_eight() {
        assert_eq!(atlas_slots(1).unwrap(), 1);
        assert_eq!(atlas_slots(8).unwrap(), 64);
        assert!(atlas_slots(0).is_err());
        assert!(atlas_slots(9).is_err());
    }

    #[test]
    fn slot_origin_uses_260_pixel_stride() {
        assert_eq!(SLOT, 260);
        assert_eq!(SLOT_BYTES, 260 * 260 * 4);
        assert_eq!(slot_origin(8, 0), (0, 0));
        assert_eq!(slot_origin(8, 1), (260, 0));
        assert_eq!(slot_origin(8, 8), (0, 260));
        assert_eq!(slot_origin(8, 63), (7 * 260, 7 * 260));
        assert_eq!(TABLE_BYTES, 1024);
        assert_eq!(TABLE_FLOATS, 64 * 4);
    }

    #[test]
    fn write_requires_page_slot_and_full_guttered_tile() {
        let occupancy = Occupancy::new(4, 4, 2);
        assert!(occupancy.validate_write(0, 0, SLOT_BYTES).is_ok());
        assert!(occupancy.validate_write(4, 0, SLOT_BYTES).is_err());
        assert!(occupancy.validate_write(0, 4, SLOT_BYTES).is_err());
        assert!(occupancy.validate_write(0, 0, SLOT_BYTES - 1).is_err());
        assert!(occupancy
            .validate_write(0, 0, (PAGE * PAGE * 4) as usize)
            .is_err());
    }

    #[test]
    fn table_entry_is_slot_plus_one_and_zero_is_fallback() {
        let mut occupancy = Occupancy::new(4, 4, 2);
        assert_eq!(occupancy.table[0], 0.);
        assert_eq!(occupancy.assign(0, 0), vec![(0, 1.)]);
        assert_eq!(occupancy.table[0], 1.);
        assert_eq!(occupancy.assign(3, 2), vec![(3, 3.)]);
        assert_eq!(occupancy.table[3], 3.);
        assert!(occupancy.unassign(0, 0));
        assert_eq!(occupancy.table[0], 0.);
        assert_eq!(occupancy.page_to_slot[0], None);
        assert_eq!(occupancy.slot_to_page[0], None);
    }

    #[test]
    fn replacement_keeps_page_and_slot_ownership_both_ways() {
        let mut occupancy = Occupancy::new(4, 4, 2);
        occupancy.assign(0, 1);
        occupancy.assign(2, 3);

        let moved = occupancy.assign(0, 2);
        assert_eq!(moved, vec![(0, 3.)]);
        assert_eq!(occupancy.page_to_slot[0], Some(2));
        assert_eq!(occupancy.slot_to_page[1], None);
        assert_eq!(occupancy.slot_to_page[2], Some(0));
        assert_eq!(occupancy.table[0], 3.);

        let reused = occupancy.assign(1, 3);
        assert_eq!(reused, vec![(2, 0.), (1, 4.)]);
        assert_eq!(occupancy.page_to_slot[2], None);
        assert_eq!(occupancy.page_to_slot[1], Some(3));
        assert_eq!(occupancy.slot_to_page[3], Some(1));
        assert_eq!(occupancy.table[2], 0.);
        assert_eq!(occupancy.table[1], 4.);

        occupancy.assign(0, 3);
        assert_eq!(occupancy.page_to_slot[0], Some(3));
        assert_eq!(occupancy.page_to_slot[1], None);
        assert_eq!(occupancy.slot_to_page[2], None);
        assert_eq!(occupancy.slot_to_page[3], Some(0));
        assert_eq!(occupancy.table[0], 4.);
        assert_eq!(occupancy.table[1], 0.);
    }

    #[test]
    fn remove_is_stale_safe() {
        let mut occupancy = Occupancy::new(4, 4, 2);
        occupancy.assign(0, 1);
        occupancy.assign(0, 2);
        assert!(!occupancy.unassign(0, 1));
        assert_eq!(occupancy.table[0], 3.);
        assert_eq!(occupancy.slot_to_page[2], Some(0));

        occupancy.assign(3, 2);
        assert!(!occupancy.unassign(0, 2));
        assert_eq!(occupancy.table[0], 0.);
        assert_eq!(occupancy.table[3], 3.);
        assert_eq!(occupancy.slot_to_page[2], Some(3));

        assert!(occupancy.unassign(3, 2));
        assert!(!occupancy.unassign(3, 2));
        assert!(!occupancy.unassign(9, 0));
        assert!(!occupancy.unassign(0, 9));
        assert_eq!(occupancy.table[3], 0.);
    }
}

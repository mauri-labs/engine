use super::VehicleReport;
use engine_streaming::upload::{
    BufferId, DirtyRange, UploadBudget, UploadBudgetConfig, UploadError,
};

pub(super) fn submit(car: &VehicleReport, boat: &VehicleReport) -> Result<(), UploadError> {
    let mut queue = UploadBudget::new(UploadBudgetConfig {
        max_bytes: 12,
        max_calls: 1,
        max_ranges: 2,
    })?;
    let mut source = Vec::new();
    for (index, vehicle) in [car, boat].iter().enumerate() {
        let start = source.len() as u64;
        source.extend_from_slice(&vehicle.actor.to_le_bytes());
        source.extend_from_slice(&vehicle.ride_y.to_le_bytes());
        source.extend_from_slice(&vehicle.drive_dz.to_le_bytes());
        queue.mark_dirty(DirtyRange {
            buffer: BufferId(index as u64),
            generation: 1,
            source_offset: start,
            dest_offset: 0,
            len: 12,
        })?;
    }
    let mut destination = [[0u8; 12]; 2];
    for _ in 0..2 {
        for copy in queue.drain()? {
            queue.validate(&copy)?;
            let src = copy.source_offset as usize;
            let dst = copy.dest_offset as usize;
            let len = copy.len as usize;
            destination[copy.buffer.0 as usize][dst..dst + len]
                .copy_from_slice(&source[src..src + len]);
            queue.commit(&copy)?;
        }
    }
    assert_eq!(destination.as_flattened(), source);
    assert_eq!(queue.counters().total_calls, 2);
    assert!(!queue.needs_drain());
    Ok(())
}

//! Keep one default Vulkan device on the thread that owns Android scene transitions.
//! Never store a window, surface, scene, or surface format across attachments.
use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
};
use wgpu::{Adapter, Backend, Device, Instance, PollType, PowerPreference, Queue, Surface};

pub(super) static INSTANCE: OnceLock<Instance> = OnceLock::new();

#[derive(Clone)]
struct Entry {
    adapter: Adapter,
    device: Device,
    queue: Queue,
    power: PowerPreference,
    lost: Arc<AtomicBool>,
}

thread_local! {
    static CURRENT: RefCell<Option<Entry>> = const { RefCell::new(None) };
}

pub(super) fn reuse(
    surface: &Surface<'_>,
    power: PowerPreference,
) -> Option<(Adapter, Device, Queue)> {
    // Release the borrow before wgpu can run any application callbacks.
    let entry = CURRENT.with_borrow(Clone::clone)?;
    if power != PowerPreference::None && entry.power != power {
        return None;
    }
    if entry.device.poll(PollType::Poll).is_err()
        || entry.lost.load(Ordering::Acquire)
        || !entry.adapter.is_surface_supported(surface)
    {
        return None;
    }
    Some((entry.adapter, entry.device, entry.queue))
}

pub(super) fn retain(adapter: &Adapter, device: &Device, queue: &Queue, power: PowerPreference) {
    if adapter.get_info().backend != Backend::Vulkan {
        return;
    }
    let lost = Arc::new(AtomicBool::new(false));
    let signal = lost.clone();
    device.set_device_lost_callback(move |_, _| signal.store(true, Ordering::Release));
    CURRENT.replace(Some(Entry {
        adapter: adapter.clone(),
        device: device.clone(),
        queue: queue.clone(),
        power,
        lost,
    }));
}

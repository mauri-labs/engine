//! Windows WinMM waveOut stereo PCM16 output for [`crate::audio::Mixer`].
//!
//! A small fixed pool of buffers is filled by `Output::pump` and handed to
//! the driver. The waveOut callback only records returned buffers in an atomic
//! bitset, which the next pump consumes. No polling, sleeps, threads, or extra
//! crates are used.

#[cfg(any(windows, test))]
mod state {
    use std::cell::UnsafeCell;
    use std::ptr;
    use std::sync::atomic::{AtomicU32, Ordering};

    pub(super) const CHANNELS: usize = 2;
    pub(super) const SAMPLE_RATE: u32 = 48_000;
    pub(super) const BUFFER_COUNT: usize = 4;
    pub(super) const BUFFER_FRAMES: usize = 1_024;
    pub(super) const BUFFER_SAMPLES: usize = BUFFER_FRAMES * CHANNELS;

    const _: () = assert!(BUFFER_COUNT > 0 && BUFFER_COUNT <= 32);

    fn bit(slot: usize) -> u32 {
        1 << slot
    }

    pub(super) fn to_pcm16(sample: f32) -> i16 {
        if sample.is_nan() {
            return 0;
        }
        (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
    }

    /// Buffers the driver has returned. Written by the driver callback.
    pub(super) struct DoneFlags {
        bits: AtomicU32,
    }

    impl DoneFlags {
        fn new() -> Self {
            Self {
                bits: AtomicU32::new(0),
            }
        }

        /// Callback-safe: no allocation, locking, or panicking paths.
        pub(super) fn signal(&self, slot: usize) {
            if slot < BUFFER_COUNT {
                self.bits.fetch_or(bit(slot), Ordering::Release);
            }
        }

        fn take(&self) -> u32 {
            self.bits.swap(0, Ordering::AcqRel)
        }

        fn clear(&self, slot: usize) {
            self.bits.fetch_and(!bit(slot), Ordering::AcqRel);
        }
    }

    /// Heap storage whose addresses stay fixed for the device lifetime.
    #[repr(C)]
    pub(super) struct Storage<H> {
        done: DoneFlags,
        headers: [UnsafeCell<H>; BUFFER_COUNT],
        samples: [UnsafeCell<[i16; BUFFER_SAMPLES]>; BUFFER_COUNT],
    }

    impl<H> Storage<H> {
        /// # Safety
        /// `storage` must point to a live `Storage<H>`.
        pub(super) unsafe fn done<'a>(storage: *mut Self) -> &'a DoneFlags {
            unsafe { &*ptr::addr_of!((*storage).done) }
        }

        /// # Safety
        /// `storage` must point to a live `Storage<H>` and `slot < BUFFER_COUNT`.
        pub(super) unsafe fn header(storage: *mut Self, slot: usize) -> *mut H {
            unsafe { (ptr::addr_of_mut!((*storage).headers) as *mut H).add(slot) }
        }

        /// # Safety
        /// `storage` must point to a live `Storage<H>` and `slot < BUFFER_COUNT`.
        unsafe fn samples(storage: *mut Self, slot: usize) -> *mut i16 {
            unsafe {
                (ptr::addr_of_mut!((*storage).samples) as *mut i16).add(slot * BUFFER_SAMPLES)
            }
        }
    }

    /// Device operations. A nonzero error code is a failure.
    pub(super) trait Device {
        type Header;

        fn blank_header() -> Self::Header;

        /// # Safety
        /// `header` and `samples` are valid, exclusively owned, and stable
        /// until the device is closed.
        unsafe fn bind(header: *mut Self::Header, samples: *mut i16, len: usize, slot: usize);

        fn open(&mut self, storage: *mut Storage<Self::Header>) -> Result<(), u32>;
        fn prepare(&mut self, header: *mut Self::Header) -> Result<(), u32>;
        fn write(&mut self, header: *mut Self::Header) -> Result<(), u32>;
        fn reset(&mut self) -> Result<(), u32>;
        fn unprepare(&mut self, header: *mut Self::Header) -> Result<(), u32>;
        fn close(&mut self) -> Result<(), u32>;
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Phase {
        Idle,
        Running,
        Failed,
    }

    pub(super) struct Engine<D: Device> {
        device: D,
        storage: *mut Storage<D::Header>,
        scratch: Vec<f32>,
        open: bool,
        prepared: u32,
        /// Slots currently owned by the driver.
        in_flight: u32,
        next: usize,
        phase: Phase,
    }

    impl<D: Device> Engine<D> {
        pub(super) fn open(device: D) -> Result<Self, String> {
            let storage = Box::into_raw(Box::new(Storage {
                done: DoneFlags::new(),
                headers: std::array::from_fn(|_| UnsafeCell::new(D::blank_header())),
                samples: std::array::from_fn(|_| UnsafeCell::new([0; BUFFER_SAMPLES])),
            }));
            let mut engine = Self {
                device,
                storage,
                scratch: vec![0.0; BUFFER_SAMPLES],
                open: false,
                prepared: 0,
                in_flight: 0,
                next: 0,
                phase: Phase::Idle,
            };
            for slot in 0..BUFFER_COUNT {
                // SAFETY: `storage` is live and not yet shared with the device.
                unsafe {
                    D::bind(
                        Storage::header(storage, slot),
                        Storage::samples(storage, slot),
                        BUFFER_SAMPLES,
                        slot,
                    );
                }
            }
            engine
                .device
                .open(storage)
                .map_err(|code| format!("waveOutOpen failed with {code}"))?;
            engine.open = true;
            for slot in 0..BUFFER_COUNT {
                // SAFETY: `storage` is live and `slot` is in range.
                let header = unsafe { Storage::header(storage, slot) };
                engine
                    .device
                    .prepare(header)
                    .map_err(|code| format!("waveOutPrepareHeader failed with {code}"))?;
                engine.prepared |= bit(slot);
            }
            Ok(engine)
        }

        pub(super) fn running(&self) -> bool {
            self.phase == Phase::Running
        }

        pub(super) fn pump(&mut self, mixer: &mut crate::audio::Mixer, muted: bool) {
            self.pump_with(muted, |out| mixer.render(out));
        }

        fn pump_with(&mut self, muted: bool, mut render: impl FnMut(&mut [f32])) {
            if self.phase == Phase::Failed {
                return;
            }
            if muted {
                self.stop();
                return;
            }
            self.reclaim();
            self.phase = Phase::Running;
            let start = self.next;
            for offset in 0..BUFFER_COUNT {
                let slot = (start + offset) % BUFFER_COUNT;
                if self.in_flight & bit(slot) != 0 {
                    continue;
                }
                self.scratch.fill(0.0);
                render(&mut self.scratch);
                // SAFETY: `storage` is live while not failed, and `slot` is
                // owned by the host because it is not in flight.
                let samples = unsafe {
                    std::slice::from_raw_parts_mut(
                        Storage::samples(self.storage, slot),
                        BUFFER_SAMPLES,
                    )
                };
                for (dst, src) in samples.iter_mut().zip(&self.scratch) {
                    *dst = to_pcm16(*src);
                }
                // SAFETY: `storage` is live and `slot` is in range.
                let header = unsafe {
                    Storage::done(self.storage).clear(slot);
                    Storage::header(self.storage, slot)
                };
                // Mark before writing: the driver may return it synchronously.
                self.in_flight |= bit(slot);
                if self.device.write(header).is_err() {
                    self.fail();
                    return;
                }
                self.next = (slot + 1) % BUFFER_COUNT;
            }
        }

        pub(super) fn stop(&mut self) {
            if self.phase != Phase::Running {
                return;
            }
            self.phase = Phase::Idle;
            self.scratch.fill(0.0);
            if self.device.reset().is_err() {
                self.fail();
                return;
            }
            self.reclaim();
            for slot in 0..BUFFER_COUNT {
                if self.in_flight & bit(slot) == 0 {
                    // SAFETY: `storage` is live and `slot` is host-owned.
                    unsafe {
                        ptr::write_bytes(Storage::samples(self.storage, slot), 0, BUFFER_SAMPLES);
                    }
                }
            }
            self.next = 0;
        }

        fn reclaim(&mut self) {
            // SAFETY: callers run only while `storage` is live.
            let done = unsafe { Storage::done(self.storage) }.take();
            self.in_flight &= !done;
        }

        fn fail(&mut self) {
            self.phase = Phase::Failed;
            self.scratch.fill(0.0);
            self.teardown();
        }

        /// Close the device. Storage is freed only if every step succeeded;
        /// otherwise it is leaked so the driver never sees freed memory.
        pub(super) fn teardown(&mut self) {
            if self.storage.is_null() {
                return;
            }
            let storage = std::mem::replace(&mut self.storage, ptr::null_mut());
            self.phase = Phase::Failed;
            let mut released = true;
            if self.open {
                self.open = false;
                released &= self.device.reset().is_ok();
                for slot in 0..BUFFER_COUNT {
                    if self.prepared & bit(slot) != 0 {
                        // SAFETY: `storage` is still allocated and `slot` is in range.
                        let header = unsafe { Storage::header(storage, slot) };
                        released &= self.device.unprepare(header).is_ok();
                    }
                }
                released &= self.device.close().is_ok();
            }
            self.prepared = 0;
            self.in_flight = 0;
            if released {
                // SAFETY: `storage` came from `Box::into_raw` and no device
                // references it any longer.
                drop(unsafe { Box::from_raw(storage) });
            }
        }
    }

    impl<D: Device> Drop for Engine<D> {
        fn drop(&mut self) {
            self.teardown();
        }
    }

    #[cfg(test)]
    mod tests;
}

#[cfg(windows)]
mod platform;

#[cfg(windows)]
pub use platform::Output;

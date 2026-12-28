//! Apple AudioQueue (AudioToolbox) stereo PCM output for [`crate::audio::Mixer`].
//!
//! Renders interleaved 48 kHz stereo `f32` PCM from the existing mixer into a
//! bounded lock-free ring buffer consumed by AudioToolbox's output callback on
//! its internal audio thread (`inCallbackRunLoop = NULL`). No extra threads,
//! polling, synthesis, or external crates are used.
//!
//! # Integration notes
//!
//! - Declare this module in `crates/app/src/lib.rs` (for example
//!   `#[cfg(target_vendor = "apple")] pub mod macos;` or `pub mod macos;`). No
//!   `Cargo.toml` changes are required; AudioToolbox is linked directly via
//!   `#[link(name = "AudioToolbox", kind = "framework")]`.
//! - Store `audio_out: Option<crate::macos::Output>` on `Host` in
//!   `crates/app/src/desktop.rs`. Create it with `Output::open()` (degrade
//!   silently or log once if it returns `Err`, e.g. on headless CI with no
//!   audio output device).
//! - Call `audio_out.pump(&mut player.io.audio, player.io.muted)` once per
//!   redraw after `player.draw(...)` updates voices and one-shots.
//! - Call `audio_out.stop()` when entering idle (`!self.again`, minimized /
//!   zero-sized window, or closing). `pump(..., true)` also stops the queue
//!   while muted, and `Drop` stops and disposes the queue synchronously.
//! - Why a bounded ring instead of sharing `Mixer` directly with the callback:
//!   `crates/app/src/audio.rs` is kept unchanged, `Io::audio` owns `Mixer` by
//!   value with private fields (and no `Clone`), and `pump` receives only a
//!   temporary `&mut Mixer`. Direct callback rendering would require moving
//!   `Mixer` behind a shared handle (or lock-free command queue) owned by both
//!   `Io` and `Output`.
//! - Slow-frame resilience: `pump` keeps a bounded cushion ahead of AudioQueue
//!   (initially 64 ms in the ring plus 3 x 1024-frame AudioQueue buffers =
//!   128 ms total) and grows the ring cushion up to 256 ms if an underrun is
//!   observed. When stopped or idle, zero callbacks and zero queries run.

#[cfg(any(target_vendor = "apple", test))]
const CHANNELS: usize = 2;
#[cfg(any(target_vendor = "apple", test))]
const BUFFER_FRAMES: usize = 1_024;
#[cfg(any(target_vendor = "apple", test))]
const BUFFER_COUNT: usize = 3;
#[cfg(any(target_vendor = "apple", test))]
const RING_FRAMES: usize = 16_384;
#[cfg(any(target_vendor = "apple", test))]
const INITIAL_TARGET_FRAMES: usize = 3_072;
#[cfg(any(target_vendor = "apple", test))]
const MAX_TARGET_FRAMES: usize = 12_288;
#[cfg(target_vendor = "apple")]
const RENDER_CHUNK_FRAMES: usize = 1_024;

#[cfg(any(target_vendor = "apple", test))]
mod ring {
    use super::CHANNELS;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Bounded single-producer, single-consumer interleaved stereo ring buffer.
    pub(super) struct Ring {
        ptr: *mut f32,
        cap_frames: usize,
        head: AtomicUsize,
        tail: AtomicUsize,
        consumer_busy: AtomicBool,
    }

    struct ConsumerGuard<'a>(&'a AtomicBool);

    impl Drop for ConsumerGuard<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    // SAFETY: `ptr` owns a heap allocation of `cap_frames * CHANNELS` `f32`
    // samples until `Drop`. Only the producer writes slots in
    // `[tail, tail + free)` and publishes `tail` with `Release`; only the
    // consumer reads slots in `[head, head + avail)` and publishes `head` with
    // `Release`.
    unsafe impl Send for Ring {}
    unsafe impl Sync for Ring {}

    impl Ring {
        pub(super) fn new(cap_frames: usize) -> Self {
            assert!(cap_frames.is_power_of_two() && cap_frames > 0);
            let sample_count = cap_frames
                .checked_mul(CHANNELS)
                .expect("audio ring buffer size overflow");
            let storage = vec![0.0f32; sample_count].into_boxed_slice();
            let ptr = Box::into_raw(storage) as *mut f32;
            Self {
                ptr,
                cap_frames,
                head: AtomicUsize::new(0),
                tail: AtomicUsize::new(0),
                consumer_busy: AtomicBool::new(false),
            }
        }

        pub(super) fn available_frames(&self) -> usize {
            let head = self.head.load(Ordering::Acquire);
            let tail = self.tail.load(Ordering::Relaxed);
            tail.wrapping_sub(head).min(self.cap_frames)
        }

        /// Producer-only: push interleaved stereo frames, returning frames written.
        pub(super) fn push_frames(&self, input: &[f32]) -> usize {
            let in_frames = input.len() / CHANNELS;
            if in_frames == 0 {
                return 0;
            }
            let head = self.head.load(Ordering::Acquire);
            let tail = self.tail.load(Ordering::Relaxed);
            let used = tail.wrapping_sub(head);
            let free = self.cap_frames.saturating_sub(used);
            let count = in_frames.min(free);
            if count == 0 {
                return 0;
            }
            let mask = self.cap_frames - 1;
            let start = tail & mask;
            let first = count.min(self.cap_frames - start);
            let second = count - first;
            // SAFETY: `count <= free`, so the written wrap segments are disjoint
            // from the consumer-readable range `[head, tail)`.
            unsafe {
                ptr::copy_nonoverlapping(
                    input.as_ptr(),
                    self.ptr.add(start * CHANNELS),
                    first * CHANNELS,
                );
                if second > 0 {
                    ptr::copy_nonoverlapping(
                        input.as_ptr().add(first * CHANNELS),
                        self.ptr,
                        second * CHANNELS,
                    );
                }
            }
            self.tail.store(tail.wrapping_add(count), Ordering::Release);
            count
        }

        fn lock_consumer(&self) -> Option<ConsumerGuard<'_>> {
            self.consumer_busy
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .ok()
                .map(|_| ConsumerGuard(&self.consumer_busy))
        }

        /// Consumer-only (or exclusive while stopped): pop interleaved stereo
        /// frames, returning `None` if another consumer or reset holds the
        /// consumer side.
        pub(super) fn try_pop_frames(&self, output: &mut [f32]) -> Option<usize> {
            let _guard = self.lock_consumer()?;
            let out_frames = output.len() / CHANNELS;
            if out_frames == 0 {
                return Some(0);
            }
            let tail = self.tail.load(Ordering::Acquire);
            let head = self.head.load(Ordering::Relaxed);
            let avail = tail.wrapping_sub(head).min(self.cap_frames);
            let count = out_frames.min(avail);
            if count == 0 {
                return Some(0);
            }
            let mask = self.cap_frames - 1;
            let start = head & mask;
            let first = count.min(self.cap_frames - start);
            let second = count - first;
            // SAFETY: `count <= avail` and `tail` was acquired after the
            // producer released these slots. The producer cannot overwrite them
            // until `head` is released below.
            unsafe {
                ptr::copy_nonoverlapping(
                    self.ptr.add(start * CHANNELS),
                    output.as_mut_ptr(),
                    first * CHANNELS,
                );
                if second > 0 {
                    ptr::copy_nonoverlapping(
                        self.ptr,
                        output.as_mut_ptr().add(first * CHANNELS),
                        second * CHANNELS,
                    );
                }
            }
            self.head.store(head.wrapping_add(count), Ordering::Release);
            Some(count)
        }

        /// Producer-only reset to empty when no consumer is active.
        ///
        /// Returns `false` without mutating indices if a consumer is currently
        /// active.
        pub(super) fn try_reset(&self) -> bool {
            let Some(_guard) = self.lock_consumer() else {
                return false;
            };
            self.head.store(0, Ordering::Release);
            self.tail.store(0, Ordering::Release);
            true
        }
    }

    impl Drop for Ring {
        fn drop(&mut self) {
            let sample_count = self.cap_frames * CHANNELS;
            // SAFETY: `ptr` was allocated from a `Box<[f32]>` of length
            // `sample_count` in `Ring::new`.
            unsafe {
                drop(Box::from_raw(ptr::slice_from_raw_parts_mut(
                    self.ptr,
                    sample_count,
                )));
            }
        }
    }
}

#[cfg(target_vendor = "apple")]
mod platform {
    use super::ring::Ring;
    use super::{
        BUFFER_COUNT, BUFFER_FRAMES, CHANNELS, INITIAL_TARGET_FRAMES, MAX_TARGET_FRAMES,
        RENDER_CHUNK_FRAMES, RING_FRAMES,
    };
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
    use std::sync::Arc;

    const SAMPLE_RATE: f64 = 48_000.0;
    const FRAME_BYTES: usize = CHANNELS * std::mem::size_of::<f32>();
    const BUFFER_BYTE_SIZE: u32 = (BUFFER_FRAMES * FRAME_BYTES) as u32;
    const PARAM_ERR: i32 = -50;

    const AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
    const AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
    const AUDIO_FORMAT_FLAG_IS_BIG_ENDIAN: u32 = 1 << 1;
    const AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
    const AUDIO_FORMAT_FLAGS_NATIVE_FLOAT_PACKED: u32 = AUDIO_FORMAT_FLAG_IS_FLOAT
        | AUDIO_FORMAT_FLAG_IS_PACKED
        | if cfg!(target_endian = "big") {
            AUDIO_FORMAT_FLAG_IS_BIG_ENDIAN
        } else {
            0
        };

    type OsStatus = i32;
    type Boolean = u8;
    type AudioQueueRef = *mut OpaqueAudioQueue;
    type AudioQueueBufferRef = *mut AudioQueueBuffer;
    type AudioQueueOutputCallback =
        extern "C" fn(user_data: *mut c_void, queue: AudioQueueRef, buffer: AudioQueueBufferRef);

    #[repr(C)]
    struct OpaqueAudioQueue {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct AudioStreamPacketDescription {
        _private: [u8; 0],
    }

    #[allow(dead_code)]
    #[repr(C)]
    struct AudioStreamBasicDescription {
        m_sample_rate: f64,
        m_format_id: u32,
        m_format_flags: u32,
        m_bytes_per_packet: u32,
        m_frames_per_packet: u32,
        m_bytes_per_frame: u32,
        m_channels_per_frame: u32,
        m_bits_per_channel: u32,
        m_reserved: u32,
    }

    #[allow(dead_code)]
    #[repr(C)]
    struct AudioQueueBuffer {
        m_audio_data_bytes_capacity: u32,
        m_audio_data: *mut c_void,
        m_audio_data_byte_size: u32,
        m_user_data: *mut c_void,
        m_packet_description_capacity: u32,
        m_packet_descriptions: *mut AudioStreamPacketDescription,
        m_packet_description_count: u32,
    }

    #[link(name = "AudioToolbox", kind = "framework")]
    extern "C" {
        fn AudioQueueNewOutput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueOutputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *const c_void,
            in_flags: u32,
            out_aq: *mut AudioQueueRef,
        ) -> OsStatus;

        fn AudioQueueAllocateBuffer(
            in_aq: AudioQueueRef,
            in_buffer_byte_size: u32,
            out_buffer: *mut AudioQueueBufferRef,
        ) -> OsStatus;

        fn AudioQueueEnqueueBuffer(
            in_aq: AudioQueueRef,
            in_buffer: AudioQueueBufferRef,
            in_num_packet_descs: u32,
            in_packet_descs: *const AudioStreamPacketDescription,
        ) -> OsStatus;

        fn AudioQueueStart(in_aq: AudioQueueRef, in_start_time: *const c_void) -> OsStatus;

        fn AudioQueueStop(in_aq: AudioQueueRef, in_immediate: Boolean) -> OsStatus;

        fn AudioQueueDispose(in_aq: AudioQueueRef, in_immediate: Boolean) -> OsStatus;
    }

    struct Shared {
        ring: Ring,
        stopping: AtomicBool,
        underruns: AtomicUsize,
        last_error: AtomicI32,
    }

    /// Reusable macOS AudioQueue stereo output stream for `crate::audio::Mixer`.
    pub struct Output {
        queue: AudioQueueRef,
        buffers: [AudioQueueBufferRef; BUFFER_COUNT],
        shared: Arc<Shared>,
        cb_user_data: *mut c_void,
        running: bool,
        failed: bool,
        target_frames: usize,
        scratch: Vec<f32>,
    }

    // SAFETY: With `inCallbackRunLoop = NULL`, AudioQueue operations are safe to
    // call from any single owning thread. `Output` is not `Sync`.
    unsafe impl Send for Output {}

    impl Output {
        /// Open a 48 kHz interleaved stereo `f32` AudioQueue output stream.
        ///
        /// The queue starts lazily on the first non-muted [`Self::pump`] call.
        pub fn open() -> Result<Self, String> {
            let format = AudioStreamBasicDescription {
                m_sample_rate: SAMPLE_RATE,
                m_format_id: AUDIO_FORMAT_LINEAR_PCM,
                m_format_flags: AUDIO_FORMAT_FLAGS_NATIVE_FLOAT_PACKED,
                m_bytes_per_packet: FRAME_BYTES as u32,
                m_frames_per_packet: 1,
                m_bytes_per_frame: FRAME_BYTES as u32,
                m_channels_per_frame: CHANNELS as u32,
                m_bits_per_channel: (std::mem::size_of::<f32>() * 8) as u32,
                m_reserved: 0,
            };

            let shared = Arc::new(Shared {
                ring: Ring::new(RING_FRAMES),
                stopping: AtomicBool::new(true),
                underruns: AtomicUsize::new(0),
                last_error: AtomicI32::new(0),
            });
            let cb_user_data = Arc::into_raw(Arc::clone(&shared)) as *mut c_void;

            let mut queue: AudioQueueRef = ptr::null_mut();
            let status = unsafe {
                AudioQueueNewOutput(
                    &format,
                    output_callback,
                    cb_user_data,
                    ptr::null_mut(),
                    ptr::null(),
                    0,
                    &mut queue,
                )
            };
            if status != 0 || queue.is_null() {
                // SAFETY: If `queue` is null, no queue exists and the callback
                // can never run. If `queue` is non-null despite an error status,
                // `dispose_queue` stops and disposes it first and only reclaims
                // `cb_user_data` if `AudioQueueDispose(..., true)` returns 0.
                unsafe {
                    dispose_queue(queue, &shared, cb_user_data);
                }
                return Err(format!("AudioQueueNewOutput failed with OSStatus {status}"));
            }

            let mut buffers = [ptr::null_mut(); BUFFER_COUNT];
            for slot in &mut buffers {
                let alloc_status =
                    unsafe { AudioQueueAllocateBuffer(queue, BUFFER_BYTE_SIZE, slot) };
                if alloc_status != 0 || slot.is_null() {
                    // SAFETY: `queue` was created above; `dispose_queue` stops
                    // and disposes it and only reclaims `cb_user_data` if
                    // `AudioQueueDispose(..., true)` returns 0.
                    unsafe {
                        dispose_queue(queue, &shared, cb_user_data);
                    }
                    return Err(format!(
                        "AudioQueueAllocateBuffer failed with OSStatus {alloc_status}"
                    ));
                }
            }

            Ok(Self {
                queue,
                buffers,
                shared,
                cb_user_data,
                running: false,
                failed: false,
                target_frames: INITIAL_TARGET_FRAMES,
                scratch: vec![0.0f32; RENDER_CHUNK_FRAMES * CHANNELS],
            })
        }

        /// Top up the bounded ring buffer from `mixer` and start playback when
        /// unmuted. Call once per redraw. Stops playback immediately when `muted`.
        pub fn pump(&mut self, mixer: &mut crate::audio::Mixer, muted: bool) {
            if self.failed || self.queue.is_null() {
                self.running = false;
                return;
            }
            let cb_err = self.shared.last_error.swap(0, Ordering::AcqRel);
            if cb_err != 0 {
                self.stop();
                self.failed = true;
                self.shared.stopping.store(true, Ordering::Release);
                return;
            }
            if muted {
                self.stop();
                return;
            }
            let underruns = self.shared.underruns.swap(0, Ordering::AcqRel);
            if underruns > 0 {
                self.target_frames = self
                    .target_frames
                    .saturating_add(BUFFER_FRAMES)
                    .min(MAX_TARGET_FRAMES);
            }

            if !self.running {
                let prefill = (BUFFER_COUNT * BUFFER_FRAMES).saturating_add(self.target_frames);
                self.fill_ring(mixer, prefill.min(RING_FRAMES));
                self.start_queue();
            } else {
                self.fill_ring(mixer, self.target_frames);
            }
        }

        pub(crate) fn running(&self) -> bool {
            self.running && !self.failed
        }

        /// Stop playback immediately and clear buffered audio. Safe to call when
        /// already stopped or idle.
        pub fn stop(&mut self) {
            if self.queue.is_null() {
                self.running = false;
                return;
            }
            if self.failed {
                self.shared.stopping.store(true, Ordering::Release);
                self.running = false;
                return;
            }
            if !self.running {
                let _ = self.shared.ring.try_reset();
                return;
            }
            self.shared.stopping.store(true, Ordering::Release);
            let status = unsafe { AudioQueueStop(self.queue, 1) };
            self.running = false;
            if status != 0 {
                self.failed = true;
                return;
            }
            if !self.shared.ring.try_reset() {
                self.failed = true;
                return;
            }
            self.shared.underruns.store(0, Ordering::Release);
            self.shared.last_error.store(0, Ordering::Release);
        }

        fn fill_ring(&mut self, mixer: &mut crate::audio::Mixer, target_frames: usize) {
            let mut remaining = target_frames.saturating_sub(self.shared.ring.available_frames());
            while remaining > 0 {
                let chunk = remaining.min(RENDER_CHUNK_FRAMES);
                let out = &mut self.scratch[..chunk * CHANNELS];
                mixer.render(out);
                let pushed = self.shared.ring.push_frames(out);
                if pushed < chunk {
                    break;
                }
                remaining -= pushed;
            }
        }

        fn start_queue(&mut self) {
            self.shared.stopping.store(true, Ordering::Release);
            self.shared.last_error.store(0, Ordering::Release);
            self.shared.underruns.store(0, Ordering::Release);
            let mut enqueued = false;
            for &buffer_ptr in &self.buffers {
                if buffer_ptr.is_null() {
                    self.abort_start(enqueued);
                    return;
                }
                // SAFETY: Queue is stopped, so `buffer_ptr` is exclusively
                // owned here until `AudioQueueEnqueueBuffer`.
                let buf = unsafe { &mut *buffer_ptr };
                if fill_audio_queue_buffer(buf, &self.shared.ring).is_none() {
                    self.abort_start(enqueued);
                    return;
                }
                let status =
                    unsafe { AudioQueueEnqueueBuffer(self.queue, buffer_ptr, 0, ptr::null()) };
                if status != 0 {
                    self.abort_start(enqueued);
                    return;
                }
                enqueued = true;
            }
            self.shared.stopping.store(false, Ordering::Release);
            let status = unsafe { AudioQueueStart(self.queue, ptr::null()) };
            if status != 0 {
                self.abort_start(true);
                return;
            }
            self.running = true;
        }

        fn abort_start(&mut self, flush_queue: bool) {
            self.shared.stopping.store(true, Ordering::Release);
            self.running = false;
            self.failed = true;
            if !flush_queue {
                let _ = self.shared.ring.try_reset();
                return;
            }
            let status = unsafe { AudioQueueStop(self.queue, 1) };
            if status == 0 {
                let _ = self.shared.ring.try_reset();
            }
        }
    }

    impl Drop for Output {
        fn drop(&mut self) {
            if self.queue.is_null() {
                return;
            }
            let queue = self.queue;
            let cb_user_data = self.cb_user_data;
            self.queue = ptr::null_mut();
            self.buffers = [ptr::null_mut(); BUFFER_COUNT];
            self.running = false;
            self.failed = true;
            // SAFETY: `queue` is owned exclusively by `self` and `cb_user_data`
            // is the leaked `Arc<Shared>` clone for its callback. `dispose_queue`
            // stops and disposes the queue first and only reclaims `cb_user_data`
            // when `AudioQueueDispose(..., true)` returns `noErr`.
            if unsafe { dispose_queue(queue, &self.shared, cb_user_data) } {
                self.cb_user_data = ptr::null_mut();
            }
        }
    }

    /// Stop and synchronously dispose `queue`, reclaiming `cb_user_data` only if
    /// `queue` was null or `AudioQueueDispose(..., true)` returned `noErr`.
    ///
    /// # Safety
    /// - `queue` must be null or a valid `AudioQueueRef` not yet disposed.
    /// - `cb_user_data` must be null or a raw pointer from `Arc::into_raw` for
    ///   `Shared` that has not yet been reclaimed.
    unsafe fn dispose_queue(
        queue: AudioQueueRef,
        shared: &Shared,
        cb_user_data: *mut c_void,
    ) -> bool {
        shared.stopping.store(true, Ordering::Release);
        let disposed = if queue.is_null() {
            true
        } else {
            let _ = AudioQueueStop(queue, 1);
            AudioQueueDispose(queue, 1) == 0
        };
        if disposed && !cb_user_data.is_null() {
            drop(Arc::from_raw(cb_user_data as *const Shared));
        }
        disposed
    }

    fn fill_audio_queue_buffer(buf: &mut AudioQueueBuffer, ring: &Ring) -> Option<bool> {
        let capacity_bytes = buf.m_audio_data_bytes_capacity as usize;
        let max_frames = capacity_bytes / FRAME_BYTES;
        if buf.m_audio_data.is_null()
            || max_frames == 0
            || (buf.m_audio_data as usize) % std::mem::align_of::<f32>() != 0
        {
            return None;
        }
        let frames = max_frames.min(BUFFER_FRAMES);
        let sample_count = frames * CHANNELS;
        // SAFETY: Caller has exclusive access to `buf.m_audio_data` for at
        // least `capacity_bytes >= frames * FRAME_BYTES` bytes, and alignment
        // was verified above.
        let out =
            unsafe { std::slice::from_raw_parts_mut(buf.m_audio_data as *mut f32, sample_count) };
        let read = ring.try_pop_frames(out)?;
        let underran = read < frames;
        if underran {
            out[read * CHANNELS..].fill(0.0);
        }
        buf.m_audio_data_byte_size = (frames * FRAME_BYTES) as u32;
        buf.m_packet_description_count = 0;
        Some(underran)
    }

    extern "C" fn output_callback(
        user_data: *mut c_void,
        queue: AudioQueueRef,
        buffer: AudioQueueBufferRef,
    ) {
        if user_data.is_null() || queue.is_null() || buffer.is_null() {
            return;
        }
        // SAFETY: `user_data` points to a leaked `Arc<Shared>` kept alive until
        // after `AudioQueueDispose(..., true)` returns noErr.
        let shared = unsafe { &*(user_data as *const Shared) };
        if shared.stopping.load(Ordering::Acquire) || shared.last_error.load(Ordering::Acquire) != 0
        {
            return;
        }
        // SAFETY: `buffer` is owned by this callback invocation until
        // `AudioQueueEnqueueBuffer` returns ownership to AudioQueue.
        let buf = unsafe { &mut *buffer };
        match fill_audio_queue_buffer(buf, &shared.ring) {
            Some(true) => {
                shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
            Some(false) => {}
            None => {
                if !shared.stopping.load(Ordering::Acquire) {
                    shared.last_error.store(PARAM_ERR, Ordering::Release);
                }
                return;
            }
        }
        if shared.stopping.load(Ordering::Acquire) {
            return;
        }
        let status = unsafe { AudioQueueEnqueueBuffer(queue, buffer, 0, ptr::null()) };
        if status != 0 && !shared.stopping.load(Ordering::Acquire) {
            shared.last_error.store(status, Ordering::Release);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn abi_layouts_match_audiotoolbox() {
            assert_eq!(std::mem::size_of::<AudioStreamBasicDescription>(), 40);
            assert_eq!(std::mem::align_of::<AudioStreamBasicDescription>(), 8);
            #[cfg(target_pointer_width = "64")]
            {
                assert_eq!(std::mem::size_of::<AudioQueueBuffer>(), 56);
                assert_eq!(std::mem::align_of::<AudioQueueBuffer>(), 8);
            }
        }

        #[test]
        fn fill_buffer_copies_and_zero_pads_underrun() {
            let ring = Ring::new(16);
            assert_eq!(ring.push_frames(&[0.25, -0.25, 0.5, -0.5]), 2);
            let mut storage = [1.0f32; 8];
            let mut buf = AudioQueueBuffer {
                m_audio_data_bytes_capacity: (storage.len() * std::mem::size_of::<f32>()) as u32,
                m_audio_data: storage.as_mut_ptr() as *mut c_void,
                m_audio_data_byte_size: 0,
                m_user_data: ptr::null_mut(),
                m_packet_description_capacity: 0,
                m_packet_descriptions: ptr::null_mut(),
                m_packet_description_count: 9,
            };
            assert_eq!(fill_audio_queue_buffer(&mut buf, &ring), Some(true));
            assert_eq!(buf.m_audio_data_byte_size, 32);
            assert_eq!(buf.m_packet_description_count, 0);
            assert_eq!(storage, [0.25, -0.25, 0.5, -0.5, 0.0, 0.0, 0.0, 0.0]);
        }

        #[test]
        fn fill_buffer_rejects_null_or_zero_capacity() {
            let ring = Ring::new(8);
            let mut buf = AudioQueueBuffer {
                m_audio_data_bytes_capacity: 0,
                m_audio_data: ptr::null_mut(),
                m_audio_data_byte_size: 0,
                m_user_data: ptr::null_mut(),
                m_packet_description_capacity: 0,
                m_packet_descriptions: ptr::null_mut(),
                m_packet_description_count: 0,
            };
            assert_eq!(fill_audio_queue_buffer(&mut buf, &ring), None);
        }
    }
}

#[cfg(target_vendor = "apple")]
pub use platform::Output;

#[cfg(not(target_vendor = "apple"))]
/// Placeholder output for non-macOS targets; [`Output::open`] always returns `Err`.
pub struct Output;

#[cfg(not(target_vendor = "apple"))]
impl Output {
    pub fn open() -> Result<Self, String> {
        Err("AudioQueue output is only supported on macOS".into())
    }

    pub fn pump(&mut self, _mixer: &mut crate::audio::Mixer, _muted: bool) {}

    pub fn stop(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::ring::Ring;
    use super::{
        BUFFER_COUNT, BUFFER_FRAMES, INITIAL_TARGET_FRAMES, MAX_TARGET_FRAMES, RING_FRAMES,
    };

    #[test]
    fn buffer_constants_fit_ring() {
        assert!(RING_FRAMES.is_power_of_two());
        assert!(INITIAL_TARGET_FRAMES <= MAX_TARGET_FRAMES);
        assert!(BUFFER_COUNT * BUFFER_FRAMES + MAX_TARGET_FRAMES <= RING_FRAMES);
    }

    #[test]
    fn ring_pushes_wraps_and_pops_stereo_frames() {
        let ring = Ring::new(4);
        assert_eq!(ring.available_frames(), 0);
        assert_eq!(ring.push_frames(&[1.0, -1.0, 2.0, -2.0, 3.0, -3.0]), 3);
        assert_eq!(ring.available_frames(), 3);

        let mut out = [0.0f32; 4];
        assert_eq!(ring.try_pop_frames(&mut out), Some(2));
        assert_eq!(out, [1.0, -1.0, 2.0, -2.0]);
        assert_eq!(ring.available_frames(), 1);

        // Push across the wrap boundary; capacity is 4 so only 3 frames fit.
        assert_eq!(
            ring.push_frames(&[4.0, -4.0, 5.0, -5.0, 6.0, -6.0, 7.0, -7.0]),
            3
        );
        assert_eq!(ring.available_frames(), 4);

        let mut full = [0.0f32; 10];
        assert_eq!(ring.try_pop_frames(&mut full), Some(4));
        assert_eq!(&full[..8], &[3.0, -3.0, 4.0, -4.0, 5.0, -5.0, 6.0, -6.0]);
        assert_eq!(ring.available_frames(), 0);
    }

    #[test]
    fn ring_reset_clears_available_frames() {
        let ring = Ring::new(8);
        assert_eq!(ring.push_frames(&[0.5, -0.5, 0.25, -0.25]), 2);
        assert_eq!(ring.available_frames(), 2);
        assert!(ring.try_reset());
        assert_eq!(ring.available_frames(), 0);
        let mut out = [9.0f32; 4];
        assert_eq!(ring.try_pop_frames(&mut out), Some(0));
        assert_eq!(out, [9.0; 4]);
    }
}

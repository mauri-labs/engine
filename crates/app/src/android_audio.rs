//! Android AAudio stereo PCM output for [`crate::audio::Mixer`].
//!
//! Renders interleaved 48 kHz stereo `f32` PCM with nonblocking write-mode
//! AAudio (API 26). No data callbacks, threads, polling, or extra crates.

const CHANNELS: usize = 2;
const SAMPLE_RATE: i32 = 48_000;
const QUEUE_FRAMES: usize = 4_096;
const TARGET_FRAMES: usize = 2_048;
const RENDER_CHUNK_FRAMES: usize = 1_024;
const WRITE_FRAMES: usize = 2_048;
/// `AAUDIO_ERROR_DISCONNECTED` from the AAudio NDK headers.
const ERROR_DISCONNECTED: i32 = -899;

/// Bounded interleaved stereo queue used by the platform writer.
/// Tests compile this on every target.
mod queue {
    use super::CHANNELS;

    pub(super) struct Queue {
        samples: Vec<f32>,
        cap_frames: usize,
        head: usize,
        len_frames: usize,
    }

    impl Queue {
        pub(super) fn new(cap_frames: usize) -> Self {
            assert!(cap_frames > 0);
            Self {
                samples: vec![0.0; cap_frames.saturating_mul(CHANNELS)],
                cap_frames,
                head: 0,
                len_frames: 0,
            }
        }

        pub(super) fn frames(&self) -> usize {
            self.len_frames
        }

        pub(super) fn free_frames(&self) -> usize {
            self.cap_frames.saturating_sub(self.len_frames)
        }

        /// Push interleaved stereo frames up to remaining capacity.
        pub(super) fn push_frames(&mut self, input: &[f32]) -> usize {
            let in_frames = input.len() / CHANNELS;
            let count = in_frames.min(self.free_frames());
            if count == 0 {
                return 0;
            }
            let start = (self.head + self.len_frames) % self.cap_frames;
            let first = count.min(self.cap_frames - start);
            let second = count - first;
            let first_samples = first.saturating_mul(CHANNELS);
            self.samples[start * CHANNELS..start * CHANNELS + first_samples]
                .copy_from_slice(&input[..first_samples]);
            if second > 0 {
                let second_samples = second.saturating_mul(CHANNELS);
                self.samples[..second_samples]
                    .copy_from_slice(&input[first_samples..first_samples + second_samples]);
            }
            self.len_frames += count;
            count
        }

        /// Copy queued frames into `output` without consuming them.
        pub(super) fn copy_frames(&self, output: &mut [f32]) -> usize {
            let count = (output.len() / CHANNELS).min(self.len_frames);
            if count == 0 {
                return 0;
            }
            let first = count.min(self.cap_frames - self.head);
            let second = count - first;
            let first_samples = first.saturating_mul(CHANNELS);
            output[..first_samples].copy_from_slice(
                &self.samples[self.head * CHANNELS..self.head * CHANNELS + first_samples],
            );
            if second > 0 {
                let second_samples = second.saturating_mul(CHANNELS);
                output[first_samples..first_samples + second_samples]
                    .copy_from_slice(&self.samples[..second_samples]);
            }
            count
        }

        pub(super) fn consume_frames(&mut self, frames: usize) {
            let drop = frames.min(self.len_frames);
            self.head = (self.head + drop) % self.cap_frames;
            self.len_frames -= drop;
        }

        pub(super) fn clear(&mut self) {
            self.head = 0;
            self.len_frames = 0;
        }
    }

    /// Interpret a nonblocking `AAudioStream_write` result.
    ///
    /// A negative code or a count above `available` fails closed. Zero and
    /// partial counts are kept so the next pump can retry the remainder.
    pub(super) fn apply_write(available: usize, written: i32) -> Result<usize, i32> {
        if written < 0 {
            return Err(written);
        }
        let count = written as usize;
        if count > available {
            return Err(-1);
        }
        Ok(count)
    }
}

/// Host-independent playback state. Device I/O stays behind [`driver::Device`].
mod driver {
    use super::queue::{apply_write, Queue};
    use super::{
        CHANNELS, ERROR_DISCONNECTED, QUEUE_FRAMES, RENDER_CHUNK_FRAMES, TARGET_FRAMES,
        WRITE_FRAMES,
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Phase {
        Closed,
        Ready,
        Running,
        Failed,
    }

    pub(super) trait Device {
        fn is_open(&self) -> bool;
        fn open(&mut self) -> Result<(), i32>;
        fn start(&mut self) -> Result<(), i32>;
        fn write(&mut self, pcm: &[f32], frames: usize) -> i32;
        fn close(&mut self);
    }

    pub(super) struct Engine {
        queue: Queue,
        scratch: Vec<f32>,
        phase: Phase,
        reconnecting: bool,
    }

    impl Engine {
        pub(super) fn new() -> Self {
            Self {
                queue: Queue::new(QUEUE_FRAMES),
                scratch: vec![0.0f32; WRITE_FRAMES.max(RENDER_CHUNK_FRAMES) * CHANNELS],
                phase: Phase::Closed,
                reconnecting: false,
            }
        }

        pub(super) fn mark_ready(&mut self) {
            if self.phase != Phase::Failed {
                self.phase = Phase::Ready;
            }
        }

        pub(super) fn phase(&self) -> Phase {
            self.phase
        }

        #[cfg(test)]
        pub(super) fn queued_frames(&self) -> usize {
            self.queue.frames()
        }

        /// Fill the bounded queue from `mixer` and issue one nonblocking write.
        /// At most one open and one start run in a single call.
        pub(super) fn pump<D: Device>(
            &mut self,
            device: &mut D,
            mixer: &mut crate::audio::Mixer,
            muted: bool,
        ) {
            if self.phase == Phase::Failed {
                return;
            }
            if muted {
                self.stop(device);
                return;
            }
            if !device.is_open() {
                match device.open() {
                    Ok(()) => self.phase = Phase::Ready,
                    Err(_) => {
                        // Wait for the next lifecycle event, never retry at frame rate.
                        self.fail_closed(device);
                        return;
                    }
                }
            } else if self.phase == Phase::Closed {
                self.phase = Phase::Ready;
            }
            if self.phase != Phase::Running {
                match device.start() {
                    Ok(()) => self.phase = Phase::Running,
                    Err(code) if code == ERROR_DISCONNECTED => {
                        self.halt_recoverable(device);
                        return;
                    }
                    Err(_) => {
                        self.fail_closed(device);
                        return;
                    }
                }
            }
            self.fill_queue(mixer);
            match self.write_once(device) {
                Ok(_) => self.reconnecting = false,
                Err(code) if code == ERROR_DISCONNECTED => self.halt_recoverable(device),
                Err(_) => self.fail_closed(device),
            }
        }

        pub(super) fn stop<D: Device>(&mut self, device: &mut D) {
            device.close();
            self.queue.clear();
            self.phase = Phase::Closed;
            self.reconnecting = false;
        }

        fn fail_closed<D: Device>(&mut self, device: &mut D) {
            self.phase = Phase::Failed;
            device.close();
            self.queue.clear();
        }

        fn halt_recoverable<D: Device>(&mut self, device: &mut D) {
            device.close();
            self.queue.clear();
            self.phase = if self.reconnecting {
                Phase::Failed
            } else {
                Phase::Closed
            };
            self.reconnecting = true;
        }

        fn fill_queue(&mut self, mixer: &mut crate::audio::Mixer) {
            let mut remaining = TARGET_FRAMES.saturating_sub(self.queue.frames());
            remaining = remaining.min(self.queue.free_frames());
            remaining = remaining.min(TARGET_FRAMES);
            while remaining > 0 {
                let chunk = remaining.min(RENDER_CHUNK_FRAMES);
                let samples = chunk.saturating_mul(CHANNELS);
                mixer.render(&mut self.scratch[..samples]);
                let pushed = self.queue.push_frames(&self.scratch[..samples]);
                if pushed < chunk {
                    break;
                }
                remaining -= pushed;
            }
        }

        /// One nonblocking write. Partial writes stay queued.
        fn write_once<D: Device>(&mut self, device: &mut D) -> Result<usize, i32> {
            let available = self.queue.frames().min(WRITE_FRAMES);
            if available == 0 {
                return Ok(0);
            }
            let samples = available.saturating_mul(CHANNELS);
            let copied = self.queue.copy_frames(&mut self.scratch[..samples]);
            if copied != available {
                return Err(-1);
            }
            let written = device.write(&self.scratch[..samples], available);
            match apply_write(available, written) {
                Ok(count) => {
                    self.queue.consume_frames(count);
                    Ok(count)
                }
                Err(code) => Err(code),
            }
        }
    }
}

#[cfg(target_os = "android")]
mod platform {
    use super::driver::{Device, Engine};
    use super::{CHANNELS, QUEUE_FRAMES, SAMPLE_RATE};
    use std::ffi::c_void;
    use std::ptr;

    const AAUDIO_OK: i32 = 0;
    const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
    const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
    const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
    const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
    const WRITE_TIMEOUT_NS: i64 = 0;
    enum OpaqueAAudioStream {}
    enum OpaqueAAudioStreamBuilder {}

    type AAudioStream = OpaqueAAudioStream;
    type AAudioStreamBuilder = OpaqueAAudioStreamBuilder;
    type AAudioResult = i32;
    type AAudioFormat = i32;
    #[link(name = "aaudio")]
    extern "C" {
        fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> AAudioResult;
        fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> AAudioResult;
        fn AAudioStreamBuilder_setDirection(builder: *mut AAudioStreamBuilder, direction: i32);
        fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: AAudioFormat);
        fn AAudioStreamBuilder_setChannelCount(builder: *mut AAudioStreamBuilder, count: i32);
        fn AAudioStreamBuilder_setSampleRate(builder: *mut AAudioStreamBuilder, rate: i32);
        fn AAudioStreamBuilder_setSharingMode(builder: *mut AAudioStreamBuilder, mode: i32);
        fn AAudioStreamBuilder_setPerformanceMode(builder: *mut AAudioStreamBuilder, mode: i32);
        fn AAudioStreamBuilder_setBufferCapacityInFrames(
            builder: *mut AAudioStreamBuilder,
            frames: i32,
        );
        fn AAudioStreamBuilder_openStream(
            builder: *mut AAudioStreamBuilder,
            stream: *mut *mut AAudioStream,
        ) -> AAudioResult;
        fn AAudioStream_close(stream: *mut AAudioStream) -> AAudioResult;
        fn AAudioStream_requestStart(stream: *mut AAudioStream) -> AAudioResult;
        fn AAudioStream_requestStop(stream: *mut AAudioStream) -> AAudioResult;
        fn AAudioStream_write(
            stream: *mut AAudioStream,
            buffer: *const c_void,
            frames: i32,
            timeout_ns: i64,
        ) -> AAudioResult;
        fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getChannelCount(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getFormat(stream: *mut AAudioStream) -> AAudioFormat;
    }

    /// Exclusive builder ownership. Drop deletes the native object once.
    struct Builder {
        raw: *mut AAudioStreamBuilder,
    }

    impl Builder {
        fn create() -> Result<Self, String> {
            let mut raw = ptr::null_mut();
            // SAFETY: `raw` is a valid out-pointer. AAudio owns the builder
            // until `AAudioStreamBuilder_delete`.
            let created = unsafe { AAudio_createStreamBuilder(&mut raw) };
            if created != AAUDIO_OK {
                if !raw.is_null() {
                    // SAFETY: AAudio returned a builder despite the error.
                    unsafe {
                        let _ = AAudioStreamBuilder_delete(raw);
                    }
                }
                return Err(format!("AAudio_createStreamBuilder failed with {created}"));
            }
            if raw.is_null() {
                return Err("AAudio_createStreamBuilder returned a null builder".into());
            }
            Ok(Self { raw })
        }
    }

    impl Drop for Builder {
        fn drop(&mut self) {
            if self.raw.is_null() {
                return;
            }
            let raw = self.raw;
            self.raw = ptr::null_mut();
            // SAFETY: `raw` is the unique builder from `create` and is not
            // used after this delete.
            unsafe {
                let _ = AAudioStreamBuilder_delete(raw);
            }
        }
    }

    /// Exclusive AAudio output stream. The pointer is never aliased.
    struct NativeDevice {
        stream: *mut AAudioStream,
    }

    impl NativeDevice {
        fn closed() -> Self {
            Self {
                stream: ptr::null_mut(),
            }
        }

        fn open_stream(&mut self) -> Result<(), String> {
            self.try_open().map_err(|(_, message)| message)
        }

        fn try_open(&mut self) -> Result<(), (i32, String)> {
            self.close();
            let builder = Builder::create().map_err(|message| (-1, message))?;
            // SAFETY: `builder.raw` is the live unique builder. Setters only
            // store configuration on that object.
            unsafe {
                AAudioStreamBuilder_setDirection(builder.raw, AAUDIO_DIRECTION_OUTPUT);
                AAudioStreamBuilder_setFormat(builder.raw, AAUDIO_FORMAT_PCM_FLOAT);
                AAudioStreamBuilder_setChannelCount(builder.raw, CHANNELS as i32);
                AAudioStreamBuilder_setSampleRate(builder.raw, SAMPLE_RATE);
                AAudioStreamBuilder_setSharingMode(builder.raw, AAUDIO_SHARING_MODE_SHARED);
                AAudioStreamBuilder_setPerformanceMode(
                    builder.raw,
                    AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                );
                AAudioStreamBuilder_setBufferCapacityInFrames(builder.raw, QUEUE_FRAMES as i32);
            }

            let mut stream = ptr::null_mut();
            // SAFETY: `builder.raw` is live and `stream` is a valid out-pointer.
            let opened = unsafe { AAudioStreamBuilder_openStream(builder.raw, &mut stream) };
            drop(builder);
            if opened != AAUDIO_OK || stream.is_null() {
                close_raw(stream);
                return Err((
                    opened,
                    format!("AAudioStreamBuilder_openStream failed with {opened}"),
                ));
            }

            // SAFETY: `stream` is the unique handle just opened.
            let rate = unsafe { AAudioStream_getSampleRate(stream) };
            let channels = unsafe { AAudioStream_getChannelCount(stream) };
            let format = unsafe { AAudioStream_getFormat(stream) };
            if rate != SAMPLE_RATE
                || channels != CHANNELS as i32
                || format != AAUDIO_FORMAT_PCM_FLOAT
            {
                close_raw(stream);
                return Err((
                    -1,
                    format!(
                        "AAudio stream format {rate} Hz {channels} ch format {format} is not 48 kHz stereo f32"
                    ),
                ));
            }

            self.stream = stream;
            Ok(())
        }
    }

    impl Device for NativeDevice {
        fn is_open(&self) -> bool {
            !self.stream.is_null()
        }

        fn open(&mut self) -> Result<(), i32> {
            self.try_open().map_err(|(code, _)| code)
        }

        fn start(&mut self) -> Result<(), i32> {
            if self.stream.is_null() {
                return Err(-1);
            }
            // SAFETY: `self.stream` is the unique open handle owned here.
            let started = unsafe { AAudioStream_requestStart(self.stream) };
            if started == AAUDIO_OK {
                Ok(())
            } else {
                Err(started)
            }
        }

        fn write(&mut self, pcm: &[f32], frames: usize) -> i32 {
            if self.stream.is_null() || frames == 0 {
                return 0;
            }
            let samples = frames.saturating_mul(CHANNELS);
            if pcm.len() < samples {
                return -1;
            }
            // SAFETY: `self.stream` is live, `pcm` holds `frames` stereo
            // samples, and timeout 0 keeps the call nonblocking. AAudio copies
            // the bytes before returning.
            unsafe {
                AAudioStream_write(
                    self.stream,
                    pcm.as_ptr() as *const c_void,
                    frames as i32,
                    WRITE_TIMEOUT_NS,
                )
            }
        }

        fn close(&mut self) {
            let stream = self.stream;
            self.stream = ptr::null_mut();
            close_raw(stream);
        }
    }

    impl Drop for NativeDevice {
        fn drop(&mut self) {
            self.close();
        }
    }

    fn close_raw(stream: *mut AAudioStream) {
        if stream.is_null() {
            return;
        }
        // SAFETY: the caller transferred unique ownership of `stream` and
        // will not use the pointer again. Close is invoked off the realtime
        // callback path; this adapter installs no callbacks.
        unsafe {
            let _ = AAudioStream_requestStop(stream);
            let _ = AAudioStream_close(stream);
        }
    }

    /// Reusable Android AAudio stereo output stream for `crate::audio::Mixer`.
    pub struct Output {
        device: NativeDevice,
        engine: Engine,
    }

    impl Output {
        /// Open a 48 kHz interleaved stereo `f32` AAudio output stream.
        ///
        /// Playback starts lazily on the first non-muted [`Self::pump`] call.
        pub fn open() -> Result<Self, String> {
            let mut device = NativeDevice::closed();
            device.open_stream()?;
            let mut engine = Engine::new();
            engine.mark_ready();
            Ok(Self { device, engine })
        }

        /// Fill the bounded queue from `mixer` and issue one nonblocking write.
        pub(crate) fn running(&self) -> bool {
            self.engine.phase() == super::driver::Phase::Running
        }

        /// Call once per redraw. Stops and flushes queued sound when `muted`.
        pub fn pump(&mut self, mixer: &mut crate::audio::Mixer, muted: bool) {
            self.engine.pump(&mut self.device, mixer, muted);
        }

        /// Release the stream and flush queued sound. The next unmuted
        /// [`Self::pump`] opens a fresh output.
        pub fn stop(&mut self) {
            self.engine.stop(&mut self.device);
        }
    }
}

#[cfg(target_os = "android")]
pub use platform::Output;

#[cfg(test)]
mod tests {
    use super::driver::{Device, Engine, Phase};
    use super::queue::{apply_write, Queue};
    use super::{
        CHANNELS, ERROR_DISCONNECTED, QUEUE_FRAMES, RENDER_CHUNK_FRAMES, SAMPLE_RATE,
        TARGET_FRAMES, WRITE_FRAMES,
    };

    struct FakeDevice {
        open: bool,
        opens: usize,
        starts: usize,
        writes: Vec<usize>,
        closes: usize,
        write_result: i32,
        open_error: Option<i32>,
        start_error: Option<i32>,
    }

    impl FakeDevice {
        fn new() -> Self {
            Self {
                open: false,
                opens: 0,
                starts: 0,
                writes: Vec::new(),
                closes: 0,
                write_result: WRITE_FRAMES as i32,
                open_error: None,
                start_error: None,
            }
        }
    }

    impl Device for FakeDevice {
        fn is_open(&self) -> bool {
            self.open
        }

        fn open(&mut self) -> Result<(), i32> {
            self.opens += 1;
            if let Some(code) = self.open_error {
                return Err(code);
            }
            self.open = true;
            Ok(())
        }

        fn start(&mut self) -> Result<(), i32> {
            self.starts += 1;
            if let Some(code) = self.start_error {
                return Err(code);
            }
            if !self.open {
                return Err(-1);
            }
            Ok(())
        }

        fn write(&mut self, pcm: &[f32], frames: usize) -> i32 {
            assert!(self.open);
            assert_eq!(pcm.len(), frames.saturating_mul(CHANNELS));
            self.writes.push(frames);
            if self.write_result < 0 {
                self.write_result
            } else {
                (self.write_result as usize).min(frames) as i32
            }
        }

        fn close(&mut self) {
            if self.open {
                self.closes += 1;
            }
            self.open = false;
        }
    }

    #[test]
    fn queue_constants_fit_bound() {
        assert_eq!(SAMPLE_RATE, 48_000);
        assert_eq!(CHANNELS, 2);
        assert!(RENDER_CHUNK_FRAMES <= TARGET_FRAMES);
        assert!(TARGET_FRAMES <= QUEUE_FRAMES);
        assert!(WRITE_FRAMES <= QUEUE_FRAMES);
    }

    #[test]
    fn queue_push_is_bounded_and_preserves_order() {
        let mut queue = Queue::new(4);
        assert_eq!(queue.frames(), 0);
        assert_eq!(queue.push_frames(&[1.0, -1.0, 2.0, -2.0, 3.0, -3.0]), 3);
        assert_eq!(queue.frames(), 3);
        assert_eq!(queue.push_frames(&[4.0, -4.0, 5.0, -5.0, 6.0, -6.0]), 1);
        assert_eq!(queue.frames(), 4);
        assert_eq!(queue.free_frames(), 0);
        assert_eq!(queue.push_frames(&[7.0, -7.0]), 0);

        let mut out = [0.0f32; 8];
        assert_eq!(queue.copy_frames(&mut out), 4);
        assert_eq!(out, [1.0, -1.0, 2.0, -2.0, 3.0, -3.0, 4.0, -4.0]);
    }

    #[test]
    fn queue_wraps_without_exceeding_capacity() {
        let mut queue = Queue::new(4);
        assert_eq!(queue.push_frames(&[1.0, -1.0, 2.0, -2.0, 3.0, -3.0]), 3);
        queue.consume_frames(2);
        assert_eq!(
            queue.push_frames(&[4.0, -4.0, 5.0, -5.0, 6.0, -6.0, 7.0, -7.0]),
            3
        );
        assert_eq!(queue.frames(), 4);
        assert_eq!(queue.free_frames(), 0);
        assert_eq!(queue.push_frames(&[8.0, -8.0]), 0);

        let mut out = [0.0f32; 8];
        assert_eq!(queue.copy_frames(&mut out), 4);
        assert_eq!(out, [3.0, -3.0, 4.0, -4.0, 5.0, -5.0, 6.0, -6.0]);
    }

    #[test]
    fn queue_ignores_odd_trailing_sample() {
        let mut queue = Queue::new(2);
        assert_eq!(queue.push_frames(&[1.0, -1.0, 0.5]), 1);
        assert_eq!(queue.frames(), 1);
        assert_eq!(queue.push_frames(&[2.0]), 0);
        assert_eq!(queue.frames(), 1);
    }

    #[test]
    fn partial_write_keeps_unwritten_frames() {
        let mut queue = Queue::new(8);
        assert_eq!(
            queue.push_frames(&[1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0]),
            4
        );
        let consumed = apply_write(queue.frames(), 2).expect("partial write");
        queue.consume_frames(consumed);
        assert_eq!(queue.frames(), 2);

        let mut out = [0.0f32; 4];
        assert_eq!(queue.copy_frames(&mut out), 2);
        assert_eq!(out, [3.0, 3.0, 4.0, 4.0]);
    }

    #[test]
    fn zero_write_keeps_queued_frames() {
        let mut queue = Queue::new(4);
        assert_eq!(queue.push_frames(&[0.5, -0.5, 0.25, -0.25]), 2);
        let consumed = apply_write(queue.frames(), 0).expect("zero write");
        assert_eq!(consumed, 0);
        queue.consume_frames(consumed);
        assert_eq!(queue.frames(), 2);
    }

    #[test]
    fn write_errors_fail_closed() {
        assert_eq!(apply_write(4, ERROR_DISCONNECTED), Err(ERROR_DISCONNECTED));
        assert_eq!(apply_write(2, 3), Err(-1));
        assert_eq!(apply_write(4, 4), Ok(4));
    }

    #[test]
    fn queue_clear_drops_queued_sound() {
        let mut queue = Queue::new(4);
        assert_eq!(queue.push_frames(&[0.5, -0.5, 0.25, -0.25]), 2);
        queue.clear();
        assert_eq!(queue.frames(), 0);
        let mut out = [9.0f32; 4];
        assert_eq!(queue.copy_frames(&mut out), 0);
        assert_eq!(out, [9.0; 4]);
    }

    #[test]
    fn pump_opens_starts_and_writes_a_bounded_chunk() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Running);
        assert_eq!(device.opens, 1);
        assert_eq!(device.starts, 1);
        assert_eq!(device.writes, vec![TARGET_FRAMES]);
        assert!(device.writes[0] <= WRITE_FRAMES);
        assert_eq!(engine.queued_frames(), 0);
    }

    #[test]
    fn mute_then_unmute_reopens_once_per_pump() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        engine.pump(&mut device, &mut mixer, false);
        engine.pump(&mut device, &mut mixer, true);
        assert_eq!(engine.phase(), Phase::Closed);
        assert!(!device.open);
        assert_eq!(engine.queued_frames(), 0);
        assert_eq!(device.writes.len(), 1);

        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Running);
        assert_eq!(device.opens, 2);
        assert_eq!(device.writes.len(), 2);
    }

    #[test]
    fn stop_then_pump_reopens_output() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        engine.pump(&mut device, &mut mixer, false);
        engine.stop(&mut device);
        assert_eq!(engine.phase(), Phase::Closed);
        assert!(!device.open);

        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Running);
        assert_eq!(device.opens, 2);
        assert!(device.open);
    }

    #[test]
    fn disconnect_closes_and_next_pump_reopens() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        device.write_result = ERROR_DISCONNECTED;
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Closed);
        assert!(!device.open);
        assert_eq!(device.opens, 1);
        assert_eq!(device.closes, 1);
        assert_eq!(engine.queued_frames(), 0);

        device.write_result = WRITE_FRAMES as i32;
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Running);
        assert_eq!(device.opens, 2);
        assert_eq!(device.writes, vec![TARGET_FRAMES, TARGET_FRAMES]);
    }

    #[test]
    fn disconnect_does_not_reopen_in_the_same_pump() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        device.write_result = ERROR_DISCONNECTED;
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(device.opens, 1);
        assert_eq!(device.starts, 1);
        assert_eq!(device.writes.len(), 1);
    }

    #[test]
    fn hard_write_error_stays_failed() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        device.write_result = -1;
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Failed);
        assert!(!device.open);

        device.write_result = WRITE_FRAMES as i32;
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Failed);
        assert_eq!(device.opens, 1);
        assert_eq!(device.writes.len(), 1);
    }

    #[test]
    fn zero_write_keeps_queue_within_target() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        device.write_result = 0;
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.queued_frames(), TARGET_FRAMES);
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.queued_frames(), TARGET_FRAMES);
        assert!(engine.queued_frames() <= QUEUE_FRAMES);
        assert_eq!(device.writes, vec![TARGET_FRAMES, TARGET_FRAMES]);
        assert_eq!(device.opens, 1);
    }

    #[test]
    fn failed_open_waits_for_a_lifecycle_edge() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        device.open_error = Some(-1);
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Failed);
        assert_eq!(device.opens, 1);
        assert!(device.writes.is_empty());

        device.open_error = None;
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(device.opens, 1);
        engine.stop(&mut device);
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Running);
        assert_eq!(device.opens, 2);
        assert_eq!(device.writes, vec![TARGET_FRAMES]);
    }

    #[test]
    fn repeated_disconnect_does_not_keep_reopening_at_draw_rate() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        device.start_error = Some(ERROR_DISCONNECTED);
        for _ in 0..120 {
            engine.pump(&mut device, &mut mixer, false);
        }
        assert_eq!(device.opens, 2);
        assert_eq!(engine.phase(), Phase::Failed);
        assert!(!device.open);
    }

    #[test]
    fn start_disconnect_waits_for_the_next_pump() {
        let mut engine = Engine::new();
        let mut device = FakeDevice::new();
        let mut mixer = crate::audio::Mixer::default();
        device.start_error = Some(ERROR_DISCONNECTED);
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Closed);
        assert_eq!(device.opens, 1);
        assert_eq!(device.starts, 1);
        assert!(device.writes.is_empty());

        device.start_error = None;
        engine.pump(&mut device, &mut mixer, false);
        assert_eq!(engine.phase(), Phase::Running);
        assert_eq!(device.opens, 2);
        assert_eq!(device.writes, vec![TARGET_FRAMES]);
    }
}

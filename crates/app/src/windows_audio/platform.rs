use super::state::{Device, Engine, Storage, BUFFER_COUNT, CHANNELS, SAMPLE_RATE};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

const WAVE_MAPPER: u32 = u32::MAX;
const WAVE_FORMAT_PCM: u16 = 1;
const CALLBACK_FUNCTION: u32 = 0x0003_0000;
const WOM_DONE: u32 = 0x3BD;
const BITS_PER_SAMPLE: u16 = 16;

type HWaveOut = *mut c_void;
type WaveOutProc = unsafe extern "system" fn(HWaveOut, u32, usize, usize, usize);

#[allow(dead_code)]
#[repr(C, packed)]
struct WaveFormatEx {
    format_tag: u16,
    channels: u16,
    samples_per_sec: u32,
    avg_bytes_per_sec: u32,
    block_align: u16,
    bits_per_sample: u16,
    cb_size: u16,
}

#[allow(dead_code)]
#[repr(C)]
struct WaveHdr {
    data: *mut u8,
    buffer_length: u32,
    bytes_recorded: u32,
    user: usize,
    flags: u32,
    loops: u32,
    next: *mut WaveHdr,
    reserved: usize,
}

const _: () = assert!(size_of::<WaveFormatEx>() == 18);
const _: () = assert!(size_of::<WaveHdr>() == size_of::<usize>() * 4 + 16);
const HEADER_SIZE: u32 = size_of::<WaveHdr>() as u32;

#[link(name = "winmm")]
extern "system" {
    fn waveOutOpen(
        out: *mut HWaveOut,
        device: u32,
        format: *const WaveFormatEx,
        callback: usize,
        instance: usize,
        flags: u32,
    ) -> u32;
    fn waveOutPrepareHeader(handle: HWaveOut, header: *mut WaveHdr, size: u32) -> u32;
    fn waveOutUnprepareHeader(handle: HWaveOut, header: *mut WaveHdr, size: u32) -> u32;
    fn waveOutWrite(handle: HWaveOut, header: *mut WaveHdr, size: u32) -> u32;
    fn waveOutReset(handle: HWaveOut) -> u32;
    fn waveOutClose(handle: HWaveOut) -> u32;
}

fn check(code: u32) -> Result<(), u32> {
    if code == 0 {
        Ok(())
    } else {
        Err(code)
    }
}

unsafe extern "system" fn on_wave_out(
    _handle: HWaveOut,
    message: u32,
    instance: usize,
    param1: usize,
    _param2: usize,
) {
    if message != WOM_DONE || instance == 0 {
        return;
    }
    let storage = instance as *mut Storage<WaveHdr>;
    // SAFETY: `instance` is the engine storage, kept alive until
    // `waveOutClose` succeeds.
    let base = unsafe { Storage::header(storage, 0) } as usize;
    let Some(offset) = param1.checked_sub(base) else {
        return;
    };
    let stride = size_of::<WaveHdr>();
    let slot = offset / stride;
    if offset % stride == 0 && slot < BUFFER_COUNT {
        // SAFETY: as above; `DoneFlags` is only accessed atomically.
        unsafe { Storage::done(storage) }.signal(slot);
    }
}

struct WinMm {
    handle: HWaveOut,
}

impl Device for WinMm {
    type Header = WaveHdr;

    fn blank_header() -> WaveHdr {
        WaveHdr {
            data: ptr::null_mut(),
            buffer_length: 0,
            bytes_recorded: 0,
            user: 0,
            flags: 0,
            loops: 0,
            next: ptr::null_mut(),
            reserved: 0,
        }
    }

    unsafe fn bind(header: *mut WaveHdr, samples: *mut i16, len: usize, slot: usize) {
        unsafe {
            (*header).data = samples.cast();
            (*header).buffer_length = (len * size_of::<i16>()) as u32;
            (*header).user = slot;
        }
    }

    fn open(&mut self, storage: *mut Storage<WaveHdr>) -> Result<(), u32> {
        let block_align = CHANNELS as u16 * (BITS_PER_SAMPLE / 8);
        let format = WaveFormatEx {
            format_tag: WAVE_FORMAT_PCM,
            channels: CHANNELS as u16,
            samples_per_sec: SAMPLE_RATE,
            avg_bytes_per_sec: SAMPLE_RATE * u32::from(block_align),
            block_align,
            bits_per_sample: BITS_PER_SAMPLE,
            cb_size: 0,
        };
        let callback: WaveOutProc = on_wave_out;
        let mut handle = ptr::null_mut();
        // SAFETY: all pointers are valid for the call, and `storage`
        // outlives the device.
        let code = unsafe {
            waveOutOpen(
                &mut handle,
                WAVE_MAPPER,
                &format,
                callback as usize,
                storage as usize,
                CALLBACK_FUNCTION,
            )
        };
        check(code)?;
        self.handle = handle;
        Ok(())
    }

    fn prepare(&mut self, header: *mut WaveHdr) -> Result<(), u32> {
        // SAFETY: the handle is open and `header` is stable storage.
        check(unsafe { waveOutPrepareHeader(self.handle, header, HEADER_SIZE) })
    }

    fn write(&mut self, header: *mut WaveHdr) -> Result<(), u32> {
        // SAFETY: the handle is open and `header` is prepared and stable.
        check(unsafe { waveOutWrite(self.handle, header, HEADER_SIZE) })
    }

    fn reset(&mut self) -> Result<(), u32> {
        // SAFETY: the handle is open.
        check(unsafe { waveOutReset(self.handle) })
    }

    fn unprepare(&mut self, header: *mut WaveHdr) -> Result<(), u32> {
        // SAFETY: the handle is open and `header` was prepared.
        check(unsafe { waveOutUnprepareHeader(self.handle, header, HEADER_SIZE) })
    }

    fn close(&mut self) -> Result<(), u32> {
        // SAFETY: the handle is open and is not used after this call.
        let code = unsafe { waveOutClose(self.handle) };
        self.handle = ptr::null_mut();
        check(code)
    }
}

/// Reusable Windows waveOut stereo output stream for `crate::audio::Mixer`.
pub struct Output {
    engine: Engine<WinMm>,
}

impl Output {
    /// Open a 48 kHz interleaved stereo PCM16 waveOut device.
    ///
    /// Playback starts on the first unmuted [`Self::pump`] call.
    pub fn open() -> Result<Self, String> {
        let engine = Engine::open(WinMm {
            handle: ptr::null_mut(),
        })?;
        Ok(Self { engine })
    }

    /// Refill buffers returned by the driver. Call once per redraw.
    /// Stops and discards queued sound when `muted`.
    pub fn pump(&mut self, mixer: &mut crate::audio::Mixer, muted: bool) {
        self.engine.pump(mixer, muted);
    }

    /// Discard queued sound. The next unmuted [`Self::pump`] resumes.
    pub fn stop(&mut self) {
        self.engine.stop();
    }

    pub fn running(&self) -> bool {
        self.engine.running()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_layouts_match_winmm() {
        assert_eq!(size_of::<WaveFormatEx>(), 18);
        assert_eq!(size_of::<WaveHdr>(), size_of::<usize>() * 4 + 16);
    }
}

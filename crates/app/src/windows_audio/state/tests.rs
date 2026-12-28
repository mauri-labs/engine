use super::*;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct Log {
    ops: Vec<(&'static str, usize)>,
    written: Vec<(usize, usize, Vec<i16>)>,
    freed_headers: usize,
    fail_open: bool,
    fail_prepare: Option<usize>,
    fail_write: Option<usize>,
    fail_reset: bool,
    fail_unprepare: bool,
    fail_close: bool,
    sync_done: bool,
    defer_reset: bool,
}

struct Header {
    samples: *mut i16,
    len: usize,
    slot: usize,
    log: Option<Rc<RefCell<Log>>>,
}

impl Drop for Header {
    fn drop(&mut self) {
        if let Some(log) = &self.log {
            log.borrow_mut().freed_headers += 1;
        }
    }
}

struct Fake {
    log: Rc<RefCell<Log>>,
    storage: *mut Storage<Header>,
    queued: u32,
}

impl Fake {
    fn slot(header: *mut Header) -> usize {
        // SAFETY: headers come from the engine's live storage.
        unsafe { (*header).slot }
    }

    fn record(&self, op: &'static str, slot: usize) {
        self.log.borrow_mut().ops.push((op, slot));
    }
}

impl Device for Fake {
    type Header = Header;

    fn blank_header() -> Header {
        Header {
            samples: ptr::null_mut(),
            len: 0,
            slot: 0,
            log: None,
        }
    }

    unsafe fn bind(header: *mut Header, samples: *mut i16, len: usize, slot: usize) {
        unsafe {
            (*header).samples = samples;
            (*header).len = len;
            (*header).slot = slot;
        }
    }

    fn open(&mut self, storage: *mut Storage<Header>) -> Result<(), u32> {
        self.storage = storage;
        for slot in 0..BUFFER_COUNT {
            // SAFETY: storage is live and exclusively owned during open.
            unsafe { (*Storage::header(storage, slot)).log = Some(self.log.clone()) };
        }
        self.record("open", 0);
        if self.log.borrow().fail_open {
            return Err(1);
        }
        Ok(())
    }

    fn prepare(&mut self, header: *mut Header) -> Result<(), u32> {
        let slot = Self::slot(header);
        self.record("prepare", slot);
        if self.log.borrow().fail_prepare == Some(slot) {
            return Err(2);
        }
        Ok(())
    }

    fn write(&mut self, header: *mut Header) -> Result<(), u32> {
        let slot = Self::slot(header);
        self.record("write", slot);
        assert_eq!(self.queued & bit(slot), 0, "buffer written twice");
        if self.log.borrow().fail_write == Some(slot) {
            return Err(3);
        }
        // SAFETY: the engine handed this slot to the device.
        let data = unsafe { std::slice::from_raw_parts((*header).samples, (*header).len).to_vec() };
        let sync = self.log.borrow().sync_done;
        self.log
            .borrow_mut()
            .written
            .push((slot, header as usize, data));
        if sync {
            // SAFETY: storage outlives the open device.
            unsafe { Storage::done(self.storage) }.signal(slot);
        } else {
            self.queued |= bit(slot);
        }
        Ok(())
    }

    fn reset(&mut self) -> Result<(), u32> {
        self.record("reset", 0);
        let log = self.log.borrow();
        if log.fail_reset {
            return Err(4);
        }
        if log.defer_reset {
            return Ok(());
        }
        for slot in 0..BUFFER_COUNT {
            if self.queued & bit(slot) != 0 {
                // SAFETY: storage outlives the open device.
                unsafe { Storage::done(self.storage) }.signal(slot);
            }
        }
        self.queued = 0;
        Ok(())
    }

    fn unprepare(&mut self, header: *mut Header) -> Result<(), u32> {
        let slot = Self::slot(header);
        self.record("unprepare", slot);
        if self.log.borrow().fail_unprepare || self.queued & bit(slot) != 0 {
            return Err(5);
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), u32> {
        self.record("close", 0);
        if self.log.borrow().fail_close {
            return Err(6);
        }
        Ok(())
    }
}

fn setup(log: Log) -> (Rc<RefCell<Log>>, Result<Engine<Fake>, String>) {
    let log = Rc::new(RefCell::new(log));
    let engine = Engine::open(Fake {
        log: log.clone(),
        storage: ptr::null_mut(),
        queued: 0,
    });
    (log, engine)
}

fn engine() -> (Rc<RefCell<Log>>, Engine<Fake>) {
    let (log, engine) = setup(Log::default());
    (log, engine.expect("open"))
}

fn fill(engine: &mut Engine<Fake>, value: f32) {
    engine.pump_with(false, |out| out.fill(value));
}

fn complete(engine: &mut Engine<Fake>, slot: usize) {
    assert_ne!(engine.device.queued & bit(slot), 0);
    engine.device.queued &= !bit(slot);
    // SAFETY: storage is live while the engine is open.
    unsafe { Storage::done(engine.storage) }.signal(slot);
}

fn contents(engine: &Engine<Fake>, slot: usize) -> Vec<i16> {
    // SAFETY: storage is live while the engine is open.
    unsafe {
        std::slice::from_raw_parts(Storage::samples(engine.storage, slot), BUFFER_SAMPLES).to_vec()
    }
}

fn count(log: &Rc<RefCell<Log>>, op: &str) -> usize {
    log.borrow()
        .ops
        .iter()
        .filter(|(name, _)| *name == op)
        .count()
}

#[test]
fn format_and_pool_are_bounded() {
    assert_eq!(SAMPLE_RATE, 48_000);
    assert_eq!(CHANNELS, 2);
    assert_eq!(BUFFER_SAMPLES, BUFFER_FRAMES * CHANNELS);
    assert!(BUFFER_COUNT * BUFFER_FRAMES <= SAMPLE_RATE as usize / 4);
}

#[test]
fn pcm16_conversion_clamps_and_rejects_nan() {
    assert_eq!(to_pcm16(0.0), 0);
    assert_eq!(to_pcm16(1.0), i16::MAX);
    assert_eq!(to_pcm16(-1.0), -i16::MAX);
    assert_eq!(to_pcm16(4.0), i16::MAX);
    assert_eq!(to_pcm16(f32::NEG_INFINITY), -i16::MAX);
    assert_eq!(to_pcm16(f32::NAN), 0);
    assert_eq!(to_pcm16(0.5), 16384);
}

#[test]
fn driver_owns_buffers_until_done_is_signalled() {
    let (log, mut engine) = engine();
    assert!(!engine.running());
    fill(&mut engine, 0.5);
    assert!(engine.running());
    assert_eq!(log.borrow().written.len(), BUFFER_COUNT);

    fill(&mut engine, -0.5);
    assert_eq!(log.borrow().written.len(), BUFFER_COUNT);
    for slot in 0..BUFFER_COUNT {
        assert!(contents(&engine, slot).iter().all(|s| *s == to_pcm16(0.5)));
    }

    complete(&mut engine, 1);
    fill(&mut engine, -0.5);
    let log = log.borrow();
    assert_eq!(log.written.len(), BUFFER_COUNT + 1);
    let (slot, address, data) = &log.written[BUFFER_COUNT];
    assert_eq!(*slot, 1);
    assert_eq!(*address, log.written[1].1);
    assert!(data.iter().all(|s| *s == to_pcm16(-0.5)));
}

#[test]
fn done_flags_ignore_invalid_and_idle_slots() {
    let flags = DoneFlags::new();
    flags.signal(BUFFER_COUNT);
    flags.signal(usize::MAX);
    assert_eq!(flags.take(), 0);
    flags.signal(0);
    flags.signal(2);
    assert_eq!(flags.take(), bit(0) | bit(2));
    assert_eq!(flags.take(), 0);

    let (log, mut engine) = engine();
    // SAFETY: storage is live while the engine is open.
    unsafe { Storage::done(engine.storage) }.signal(0);
    fill(&mut engine, 0.25);
    assert_eq!(engine.in_flight, (1 << BUFFER_COUNT) - 1);
    fill(&mut engine, 0.25);
    assert_eq!(log.borrow().written.len(), BUFFER_COUNT);
}

#[test]
fn synchronous_completion_is_not_lost() {
    let (log, engine) = setup(Log {
        sync_done: true,
        ..Log::default()
    });
    let mut engine = engine.expect("open");
    fill(&mut engine, 0.1);
    fill(&mut engine, 0.1);
    assert_eq!(log.borrow().written.len(), BUFFER_COUNT * 2);
}

#[test]
fn stop_clears_samples_and_resume_renders_fresh_audio() {
    let (log, mut engine) = engine();
    fill(&mut engine, 0.75);
    engine.stop();
    assert!(!engine.running());
    assert_eq!(engine.in_flight, 0);
    assert!(engine.scratch.iter().all(|s| *s == 0.0));
    for slot in 0..BUFFER_COUNT {
        assert!(contents(&engine, slot).iter().all(|s| *s == 0));
    }
    engine.stop();
    assert_eq!(count(&log, "reset"), 1);

    fill(&mut engine, -0.25);
    assert!(engine.running());
    let log = log.borrow();
    assert_eq!(log.written.len(), BUFFER_COUNT * 2);
    for (_, _, data) in &log.written[BUFFER_COUNT..] {
        assert!(data.iter().all(|s| *s == to_pcm16(-0.25)));
    }
}

#[test]
fn late_completion_after_stop_keeps_buffer_driver_owned() {
    let (log, mut engine) = engine();
    fill(&mut engine, 0.5);
    log.borrow_mut().defer_reset = true;
    engine.stop();
    log.borrow_mut().defer_reset = false;
    assert_eq!(engine.in_flight, (1 << BUFFER_COUNT) - 1);

    fill(&mut engine, -0.5);
    assert_eq!(log.borrow().written.len(), BUFFER_COUNT);
    complete(&mut engine, 0);
    fill(&mut engine, -0.5);
    let log = log.borrow();
    assert_eq!(log.written.len(), BUFFER_COUNT + 1);
    assert!(log.written[BUFFER_COUNT]
        .2
        .iter()
        .all(|s| *s == to_pcm16(-0.5)));
}

#[test]
fn muted_pump_stops_and_real_mixer_renders() {
    let (log, mut engine) = engine();
    let mut mixer = crate::audio::Mixer::default();
    engine.pump(&mut mixer, false);
    assert!(engine.running());
    assert_eq!(log.borrow().written.len(), BUFFER_COUNT);
    engine.pump(&mut mixer, true);
    assert!(!engine.running());
    assert_eq!(engine.in_flight, 0);
    engine.pump(&mut mixer, false);
    assert!(engine.running());
    assert_eq!(log.borrow().written.len(), BUFFER_COUNT * 2);
}

#[test]
fn open_failure_frees_storage_without_closing() {
    let (log, engine) = setup(Log {
        fail_open: true,
        ..Log::default()
    });
    assert!(engine.is_err());
    assert_eq!(log.borrow().ops, vec![("open", 0)]);
    assert_eq!(log.borrow().freed_headers, BUFFER_COUNT);
}

#[test]
fn prepare_failure_releases_only_prepared_headers() {
    let (log, engine) = setup(Log {
        fail_prepare: Some(2),
        ..Log::default()
    });
    assert!(engine.is_err());
    let log = log.borrow();
    let unprepared: Vec<usize> = log
        .ops
        .iter()
        .filter(|(op, _)| *op == "unprepare")
        .map(|(_, slot)| *slot)
        .collect();
    assert_eq!(unprepared, vec![0, 1]);
    assert_eq!(log.ops.last(), Some(&("close", 0)));
    assert_eq!(log.freed_headers, BUFFER_COUNT);
}

#[test]
fn write_failure_tears_down_and_stays_failed() {
    let (log, engine) = setup(Log {
        fail_write: Some(1),
        ..Log::default()
    });
    let mut engine = engine.expect("open");
    fill(&mut engine, 0.5);
    assert!(!engine.running());
    assert_eq!(engine.phase, Phase::Failed);
    assert_eq!(count(&log, "close"), 1);
    assert_eq!(log.borrow().freed_headers, BUFFER_COUNT);

    log.borrow_mut().fail_write = None;
    fill(&mut engine, 0.5);
    engine.stop();
    drop(engine);
    assert_eq!(count(&log, "write"), 2);
    assert_eq!(count(&log, "close"), 1);
}

#[test]
fn reset_failure_on_stop_fails_closed_and_leaks() {
    let (log, mut engine) = engine();
    fill(&mut engine, 0.5);
    let storage = engine.storage;
    log.borrow_mut().fail_reset = true;
    engine.stop();
    assert!(!engine.running());
    assert_eq!(engine.phase, Phase::Failed);
    drop(engine);
    assert_eq!(log.borrow().freed_headers, 0);
    // SAFETY: the fake device no longer uses the leaked storage.
    drop(unsafe { Box::from_raw(storage) });
}

#[test]
fn drop_releases_storage_after_clean_teardown() {
    let (log, mut engine) = engine();
    fill(&mut engine, 0.5);
    drop(engine);
    assert_eq!(count(&log, "reset"), 1);
    assert_eq!(count(&log, "unprepare"), BUFFER_COUNT);
    assert_eq!(count(&log, "close"), 1);
    assert_eq!(log.borrow().freed_headers, BUFFER_COUNT);
}

#[test]
fn failed_teardown_never_frees_driver_memory() {
    for unprepare in [true, false] {
        let (log, mut engine) = engine();
        fill(&mut engine, 0.5);
        let storage = engine.storage;
        if unprepare {
            log.borrow_mut().fail_unprepare = true;
        } else {
            log.borrow_mut().fail_close = true;
        }
        drop(engine);
        assert_eq!(log.borrow().freed_headers, 0);
        // SAFETY: the fake device no longer uses the leaked storage.
        drop(unsafe { Box::from_raw(storage) });
    }
}

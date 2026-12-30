//! Single-threaded embedded game on a host-owned native surface.
#[cfg(target_os = "android")]
use crate::android_audio::Output;
#[cfg(target_vendor = "apple")]
use crate::macos::Output;
#[cfg(windows)]
use crate::windows_audio::Output;
use crate::{
    egui::{self, Event, Pos2, TouchPhase},
    Game, Player,
};
use std::{
    collections::BTreeMap,
    ffi::{c_char, c_void, CStr},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc,
    },
    thread::{self, JoinHandle},
};

/// Outstanding jobs plus undrained replies. Sized for a startup batch; overflow
/// is rejected so the host can retry after a drain instead of dropping work.
const ASSET_BOUND: usize = 64;
const ASSET_QUEUE_FULL: &str = "Asset queue full";
const ASSET_WORKER_STOPPED: &str = "Asset worker stopped";

struct AssetJob {
    key: String,
    raw_size: Option<usize>,
}

enum AssetPayload {
    Bytes(Result<Vec<u8>, String>),
    Root(Box<engine_render::DecodedScene>, std::time::Duration),
}

struct AssetDone {
    key: String,
    payload: AssetPayload,
}

/// One background reader. The worker holds a bundle root, channels and the
/// Swift wake pointer; it never stores a Host pointer.
struct AssetLoader {
    jobs: Option<SyncSender<AssetJob>>,
    done: Receiver<AssetDone>,
    outstanding: AtomicUsize,
    canceled: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl AssetLoader {
    fn start(root: crate::native_assets::Assets, wake: Option<extern "C" fn()>) -> Option<Self> {
        let (jobs, job_rx) = mpsc::sync_channel::<AssetJob>(ASSET_BOUND);
        let (done_tx, done) = mpsc::sync_channel::<AssetDone>(ASSET_BOUND);
        let canceled = Arc::new(AtomicBool::new(false));
        let stop = canceled.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let signal = ready.clone();
        let worker = thread::Builder::new()
            .name("mauri-mobile-assets".into())
            .spawn(move || {
                while let Ok(AssetJob { key, raw_size }) = job_rx.recv() {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let start = std::time::Instant::now();
                    let payload = match root.read(&key) {
                        Ok(bytes) => match raw_size {
                            Some(raw_size) => match crate::pages::decode_root(&bytes, raw_size) {
                                Ok(scene) => AssetPayload::Root(Box::new(scene), start.elapsed()),
                                Err(err) => AssetPayload::Bytes(Err(err)),
                            },
                            None => AssetPayload::Bytes(Ok(bytes)),
                        },
                        Err(err) => AssetPayload::Bytes(Err(err)),
                    };
                    if done_tx.send(AssetDone { key, payload }).is_err() {
                        break;
                    }
                    signal.store(true, Ordering::Release);
                    if !stop.load(Ordering::Acquire) {
                        if let Some(wake) = wake {
                            wake()
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            jobs: Some(jobs),
            done,
            outstanding: AtomicUsize::new(0),
            canceled,
            ready,
            worker: Some(worker),
        })
    }

    fn enqueue(&self, key: String, raw_size: Option<usize>) -> Result<(), String> {
        let jobs = self
            .jobs
            .as_ref()
            .ok_or_else(|| ASSET_WORKER_STOPPED.to_owned())?;
        if self.outstanding.load(Ordering::Acquire) >= ASSET_BOUND {
            return Err(ASSET_QUEUE_FULL.to_owned());
        }
        match jobs.try_send(AssetJob { key, raw_size }) {
            Ok(()) => {
                self.outstanding.fetch_add(1, Ordering::AcqRel);
                Ok(())
            }
            Err(TrySendError::Full(_)) => Err(ASSET_QUEUE_FULL.to_owned()),
            Err(TrySendError::Disconnected(_)) => Err(ASSET_WORKER_STOPPED.to_owned()),
        }
    }

    fn drain(&self) -> Vec<AssetDone> {
        if !self.ready.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        let mut done = Vec::new();
        while let Ok(item) = self.done.try_recv() {
            self.outstanding.fetch_sub(1, Ordering::AcqRel);
            done.push(item);
        }
        done
    }

    fn shutdown(&mut self) {
        self.jobs.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for AssetLoader {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Release);
        self.shutdown();
    }
}

pub struct Host {
    player: Player,
    surface: wgpu::Surface<'static>,
    root: crate::native_assets::Assets,
    save: PathBuf,
    audio: Option<Output>,
    audio_frames: u64,
    events: Vec<Event>,
    primary: Option<u64>,
    fingers: BTreeMap<u64, Pos2>,
    assets: Option<AssetLoader>,
}

impl Host {
    /// # Safety
    /// The caller owns a CAMetalLayer or an acquired ANativeWindow until close and passes two valid C strings.
    pub unsafe fn open(
        game: Box<dyn Game>,
        layer: *mut c_void,
        root: *const c_char,
        save: *const c_char,
    ) -> *mut Self {
        let root = PathBuf::from(CStr::from_ptr(root).to_string_lossy().as_ref());
        let save = PathBuf::from(CStr::from_ptr(save).to_string_lossy().as_ref());
        match Self::create(game, layer, root, save) {
            Ok(host) => Box::into_raw(Box::new(host)),
            Err(err) => {
                eprintln!("Surface initialization: {err}");
                std::ptr::null_mut()
            }
        }
    }

    /// # Safety
    /// Keep the native window alive and exclusively owned until Host drops.
    pub unsafe fn create(
        game: Box<dyn Game>,
        layer: *mut c_void,
        root: PathBuf,
        save: PathBuf,
    ) -> Result<Self, String> {
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let source = crate::native_assets::Assets::open(root, &save)?;
        unsafe { Self::attach(game, layer, source, save) }
    }

    /// Attach a previously verified package. Never resolve a path outside the catalog.
    ///
    /// # Safety
    /// Keep the native window alive and exclusively owned until Host drops.
    #[cfg(feature = "native-content")]
    pub unsafe fn installed(
        game: Box<dyn Game>,
        layer: *mut c_void,
        installed: crate::content::disk::Installed,
        save: PathBuf,
    ) -> Result<Self, String> {
        let source = crate::native_assets::Assets::Verified(Arc::new(installed));
        unsafe { Self::attach(game, layer, source, save) }
    }

    unsafe fn attach(
        game: Box<dyn Game>,
        layer: *mut c_void,
        source: crate::native_assets::Assets,
        save: PathBuf,
    ) -> Result<Self, String> {
        let (instance, surface) = unsafe { crate::render::native_surface(layer) }?;
        let renderer = pollster::block_on(crate::render::Renderer::profiled(
            &instance,
            Some(&surface),
            16,
            16,
            1,
            std::env::var("MAURI_GPU_TRACE").as_deref() == Ok("1")
                || std::env::args().any(|arg| arg == "--gpuTrace=1"),
        ))?;
        renderer.configure(&surface);
        let mut player = Player::new(game, renderer);
        player.io.touch = true;
        player.io.cores = std::thread::available_parallelism().map_or(4, |n| n.get() as u32);
        let save = save.with_extension("slots-v1.json");
        let checkpoint = engine_persistence::atomic::read(&save)?;
        player.open_saves("guest", "local", "default", checkpoint.as_deref())?;
        // Simulator launch arguments use the same --key=value convention as desktop.
        for arg in std::env::args().skip(1) {
            if let Some((key, value)) = arg.strip_prefix("--").and_then(|s| s.split_once('=')) {
                player.io.query.insert(key.into(), value.into());
            }
        }
        Ok(Self {
            player,
            surface,
            root: source,
            save,
            audio: None,
            audio_frames: 0,
            events: vec![],
            primary: None,
            fingers: BTreeMap::new(),
            assets: None,
        })
    }

    fn drain_assets(&mut self) {
        let Some(loader) = &self.assets else {
            return;
        };
        for item in loader.drain() {
            match item.payload {
                AssetPayload::Bytes(data) => self.player.io.deliver(item.key, data),
                AssetPayload::Root(scene, elapsed) => {
                    if self.player.io.query.contains_key("trace") {
                        eprintln!("scene background read + decode {:?}", elapsed);
                    }
                    if !self.player.io.finish_asset(&item.key, true) { continue; }
                    self.player.io.decoded_roots.insert(item.key, *scene);
                }
            }
        }
    }

    /// A foreground host with a continuous game tick consumes ready replies
    /// at frame boundaries. Sleeping hosts must supply an actual wake callback.
    pub fn stream_while_animating(&mut self) -> Result<(), String> {
        if self.assets.is_none() {
            self.assets =
                Some(AssetLoader::start(self.root.clone(), None).ok_or(ASSET_WORKER_STOPPED)?);
        }
        Ok(())
    }

    pub fn enable_asset_wake(&mut self, wake: extern "C" fn()) {
        if self.assets.is_none() {
            self.assets = AssetLoader::start(self.root.clone(), Some(wake));
        }
    }

    pub fn touch(&mut self, id: u64, phase: TouchPhase, pos: Pos2) {
        if phase == TouchPhase::Start {
            self.primary.get_or_insert(id);
        } else if !self.fingers.contains_key(&id) {
            return;
        }
        self.events.push(Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(id),
            phase,
            pos,
            force: None,
        });
        let end = matches!(phase, TouchPhase::End | TouchPhase::Cancel);
        if end {
            self.fingers.remove(&id);
        } else {
            self.fingers.insert(id, pos);
        }
        if self.primary == Some(id) {
            if phase == TouchPhase::Cancel {
                self.events.push(Event::PointerGone);
                self.primary = None;
                return;
            }
            self.events.push(Event::PointerMoved(pos));
            if phase != TouchPhase::Move {
                self.events.push(Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: !end,
                    modifiers: Default::default(),
                });
            }
            if end {
                self.events.push(Event::PointerGone);
                self.primary = None;
            }
        }
    }

    /// Resolve a trusted host launch before submitting the first frame.
    pub fn configure(&mut self, query: std::collections::HashMap<String, String>) {
        self.player.io.query = query;
    }

    pub fn gravity(&mut self, sample: [f32; 3]) {
        self.player.io.gravity = sample.iter().all(|n| n.is_finite()).then_some(sample);
    }

    pub fn suspend(&mut self) {
        self.player.suspend();
        self.events.clear();
        for (id, pos) in self.fingers.clone() {
            self.touch(id, TouchPhase::Cancel, pos);
        }
        self.events.push(Event::PointerGone);
        if let Some(mut out) = self.audio.take() {
            out.stop();
        }
    }

    pub fn frame(
        &mut self,
        now: f64,
        w: u32,
        h: u32,
        scale: f32,
        insets: [f32; 4],
    ) -> Result<i32, String> {
        self.frame_with_events(now, w, h, scale, insets, |_| {})
    }

    pub fn frame_with_events(
        &mut self,
        now: f64,
        w: u32,
        h: u32,
        scale: f32,
        insets: [f32; 4],
        mut on_event: impl FnMut(&serde_json::Value),
    ) -> Result<i32, String> {
        if !now.is_finite() || w == 0 || h == 0 || !scale.is_finite() || scale <= 0. {
            return Err("Invalid mobile frame".into());
        }
        let mut input = egui::RawInput::default();
        let [l, t, r, b] = insets;
        input.screen_rect = Some(egui::Rect::from_min_max(
            Pos2::new(l, t),
            Pos2::new(w as f32 / scale - r, h as f32 / scale - b),
        ));
        input.events = std::mem::take(&mut self.events);
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        self.drain_assets();
        let p = &mut self.player;
        p.io.web_pixels_per_point = Some(scale);
        let again = p.draw(&self.surface, [w, h], now, input)?;
        let io = &mut p.io;
        if std::mem::take(&mut io.confirm_content) {
            self.root.confirm()?;
        }
        io.flush_saves(&self.save)?;
        let requests = std::mem::take(&mut io.requests);
        let pending = if let Some(loader) = &self.assets {
            for key in requests {
                let raw_size = io.root_requests.remove(&key);
                match loader.enqueue(key.clone(), raw_size) {
                    Ok(()) => {}
                    Err(err) if err == ASSET_QUEUE_FULL => {
                        io.requests.push(key.clone());
                        if let Some(raw_size) = raw_size {
                            io.root_requests.insert(key, raw_size);
                        }
                    }
                    Err(err) => io.deliver(key, Err(err)),
                }
            }
            // A completion wakes the host and frees a slot for deferred work.
            false
        } else {
            let pending = !requests.is_empty();
            for key in requests {
                io.root_requests.remove(&key);
                let data = self.root.read(&key);
                io.deliver(key, data);
            }
            pending
        };
        if io.audio_active && !io.muted {
            if self.audio.is_none() {
                self.audio = Output::open().ok();
                io.muted = self.audio.is_none();
            }
            if let Some(out) = &mut self.audio {
                out.pump(&mut io.audio, false);
                if out.running() {
                    self.audio_frames = self.audio_frames.saturating_add(1);
                }
            }
        } else if let Some(mut out) = self.audio.take() {
            out.stop();
        }
        if io.query.contains_key("trace") {
            for event in &io.events {
                eprintln!("event {event}");
            }
        }
        for event in io.events.drain(..) {
            on_event(&event)
        }
        io.motion_request = false;
        Ok(i32::from(again || pending) | (i32::from(io.motion_wanted) << 1))
    }

    /// Completed GPU samples, if profiling was enabled at device creation.
    pub fn gpu_report(&mut self) -> Option<serde_json::Value> {
        self.player.renderer.gpu_report()
    }

    /// Snapshot on demand, outside the render loop. Counts SDK-owned resources,
    /// not allocations retained by the graphics or audio driver.
    pub fn resources(&self) -> serde_json::Value {
        let io = &self.player.io;
        serde_json::json!({
            "filesBytes":io.files.values().map(Vec::len).sum::<usize>(),
            "pending":io.pending.len(),
            "loader":self.assets.is_some(),
            "outstanding":self.assets.as_ref().map_or(0, |a| a.outstanding.load(Ordering::Acquire)),
            "audio":self.audio.is_some(),
            // Count host frames with a running backend, not PCM samples.
            "audioFrames":self.audio_frames,
            "renderer":self.player.renderer.stats(),
        })
    }

    /// Shut down producers before the next host is allowed to acquire input
    /// and audio. Return observed handle counts after joining the file worker.
    pub fn retire(mut self) -> serde_json::Value {
        self.stop_services();
        serde_json::json!({
            "loader":self.assets.is_some(),
            "audio":self.audio.is_some(),
        })
    }

    fn stop_services(&mut self) {
        self.root.cancel();
        drop(self.assets.take());
        if let Some(mut out) = self.audio.take() {
            out.stop();
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop_services();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        mpsc::{self, Receiver},
        Mutex, MutexGuard,
    };

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static TEST_WAKE: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);

    extern "C" fn test_wake() {
        if let Ok(guard) = TEST_WAKE.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(());
            }
        }
    }

    struct Harness {
        _guard: MutexGuard<'static, ()>,
        wake: Receiver<()>,
        loader: AssetLoader,
    }

    impl Harness {
        fn start() -> Self {
            let guard = TEST_LOCK.lock().expect("asset test lock");
            let (tx, wake) = mpsc::channel();
            *TEST_WAKE.lock().expect("asset wake slot") = Some(tx);
            let loader = AssetLoader::start(
                crate::native_assets::Assets::Local(std::env::temp_dir()),
                Some(test_wake),
            )
            .expect("asset worker");
            Self {
                _guard: guard,
                wake,
                loader,
            }
        }

        fn collect(&self, count: usize) -> Vec<AssetDone> {
            let mut done = Vec::new();
            while done.len() < count {
                done.extend(self.loader.drain());
                if done.len() < count {
                    self.wake
                        .recv_timeout(std::time::Duration::from_secs(3))
                        .expect("asset wake");
                }
            }
            done
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            if let Ok(mut slot) = TEST_WAKE.lock() {
                *slot = None;
            }
        }
    }

    fn keys(done: Vec<AssetDone>) -> Vec<String> {
        let mut keys: Vec<String> = done.into_iter().map(|item| item.key).collect();
        keys.sort();
        keys
    }

    #[test]
    fn overflow_rejects_explicitly_and_keeps_accepted_jobs() {
        let harness = Harness::start();
        for i in 0..ASSET_BOUND {
            harness
                .loader
                .enqueue(format!("keep-{i}"), None)
                .expect("accepted job");
        }
        assert_eq!(
            harness.loader.enqueue("overflow".into(), None).unwrap_err(),
            ASSET_QUEUE_FULL
        );
        let got = keys(harness.collect(ASSET_BOUND));
        let mut expected: Vec<String> = (0..ASSET_BOUND).map(|i| format!("keep-{i}")).collect();
        expected.sort();
        assert_eq!(got, expected);
    }

    #[test]
    fn drain_allows_reuse_after_overflow() {
        let harness = Harness::start();
        for i in 0..ASSET_BOUND {
            harness.loader.enqueue(format!("first-{i}"), None).unwrap();
        }
        assert!(harness.loader.enqueue("blocked".into(), None).is_err());
        harness.collect(ASSET_BOUND);
        harness
            .loader
            .enqueue("reused".into(), None)
            .expect("slot reuse");
        assert_eq!(keys(harness.collect(1)), vec!["reused".to_string()]);
    }

    #[test]
    fn large_startup_batch_within_bound_is_accepted() {
        let harness = Harness::start();
        for i in 0..ASSET_BOUND {
            harness
                .loader
                .enqueue(format!("startup-{i}"), None)
                .expect("startup batch");
        }
        assert_eq!(harness.collect(ASSET_BOUND).len(), ASSET_BOUND);
    }

    #[test]
    fn empty_drain_is_nonblocking() {
        let harness = Harness::start();
        assert!(harness.loader.drain().is_empty());
    }

    #[test]
    fn shutdown_closes_the_job_channel_and_keeps_accepted_jobs() {
        let mut harness = Harness::start();
        for i in 0..8 {
            harness.loader.enqueue(format!("close-{i}"), None).unwrap();
        }
        harness.loader.shutdown();
        assert_eq!(
            harness
                .loader
                .enqueue("after-close".into(), None)
                .unwrap_err(),
            ASSET_WORKER_STOPPED
        );
        assert_eq!(keys(harness.loader.drain()).len(), 8);
    }

    #[test]
    fn drop_with_a_full_reply_queue_does_not_block() {
        let harness = Harness::start();
        for i in 0..ASSET_BOUND {
            harness.loader.enqueue(format!("drop-{i}"), None).unwrap();
        }
        for _ in 0..ASSET_BOUND {
            harness
                .wake
                .recv_timeout(std::time::Duration::from_secs(3))
                .expect("asset wake");
        }
        assert_eq!(
            harness
                .loader
                .enqueue("drop-overflow".into(), None)
                .unwrap_err(),
            ASSET_QUEUE_FULL
        );
        drop(harness);
    }
}

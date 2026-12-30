//! Optional pass timestamps. Never wait for a mapping on the render thread.
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    },
};
use wgpu::*;

struct Slot {
    queries: QuerySet,
    read: Buffer,
    district: Option<String>,
    display: bool,
    status: Arc<AtomicU8>,
    tag: Option<(u32, f64, bool)>,
}
pub(crate) struct Timer {
    #[cfg(target_vendor = "apple")]
    device: Device,
    #[cfg(target_vendor = "apple")]
    queue: Queue,
    active: usize,
    resolve: Buffer,
    slots: Vec<Slot>,
    period: f64,
    player: Option<(u32, f64)>,
    next: Option<(u32, f64, Option<String>)>,
    samples: VecDeque<Value>,
    composing: bool,
    deferred: Option<usize>,
    invalid: u64,
    skipped: u64,
    dropped: u64,
}
fn durations(t: &[u64], shadow: bool, period: f64) -> Option<(f64, f64, f64)> {
    if !(period.is_finite() && period > 0.) || t.len() < 4 {
        return None;
    }
    let ms = |a: u64, b: u64| b.checked_sub(a).map(|v| v as f64 * period / 1e6);
    let forward = ms(t[2], t[3])?;
    if !shadow {
        return Some((forward, 0., forward));
    }
    // Separate passes may overlap on a tiled GPU. Report their enclosing span.
    Some((
        ms(t[0].min(t[2]), t[1].max(t[3]))?,
        ms(t[0], t[1])?,
        forward,
    ))
}
// Report an enclosing GPU interval, never the sum of potentially overlapping passes.
fn sample_times(
    t: &[u64],
    shadow: bool,
    display: bool,
    period: f64,
) -> Option<(f64, f64, f64, f64, Option<f64>)> {
    let (scene, shadows, forward) = durations(t, shadow, period)?;
    if !display {
        return Some((scene, scene, shadows, forward, None));
    }
    let start = if shadow { t[0].min(t[2]) } else { t[2] };
    let end = if shadow { t[1].max(t[3]) } else { t[3] };
    let scale = period / 1e6;
    let presentation = t.get(5)?.checked_sub(t[4])? as f64 * scale;
    Some((
        (end.max(t[5]) - start.min(t[4])) as f64 * scale,
        scene,
        shadows,
        forward,
        Some(presentation),
    ))
}
impl crate::Renderer {
    /// Associate any render-to-asset draws and the final display with one player frame.
    pub fn begin_player_frame(&mut self, frame: u32, tick: f64) {
        if let Some(timer) = &mut self.timer {
            timer.player = Some((frame, tick));
            timer.next = None;
        }
    }
    /// Offline capture or shutdown only. Wait for the final draw and, on
    /// Metal, the separate resolve submitted by its completion callback.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_gpu_report(&mut self) -> Result<Option<Value>, String> {
        if self.timer.is_none() {
            return Ok(None);
        }
        self.device
            .poll(PollType::Wait)
            .map_err(|e| e.to_string())?;
        #[cfg(target_vendor = "apple")]
        self.device
            .poll(PollType::Wait)
            .map_err(|e| e.to_string())?;
        Ok(self.gpu_report())
    }
    pub fn gpu_timing_enabled(&self) -> bool {
        self.timer.is_some()
    }
}
impl Timer {
    pub fn new(device: &Device, queue: &Queue) -> Option<Self> {
        if !device.features().contains(Features::TIMESTAMP_QUERY) {
            return None;
        }
        let buffer = |usage| {
            device.create_buffer(&BufferDescriptor {
                label: Some("GPU timestamps"),
                size: 48,
                usage,
                mapped_at_creation: false,
            })
        };
        Some(Self {
            #[cfg(target_vendor = "apple")]
            device: device.clone(),
            #[cfg(target_vendor = "apple")]
            queue: queue.clone(),
            active: 0,
            resolve: buffer(BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC),
            slots: (0..8)
                .map(|_| Slot {
                    queries: device.create_query_set(&QuerySetDescriptor {
                        label: Some("Shadow, forward and presentation"),
                        ty: QueryType::Timestamp,
                        count: 6,
                    }),
                    read: buffer(BufferUsages::COPY_DST | BufferUsages::MAP_READ),
                    status: Arc::new(AtomicU8::new(0)),
                    tag: None,
                    district: None,
                    display: false,
                })
                .collect(),
            period: queue.get_timestamp_period() as f64,
            player: None,
            next: None,
            samples: VecDeque::new(),
            composing: false,
            deferred: None,
            invalid: 0,
            skipped: 0,
            dropped: 0,
        })
    }
    pub fn tag_asset(&mut self, key: &str) {
        if let Some((frame, tick)) = self.player {
            self.next
                .get_or_insert_with(|| (frame, tick, Some(format!("asset:{key}"))));
        }
    }
    pub fn tag(&mut self, frame: u32, tick: f64, district: Option<String>) {
        self.next = Some((frame, tick, district))
    }
    fn poll(&mut self) {
        for slot in &mut self.slots {
            let Some((frame, tick, shadow)) = slot.tag else {
                continue;
            };
            let status = slot.status.swap(0, Ordering::AcqRel);
            if status == 0 {
                continue;
            }
            slot.tag = None;
            if status != 1 {
                self.invalid += 1;
                continue;
            }
            let times = {
                let data = slot.read.slice(..).get_mapped_range();
                let words: Vec<_> = data
                    .chunks_exact(8)
                    .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                    .collect();
                sample_times(&words, shadow, slot.display, self.period)
            };
            slot.read.unmap();
            if let Some((ms, scene_ms, shadow_ms, forward_ms, presentation_ms)) = times {
                let sample = json!({"frame":frame,"tick":tick,"district":slot.district.take(),"ms":ms,"sceneMs":scene_ms,"presentationMs":presentation_ms,"shadowMs":shadow.then_some(shadow_ms),"forwardMs":forward_ms});
                let i = self
                    .samples
                    .partition_point(|v| v["frame"].as_u64().unwrap() <= frame as u64);
                self.samples.insert(i, sample);
                if self.samples.len() > 1024 {
                    self.samples.pop_front();
                    self.dropped += 1;
                }
            } else {
                self.invalid += 1;
            }
        }
    }
    pub fn begin(&mut self, shadow: bool) -> Option<usize> {
        let (frame, tick, district) = self.next.take()?;
        self.poll();
        let Some(i) = self.slots.iter().position(|s| s.tag.is_none()) else {
            self.skipped += 1;
            return None;
        };
        self.active = i;
        self.slots[i].display = self.composing;
        if self.composing {
            self.deferred = Some(i);
        }
        self.slots[i].district = district;
        self.slots[i].tag = Some((frame, tick, shadow));
        Some(i)
    }
    pub fn writes(&self, first: u32) -> RenderPassTimestampWrites<'_> {
        RenderPassTimestampWrites {
            query_set: &self.slots[self.active].queries,
            beginning_of_pass_write_index: Some(first),
            end_of_pass_write_index: Some(first + 1),
        }
    }
    pub fn resolve(&self, i: usize, encoder: &mut CommandEncoder) {
        if !self.composing {
            self.encode(i, encoder, 4);
        }
    }
    // Keep the same query set alive across scene and presentation submissions.
    // No other draw is issued between them. Map once, after the last pass.
    pub fn start_display(&mut self) {
        self.composing = true;
        if let Some((frame, tick)) = self.player.take() {
            self.next
                .get_or_insert_with(|| (frame, tick, Some("main".into())));
        }
    }
    pub fn end_scene(&mut self) -> Option<usize> {
        self.composing = false;
        self.next = None;
        self.deferred.take()
    }
    pub fn cancel(&mut self, i: usize) {
        self.slots[i].tag = None;
        self.skipped += 1;
    }
    pub fn encode(&self, i: usize, encoder: &mut CommandEncoder, end: u32) {
        if !cfg!(target_vendor = "apple") {
            self.resolve_range(i, encoder, end);
        }
    }
    fn resolve_range(&self, i: usize, encoder: &mut CommandEncoder, end: u32) {
        let first = if self.slots[i].tag.unwrap().2 { 0 } else { 2 };
        encoder.resolve_query_set(&self.slots[i].queries, first..end, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(
            &self.resolve,
            0,
            &self.slots[i].read,
            first as u64 * 8,
            (end - first) as u64 * 8,
        );
    }
    pub fn submitted(&self, i: usize) {
        if self.composing {
            return;
        }
        let status = self.slots[i].status.clone();
        let read = self.slots[i].read.clone();
        let map = move || {
            read.slice(..).map_async(MapMode::Read, move |result| {
                status.store(if result.is_ok() { 1 } else { 2 }, Ordering::Release);
            });
        };
        // Metal's blit encoder can resolve a previous fragment-end value if
        // submitted with the render pass. Wait for completion via a callback,
        // retaining an independent set per in-flight sample. Never block a frame.
        #[cfg(target_vendor = "apple")]
        {
            let mut encoder = self.device.create_command_encoder(&Default::default());
            self.resolve_range(i, &mut encoder, if self.slots[i].display { 6 } else { 4 });
            let command = encoder.finish();
            let queue = self.queue.clone();
            self.queue.on_submitted_work_done(move || {
                queue.submit([command]);
                map();
            });
        }
        #[cfg(not(target_vendor = "apple"))]
        map();
    }
    pub fn report(&mut self) -> Value {
        self.poll();
        json!({"source":"pass-timestamps","samples":self.samples,"invalid":self.invalid,"skipped":self.skipped,"dropped":self.dropped,
            "pending":self.slots.iter().filter(|s|s.tag.is_some()).count()})
    }
}
#[test]
fn timestamp_ranges() {
    assert_eq!(
        sample_times(&[1, 8, 7, 10, 9, 14], true, true, 1e6),
        Some((13., 9., 7., 3., Some(5.)))
    );
    assert_eq!(
        sample_times(&[1, 8, 7, 10, 12, 14], false, true, 1e6),
        Some((7., 3., 0., 3., Some(2.)))
    );
    assert_eq!(
        sample_times(&[1, 8, 7, 10, 12, 1], false, false, 1e6),
        Some((3., 3., 0., 3., None))
    );
    assert_eq!(sample_times(&[1, 8, 7, 10, 12, 1], false, true, 1e6), None);
    assert_eq!(
        durations(&[9, 1, 100, 200], false, 2.),
        Some((0.0002, 0., 0.0002))
    );
    assert_eq!(
        durations(&[10, 30, 20, 50], true, 1e6),
        Some((40., 20., 30.))
    );
    assert_eq!(durations(&[1, 0, 20, 50], true, 1.), None);
    assert_eq!(durations(&[0, 0, 50, 20], false, 1.), None);
}

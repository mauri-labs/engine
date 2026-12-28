//! Optional one-shot device check. Never wait for the GPU on the game thread.
//! Take a snapshot when track metadata arrives, without scheduling extra frames.
#[path = "benchmark_cpu.rs"]
mod cpu;
#[path = "benchmark_draw.rs"]
mod draw;
use std::sync::{Arc, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
fn now_ms() -> f64 {
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.
}

#[cfg(target_arch = "wasm32")]
fn now_ms() -> f64 {
    #[wasm_bindgen::prelude::wasm_bindgen]
    extern "C" {
        #[wasm_bindgen::prelude::wasm_bindgen(js_namespace = performance, js_name = now)]
        fn performance_now() -> f64;
    }
    performance_now()
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub cpu_ms: f64,
    /// Time from submission to completion notification, including queue overhead.
    pub draw_ms: Option<f64>,
    pub elapsed_ms: f64,
}

pub struct QuickTest {
    cpu_ms: f64,
    cpu_elapsed: f64,
    gpu: Arc<OnceLock<(f64, f64)>>,
}

impl QuickTest {
    pub fn start(renderer: &engine_render::Renderer) -> Self {
        let start = now_ms();
        let cpu_ms = cpu::cpu_ms();
        let cpu_elapsed = now_ms() - start;
        let gpu = Arc::new(OnceLock::new());
        // WebGL lacks a portable, asynchronous wgpu queue completion signal.
        if renderer.backend != "Gl" {
            let device = renderer.device.clone();
            let queue = renderer.queue.clone();
            let result = gpu.clone();
            let run = async move {
                let workload = draw::Workload::new(&device);
                let warm = workload.encode(&device, 1);
                let timed = workload.encode(&device, 6);
                if !submit(&device, &queue, warm).await {
                    return;
                }
                let t = now_ms();
                if submit(&device, &queue, timed).await {
                    let end = now_ms();
                    let _ = result.set((end - t, end - start));
                }
            };
            #[cfg(target_arch = "wasm32")]
            wasm_bindgen_futures::spawn_local(run);
            #[cfg(not(target_arch = "wasm32"))]
            let _ = std::thread::Builder::new()
                .name("device-check".into())
                .spawn(move || pollster::block_on(run));
        }
        Self {
            cpu_ms,
            cpu_elapsed,
            gpu,
        }
    }

    pub fn sample(&self) -> Sample {
        let gpu = self.gpu.get().copied();
        Sample {
            cpu_ms: self.cpu_ms,
            draw_ms: gpu.map(|v| v.0),
            elapsed_ms: gpu.map_or(self.cpu_elapsed, |v| v.1),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn submit(device: &wgpu::Device, queue: &wgpu::Queue, commands: wgpu::CommandBuffer) -> bool {
    let index = queue.submit([commands]);
    device.poll(wgpu::PollType::wait_for(index)).is_ok()
}

#[cfg(target_arch = "wasm32")]
async fn submit(_: &wgpu::Device, queue: &wgpu::Queue, commands: wgpu::CommandBuffer) -> bool {
    use std::{
        future::poll_fn,
        sync::Mutex,
        task::{Poll, Waker},
    };
    // Keep JS objects on this thread. The queue callback only carries the waker.
    let state = Arc::new(Mutex::new((false, None::<Waker>)));
    let done = state.clone();
    queue.submit([commands]);
    queue.on_submitted_work_done(move || {
        let waker = {
            let mut state = done.lock().unwrap();
            state.0 = true;
            state.1.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    });
    poll_fn(|cx| {
        let mut state = state.lock().unwrap();
        if state.0 {
            Poll::Ready(true)
        } else {
            state.1 = Some(cx.waker().clone());
            Poll::Pending
        }
    })
    .await
}

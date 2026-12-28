//! Draw on a real Android SurfaceView, drop all scene handles, then return to Java.
use engine_embedded::gpu::{native_surface, GraphicsDevice};
use std::ffi::c_void;
use wgpu::*;

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(env: *mut c_void, surface: *mut c_void) -> *mut c_void;
    fn ANativeWindow_release(window: *mut c_void);
}

unsafe fn render(window: *mut c_void, power: PowerPreference, destroy: bool) -> Result<(), String> {
    let (instance, surface) = unsafe { native_surface(window)? };
    let gpu = pollster::block_on(GraphicsDevice::open(&instance, Some(&surface), power))?;
    let config = surface
        .get_default_config(&gpu.adapter, 320, 320)
        .ok_or("missing configuration")?;
    surface.configure(&gpu.device, &config);
    for _ in 0..4 {
        let frame = surface.get_current_texture().map_err(|e| e.to_string())?;
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        drop(encoder.begin_render_pass(&RenderPassDescriptor {
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::BLACK),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        }));
        gpu.queue.submit([encoder.finish()]);
        frame.present();
    }
    if destroy {
        gpu.device.poll(PollType::Wait).map_err(|e| e.to_string())?;
        gpu.device.destroy();
    }
    Ok(())
}

/// # Safety
/// Called by the owning Activity with a valid JNI environment and live Surface.
#[no_mangle]
pub unsafe extern "system" fn Java_org_mauri_engine_GameActivity_frame(
    env: *mut c_void,
    _class: *mut c_void,
    surface: *mut c_void,
    low_power: u8,
    destroy: u8,
) -> u8 {
    let window = unsafe { ANativeWindow_fromSurface(env, surface) };
    if window.is_null() {
        return 0;
    }
    let power = if low_power != 0 {
        PowerPreference::LowPower
    } else {
        PowerPreference::None
    };
    let ok = unsafe { render(window, power, destroy != 0) }.is_ok();
    unsafe { ANativeWindow_release(window) };
    u8::from(ok)
}

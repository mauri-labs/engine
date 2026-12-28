//! Static player adapter for player.c. Only the Activity owns a live handle.
//! The game provides open(window, files) and event(&Value). All calls are
//! serialized on the UI thread, with a retained native window until close.
use mauri_app::{
    egui::{Pos2, TouchPhase},
    mobile::Host,
};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    path::Path,
};

#[link(name = "log")]
extern "C" {
    fn __android_log_write(priority: i32, tag: *const c_char, message: *const c_char) -> i32;
}

pub fn log(message: &str) {
    if let Ok(message) = CString::new(message) {
        unsafe {
            __android_log_write(4, c"GameHost".as_ptr(), message.as_ptr());
        }
    }
}

#[no_mangle]
unsafe extern "C" fn player_open(window: *mut c_void, files: *const c_char) -> *mut Host {
    if window.is_null() || files.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(root) = CStr::from_ptr(files).to_str() else {
        return std::ptr::null_mut();
    };
    match crate::open(window, Path::new(root)) {
        Ok(host) => Box::into_raw(Box::new(host)),
        Err(error) => {
            log(&format!("open failed {error}"));
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
extern "C" fn player_draw(host: &mut Host, seconds: f64, w: i32, h: i32, scale: f32) -> i32 {
    if w <= 0 || h <= 0 {
        return -1;
    }
    host.frame_with_events(seconds, w as u32, h as u32, scale, [0.; 4], crate::event)
        .unwrap_or_else(|e| {
            log(&format!("draw failed {e}"));
            -1
        })
}

#[no_mangle]
extern "C" fn player_touch(host: &mut Host, id: i32, phase: i32, x: f32, y: f32) {
    let phase = match phase {
        0 => TouchPhase::Start,
        1 => TouchPhase::Move,
        2 => TouchPhase::End,
        _ => TouchPhase::Cancel,
    };
    host.touch(id as u64, phase, Pos2::new(x, y));
}
#[no_mangle]
extern "C" fn player_gravity(host: &mut Host, x: f32, y: f32, z: f32) {
    host.gravity([x, y, z])
}
#[no_mangle]
extern "C" fn player_suspend(host: &mut Host) {
    host.suspend();
    log("suspended")
}
#[no_mangle]
unsafe extern "C" fn player_close(host: *mut Host) {
    let host = Box::from_raw(host);
    log(&format!("resources {}", host.resources()));
    log(&format!("retired {}", host.retire()));
}

use crate::{
    egui::{Pos2, TouchPhase},
    mobile::Host,
};
// The C header is used only by UIKit. The caller supplies a live, exclusively
// borrowed pointer from Host::open for all calls and transfers it back once.
#[no_mangle]
unsafe extern "C" fn mauri_ios_draw(
    host: &mut Host,
    now: f64,
    w: u32,
    h: u32,
    scale: f32,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
) -> i32 {
    host.frame(now, w, h, scale, [l, t, r, b])
        .unwrap_or_else(|err| {
            eprintln!("Frame failed: {err}");
            -1
        })
}
#[no_mangle]
unsafe extern "C" fn mauri_ios_touch(host: &mut Host, id: u64, phase: u8, x: f32, y: f32) {
    host.touch(
        id,
        match phase {
            0 => TouchPhase::Start,
            1 => TouchPhase::Move,
            2 => TouchPhase::End,
            _ => TouchPhase::Cancel,
        },
        Pos2::new(x, y),
    )
}
#[no_mangle]
unsafe extern "C" fn mauri_ios_gravity(host: &mut Host, x: f32, y: f32, z: f32) {
    host.gravity([x, y, z]);
}
#[no_mangle]
unsafe extern "C" fn mauri_ios_suspend(host: &mut Host) {
    host.suspend();
}
#[no_mangle]
unsafe extern "C" fn mauri_ios_set_asset_wake(host: &mut Host, wake: extern "C" fn()) {
    host.enable_asset_wake(wake);
}
#[no_mangle]
unsafe extern "C" fn mauri_ios_close(host: *mut Host) {
    drop(Box::from_raw(host))
}

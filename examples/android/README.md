# Android host for an offline qualification player

This example has no account, permission or network integration. It builds a debuggable APK with a disposable signing key. Use a distinct application ID on a dedicated emulator. The build tool does not install the result.

## Contract

- The application supplies a Rust static library with [host.rs](host.rs) as a module. Implement `unsafe fn open(window: *mut std::ffi::c_void, files: &std::path::Path) -> Result<mauri_app::mobile::Host, String>` and `fn event(value: &serde_json::Value)` at the crate root. Only log non-sensitive test events. The window is an acquired ANativeWindow borrowed until host retirement.
- For signed offline data, pin a public key in the build, select a catalog with [disk::install](../../crates/app/src/content/disk.rs) and pass the verified selection into `Host::installed`. Use a separate save path. A continuously rendering game can opt into `stream_while_animating`. Event-driven hosts must arrange a wake callback or keep synchronous reads. The example assumes a small, bounded local installation. A large download belongs before surface attachment.
- Compile [player.c](player.c) and link the static library into libplayer.so with the Android NDK for API 29 or later. Include android, log, aaudio, dl and m. Export the six Java entry points. The UI thread owns the handle. The bridge releases the window after host teardown, including error paths.
- [GameActivity](GameActivity.java) forwards movement in logical points, orientation-corrected gravity, pause and surface replacement. The first frame after resuming has no elapsed background time. The player requests frames and motion separately. Destroying a surface retires the session. The game must choose a resume point when it opens again.

## Build

Use JDK 17, Android platform 34, build tools 34.0.0 and a system zip command. Set ANDROID_HOME and JAVA_HOME.

```bash
DG_AUTO_PUBLISH=0 bash examples/android/package.sh "$NEW_OUTPUT" "$LIBPLAYER" org.example.localplayer
```

Check the APK with aapt dump badging and apksigner verify. Test a cold start, process termination, restart with the original source removed, background transition, Activity recreation, multi-touch cancellation, Back and audio teardown. Check an actual phone separately for driver compatibility, audio latency and thermal behavior.

## Repeated surface attachment

Android native_surface shares wgpu backend initialization in one library instance. Keep the window valid until the scene drops. Each attachment creates a fresh surface and queries its formats. On the render thread, standard Vulkan draws share one adapter, device and queue across transitions. The SDK reserves the device loss callback. A lost device, unsupported window or different explicit power preference triggers a fresh selection. Custom instances, extra features, headless draws and the GL path bypass reuse. Release all per-scene resources on detach. The shared state holds no Android view or game assets.

Run the [surface regression](../../qa/android-surface/build.sh) on a dedicated arm64 emulator. Set ANDROID_NDK_HOME and ANDROID_NDK_HOST for the installed NDK, SERIAL for the emulator, and choose a fresh application ID and output path. The build requires an offline Cargo cache.

```bash
export DG_AUTO_PUBLISH=0
bash qa/android-surface/build.sh "$OUT" "$APP"
adb -s "$SERIAL" install "$OUT/debug/app.apk"
adb -s "$SERIAL" shell am start -W -n "$APP/org.mauri.engine.GameActivity"
PID=$(adb -s "$SERIAL" shell pidof "$APP" | tr -d '\r')
adb -s "$SERIAL" logcat -T 10000 --pid="$PID" -s SurfaceTest:I AndroidRuntime:E libc:F
```

Expect 32 samples followed by `PASS cycles=32`. Stop logcat after the final event. A missing completion or a crash fails verification. Each iteration creates a new SurfaceView, calls the SDK, presents four frames and drops the scene. The first five views warm up the Android compositor. Three groups of nine measure total descriptors and the subset of emulator graphics channels. Two consecutive median increases of at least three fail the probe. Review the raw series for slower growth as well. On a physical phone the emulator channel count can be zero.


Use the same launch command with an extra flag for each extended check.

- With `--ez memory true`, expect `PASS cycles=606`. The probe skips six initial samples, then measures six medians of 100 native heap observations each. At least four increases in five intervals and more than 2 MiB net growth fail the check. Inspect the logged medians alongside the short descriptor check.
- With `--ez loss true`, expect `destroyed step=15` and `PASS cycles=32`. The probe destroys the device after presenting the sixteenth window. The next window must draw with a usable device.

All runs alternate LowPower and the default preference to exercise both callers on one thread. Compare identical emulator images and renderers. Check real phones separately.

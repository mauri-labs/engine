#!/usr/bin/env bash
# Build a self-contained Debug probe outside the checkout. No installation.
set -euo pipefail
umask 077
[[ ${DG_AUTO_PUBLISH:-} == 0 && $# == 2 ]] || {
    echo 'Usage: DG_AUTO_PUBLISH=0 bash qa/android-surface/build.sh NEW_OUTPUT_DIR APP_ID' >&2
    exit 2
}
here=$(cd "$(dirname "$0")" && pwd -P)
engine=$(cd "$here/../.." && pwd -P)
mkdir "$1"
out=$(cd "$1" && pwd -P)
cd "$out"
cp "$here"/{lib.rs,GameActivity.java} "$engine"/examples/android/{package.sh,AndroidManifest.xml} .
cp "$engine/Cargo.lock" .
ln -s "$engine" engine
cat > Cargo.toml <<'TOML'
[workspace]
exclude = ["engine"]
[package]
name = "surface-trial"
version = "0.0.0"
edition = "2021"
publish = false
[lib]
path = "lib.rs"
crate-type = ["cdylib"]
[dependencies]
engine-embedded = { path = "engine/crates/embedded", features = ["gpu"] }
wgpu = { version = "=26.0.1", features = ["webgl"] }
pollster = "0.3"
[profile.dev]
debug = 0
incremental = false
TOML
ndk="${ANDROID_NDK_HOME:?}/toolchains/llvm/prebuilt/${ANDROID_NDK_HOST:-darwin-x86_64}/bin"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ndk/aarch64-linux-android29-clang"
export CC_aarch64_linux_android="$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"
export AR_aarch64_linux_android="$ndk/llvm-ar"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$out/target}"
cargo +stable build --offline --target aarch64-linux-android
bash package.sh debug "$CARGO_TARGET_DIR/aarch64-linux-android/debug/libsurface_trial.so" "$2"

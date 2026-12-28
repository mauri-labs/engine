#!/usr/bin/env bash
# Local acceptance. Use a new output directory, with no deploy or publishing steps.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=mauri-env.sh
source qa/mauri-env.sh
mkdir -p captures
out=$(mktemp -d "$PWD/captures/qa-XXXXXX")
rel=${out#"$PWD/"}
echo "2D results in $out"
bun test --isolate web/2d/*.test.mjs examples/*/*.test.mjs tools/{web-library,map2d,sprite-atlas,two,edit2d,content2d,project2d,rig2d,texture2d,rust2d}.test.mjs
bun qa/tap.mjs "$out/tap"
bun qa/board-flight.mjs
bun qa/sprite-parity.mjs
bun qa/frame.mjs
bun qa/stress-2d.mjs
bun qa/platformer.mjs
bun qa/author-2d.mjs
bun qa/project-2d.mjs
bun qa/types-2d.mjs
bun qa/material-2d.mjs
"$MAURI_BIN" call game_2d . "{\"op\":\"build\",\"entry\":\"examples/lantern/main.mjs\",\"template\":\"examples/lantern/index.html\",\"out\":\"$rel/lantern\"}"
bun qa/lantern.mjs "$out/screens" "$out/lantern/index.html"
if [[ -f ../multiplayer-sdk/sdk/browser/match-v1.js ]]; then
  bun qa/co-op-2d.mjs
else
  echo "Skipped network fixture, sibling multiplayer-sdk absent"
fi
for name in flight draughts platformer sparks; do
  "$MAURI_BIN" call game_2d . "{\"op\":\"build\",\"entry\":\"examples/$name/main.mjs\",\"out\":\"$rel/$name\"}"
done
bun examples/breakwater/build.mjs "$out/breakwater"
if [[ -n "${GAME_SDK_DIR:-}" ]]; then
  bun "$GAME_SDK_DIR/cli/standalone.mjs" "$out/breakwater/index.html" "$out/pack"
  bun "$GAME_SDK_DIR/cli/standalone.mjs" "$out/lantern/index.html" "$out/lantern-pack" lantern
  bun qa/lantern.mjs "$out/packaged-screens" "$out/lantern-pack/playgama/index.html"
  bun qa/breakwater.mjs "$out"
  if [[ "$(uname -s)" == Darwin ]]; then
    bash "$GAME_SDK_DIR/tools/desktop.sh" "$out/breakwater/index.html" --check
    bash "$GAME_SDK_DIR/tools/desktop.sh" "$out/lantern/index.html" --check
  fi
else
  bun qa/breakwater.mjs "$out" --standalone
fi
cargo test --locked -p mauri-2d -p mauri-grid2 -p island-demo --lib
cargo build --locked --release --target wasm32-unknown-unknown --lib -p mauri-grid2
bun qa/fields.mjs
bun qa/trace-2d.mjs "$out/trace.json"
bun qa/command-profile.mjs
bun qa/scene-profile.mjs
cargo check --locked --target wasm32-unknown-unknown -p mauri-2d --features physics
cargo test --locked -p mauri-2d --features native,physics
for mode in js wasm; do
  bun examples/fields/build.mjs "target/fields-$mode" "$mode"
  cp -R "target/fields-$mode" "$out/"
done
bun qa/compute.mjs
bun qa/options-2d.mjs
cargo tree --locked -p island-demo --target wasm32-unknown-unknown > "$out/cargo-web.txt"
cargo build --locked --release --target wasm32-unknown-unknown --lib -p island-demo
cargo build --locked -p island-demo --bin island-trace
for backend in canvas webgl2 webgpu; do
  bun tools/rust2d.mjs target/wasm32-unknown-unknown/release/island_demo.wasm "target/rust-$backend" "$backend" examples/rust2d/host.json
  cp -R "target/rust-$backend" "$out/"
done
bun qa/rust2d.mjs
cargo tree --locked -p island-demo --features desktop > "$out/cargo-desktop.txt"
cargo build --locked -p island-demo --features desktop --bin island-desktop
target/debug/island-desktop --check
cp target/debug/island-desktop "$out/"
echo "Passed. Local 2D builds in $out"

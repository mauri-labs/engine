#!/usr/bin/env bash
# Local supplemental checks for A–R. Run the main suite separately.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=mauri-env.sh
source qa/mauri-env.sh
mkdir -p captures
out=$(mktemp -d "$PWD/captures/qa-XXXXXX")
echo "Continuation results in $out"
bun qa/forest-2d.mjs
bun qa/hot-asset.mjs
bun qa/world-profile.mjs
bun qa/project-batch.mjs
bun qa/module-examples.mjs
bun qa/types-2d.mjs
bun qa/skin-audio.mjs
bun qa/rig-scene.mjs "$out/rig"
bun qa/effects-2d.mjs
cargo test --locked -p mauri-2d --features native,physics --test gpu_time -- --nocapture
cargo test --locked -p mauri-physics2-web
cargo build --locked --release --target wasm32-unknown-unknown -p mauri-physics2-web
cargo test --locked --manifest-path examples/beacon/Cargo.toml
cargo run --locked --manifest-path examples/beacon/Cargo.toml --bin replay
cargo build --locked --manifest-path examples/beacon/Cargo.toml --lib --release --target wasm32-unknown-unknown
for renderer in canvas webgl2 webgpu; do
  bun tools/rust2d.mjs examples/beacon/target/wasm32-unknown-unknown/release/beacon_run.wasm "target/beacon-$renderer" "$renderer" examples/beacon/host.json
  cp -R "target/beacon-$renderer" "$out/"
done
bun examples/dropyard/build.mjs target/dropyard
cp -R target/dropyard "$out/"
bun qa/continued-games.mjs "$out"
bun qa/prediction-2d.mjs "$out/timeline.json"
cc -c crates/two/tests/plugin.c -o "$out/plugin.o"
rustc --edition 2021 qa/plugin-abi.rs -C "link-arg=$out/plugin.o" -o "$out/plugin-abi"
"$out/plugin-abi"
echo "Passed. Local supplementary builds in $out"

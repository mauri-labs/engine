#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
run=$(mktemp -d target/gameplay-hosts.XXXXXX)
echo "Rust hosts in $run"
cargo build --offline --locked --release --target wasm32-unknown-unknown --lib -p island-demo
cargo build --offline --locked -p island-demo --bin island-trace
for backend in canvas webgl2 webgpu; do
  bun tools/rust2d.mjs target/wasm32-unknown-unknown/release/island_demo.wasm "$run/rust-$backend" "$backend" examples/rust2d/host.json
done
bun qa/rust2d.mjs "$run"
cargo build --offline --locked -p island-demo --features desktop --bin island-desktop
target/debug/island-desktop --check

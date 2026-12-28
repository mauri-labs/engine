#!/usr/bin/env bash
# Local runtime acceptance from engine root. No install, benchmarks, or release.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=mauri-env.sh
source qa/mauri-env.sh
mkdir -p captures
out=$(mktemp -d "$PWD/captures/qa-XXXXXX")
rel=${out#"$PWD/"}
echo "$out"
export CARGO_TARGET_DIR=$PWD/target

cargo test --locked --manifest-path examples/zone-trip/Cargo.toml
cargo test --locked --manifest-path examples/zone-trip/Cargo.toml --no-default-features
cargo run --locked --manifest-path examples/zone-trip/Cargo.toml >"$out/trip.json"
cargo run --locked --manifest-path examples/zone-trip/Cargo.toml >"$out/trip-b.json"
cmp "$out/trip.json" "$out/trip-b.json"

bun qa/zone-trip.mjs "$out/trip.json"
"$MAURI_BIN" call lifetime_report . "{\"path\":\"$rel/trip.json\"}"
if [[ -f ../multiplayer-sdk/sdk/browser/scene.js ]]; then
  bun qa/zone-replication.mjs "$out/trip.json"
  if command -v bun >/dev/null; then
    bun qa/zone-socket.mjs "$out/trip.json"
  else
    echo "Skipped WebSocket loopback. This fixture needs Bun."
  fi
else
  echo "Skipped zone-replication, sibling multiplayer-sdk absent"
fi

cargo test --locked -p engine-render --example street_mesh --example target_probe --example trip_pose --example trip_door
cargo run --locked -p engine-render --example trip_door -- "$out/trip.json"
cargo run --locked -p engine-render --example street_mesh >"$out/street.json"
bun qa/street-preview.mjs "$out/street.json" "$out/street"

if [[ ${RUN_GPU:-0} == 1 ]]; then
  cargo run --locked -p engine-viewer -- capture "$out/street/street-frame.json" "$out/street.png"
  cargo run --locked -p engine-render --example target_probe -- "$out/trip.png" "$out/trip.json"
  cargo run --locked -p engine-render --example trip_pose -- "$out/trip.json"
  cargo test --locked -p engine-viewer --test gpu -- --ignored
  cargo test --locked -p engine-render -- --ignored
fi

echo "Passed. Runtime results in $out"

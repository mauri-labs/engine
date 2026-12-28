#!/usr/bin/env bash
# Functional checks, without deployment, device trials or benchmarking.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=mauri-env.sh
source qa/mauri-env.sh
mkdir -p captures
run=$(mktemp -d "$PWD/captures/qa-XXXXXX")
rel=${run#"$PWD/"}
echo "Gameplay results in $run"
bun test --isolate web/gameplay/*.test.mjs examples/{gameplay,draughts}/*.test.mjs
cargo test --offline --locked -p mauri-gameplay
cargo build --offline --locked -p mauri-gameplay --target wasm32-unknown-unknown
cargo run --offline --locked -p engine-core --example cafe_shift
bun qa/gameplay-profile.mjs
bun qa/gameplay-sdk.mjs "$run/sdk"
bun qa/gameplay-wire.mjs
bun qa/gameplay-tools.mjs
"$MAURI_BIN" call game_2d . "{\"op\":\"build\",\"entry\":\"examples/gameplay/main.mjs\",\"template\":\"examples/gameplay/index.html\",\"out\":\"$rel/cafe\"}"
"$MAURI_BIN" call game_2d . "{\"op\":\"build\",\"entry\":\"examples/draughts/main.mjs\",\"out\":\"$rel/draughts\"}"
bun qa/board-flight.mjs
bun qa/gameplay-browser.mjs "$run"
echo "Gameplay checks passed in $run"

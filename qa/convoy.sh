#!/usr/bin/env bash
# Isolated test fixture, empty DB, no user services or remote registry.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="/opt/homebrew/opt/libpq/bin:$PATH"
command -v psql >/dev/null
cargo build --locked --offline --release --target wasm32-wasip2 --manifest-path qa/convoy/Cargo.toml
export MAURI_FIXTURE_BINARY=$(cd ../arena && cargo test --offline --locked --test lifecycle --no-run --message-format=json | python3 -c 'import sys,json;print(next(o["executable"] for o in map(json.loads,sys.stdin) if o.get("executable") and o["target"]["name"]=="lifecycle"))')
test -x "$MAURI_FIXTURE_BINARY"
export POSTGRES_PASSWORD="$(openssl rand -hex 24)"
db=$(docker run --rm --pull=never -d -p 127.0.0.1::5432 -e POSTGRES_DB=convoy -e POSTGRES_PASSWORD postgres:17-alpine)
trap 'docker rm -f "$db" >/dev/null' EXIT
export PGHOST=127.0.0.1 PGUSER=postgres PGDATABASE=convoy PGPASSWORD="$POSTGRES_PASSWORD"
export PGPORT=$(docker port "$db" 5432/tcp | sed 's/^127.0.0.1://')
export MAURI_MATCH_TEST_DATABASE_URL="postgresql://postgres:$POSTGRES_PASSWORD@127.0.0.1:$PGPORT/convoy"
for _ in {1..50}; do if pg_isready -q; then break; fi; sleep .3; done
unset MAURI_LOBBY_JSON_GAMES MAURI_FIXTURE_PORT MAURI_MATCH_RESULT_URL
node qa/convoy.mjs

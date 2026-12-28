#!/usr/bin/env bash
# Only local, disposable DB & loopback fixtures. Never use a caller's DSN.
set -euo pipefail
engine=$(cd "$(dirname "$0")/.." && pwd)
cd "$engine/../arena"
command -v psql >/dev/null
unset MAURI_LOBBY_JSON_GAMES
for game in tele-pong tutorial-map; do
  cargo build --locked --release --target wasm32-wasip2 --manifest-path "examples/$game/Cargo.toml"
done
cargo test --locked --test lifecycle --no-run
export POSTGRES_PASSWORD="$(openssl rand -hex 24)"
db=$(docker run --pull=never --rm -d -e POSTGRES_PASSWORD -e POSTGRES_DB=matchqa -p 127.0.0.1::5432 postgres:17-alpine -c shared_preload_libraries=pg_stat_statements -c log_lock_waits=on -c deadlock_timeout=100ms)
trap 'docker rm -f "$db" >/dev/null' EXIT
export ARENA_TEST_LOCK_CONTAINER="$db"
port=$(docker port "$db" 5432/tcp | sed 's/^127.0.0.1://')
export MAURI_MATCH_TEST_DATABASE_URL="postgresql://postgres:$POSTGRES_PASSWORD@127.0.0.1:$port/matchqa"
# First initialization also starts a temporary server on a Unix socket.
# Consume the final startup event exactly once, including already emitted lines.
python3 - "$db" <<'READY'
import signal, subprocess, sys
def timeout(*_):
    raise TimeoutError("PostgreSQL startup")
signal.signal(signal.SIGALRM, timeout)
signal.alarm(60)
logs = subprocess.Popen(['docker', 'logs', '--follow', sys.argv[1]],
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
try:
    initialized = False
    for line in logs.stdout:
        if 'PostgreSQL init process complete' in line:
            initialized = True
        elif initialized and 'database system is ready to accept connections' in line:
            break
    else:
        raise SystemExit('PostgreSQL stopped before startup completed')
finally:
    logs.terminate()
    logs.wait(timeout=5)
READY
cargo test --locked --test lifecycle websocket_lifecycle_and_crash_recovery -- --exact
sh scripts/check-engine.sh "$engine"
if [[ "${ARENA_TABLETOP:-0}" == 1 ]]; then
  BUILD_ONLY=1 sh examples/tabletop/build.sh
  docker exec "$db" createdb -U postgres tabletop
  export MAURI_MATCH_TEST_DATABASE_URL="${MAURI_MATCH_TEST_DATABASE_URL%/*}/tabletop"
  export PLAYWRIGHT_ROOT="${PLAYWRIGHT_ROOT:-$engine/tools}"
  export MAURI_FIXTURE_PORT=$(node -e 'const s=require("net").createServer().listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close()})')
  bash scripts/check-tabletop.sh "$engine"
fi

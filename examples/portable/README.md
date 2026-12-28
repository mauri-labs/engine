# Portable boarding scenario

Independent Rust CLI outside the parent workspace. The default build uses
`engine-interaction`, `engine-streaming`, and `engine-time`. A character walks, boards a car, drives, stops and exits. The same sequence runs with a boat.

A synthetic missing collider sector holds carrier movement. The load may
finish, but the cell activates only at `SectorPlanner::tick`. After that
boundary the same drive resumes. `SessionClock` supplies 60 Hz ticks from
synthetic nanosecond stamps. The host supplies each carrier pose; boarding
does not integrate a motor.

Stdout is one JSON object. Invariant failures print `ok: false` and exit 1.

## Usage

From the Engine repository root:

```sh
cargo run --manifest-path examples/portable/Cargo.toml -- --help
cargo run --manifest-path examples/portable/Cargo.toml
cargo test --manifest-path examples/portable/Cargo.toml
```

Use `--scene speed.txt` for a verified text block containing the speed in metres per second (1–3). The optional `--features checkpoint` round-trips the final tick through engine-persistence under the local guest profile.

Run `bash examples/portable/check.sh` with Node 24, Rust stable and a populated Cargo cache. The script stages an independent game and the required SDK source directories, disables Cargo networking, signs two tiny catalogs with a temporary key, verifies the blocks, compares the runs and checks rejection after corruption. The CLI only reads local data. The calling host verifies the signature before launch.

## Outcome fields

| Field | Meaning |
|---|---|
| `ok` | Scenario completed with invariants held |
| `ticks` | `SessionClock` tick after the last step |
| `car` / `boat` | Seat, walk/ride heights, drive delta, final `Walk`, empty crew |
| `sector.missing` | Synthetic withheld cell `[x, z]` |
| `sector.held` | Movement stayed put while the cell was missing |
| `sector.hold_ticks` | Ticks spent holding |
| `sector.staged_before_tick` | Ready did not activate the cell |
| `sector.recovered_tick` | Session tick of the activating planner tick |
| `sector.resumed` | Drive continued after recovery |

The second build in check.sh also enables `presentation`. It sends each vehicle's actor, seat height and travelled distance through the public upload queue. Only one 12-byte command is allowed per frame. A CPU buffer checks each copy so the server runner needs no GPU. Real surfaces validate the same ticket immediately before submission and commit it once. Finish or invalidate a batch before draining another. Reuse buffer slots with increasing generations. Surface recreation invalidates all tickets and releases the generation table.

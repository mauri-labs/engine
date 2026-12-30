# Runtime packages

Pin every crate consumed from this repository to the same Git revision. The
workspace resolves its internal dependencies through relative paths.

| Package | Entry point and consumer |
|---|---|
| engine-foundation | V3 and environment data shared by lower layers |
| engine-time | DT and FixedClock. Simulation uses seconds and 60 fixed steps per second. The presentation clock caps catch-up at eight steps. |
| engine-physics | BodyInput, Physics, collision::StaticCollision. No world, networking or GPU required. Disable default features for schema types alone. |
| mauri-vehicle | Optional four-wheel dynamics. Enable `physics` for the fixed-ground adapter and `racing` for driver control filtering. |
| mauri-gameplay | Gameplay rules, speculative branches and visual pose correction. |
| engine-character | MotorInput → Motor::tick → Motion. SurfaceMotor uses a support callback. PhysicsMotor uses a Kinematics implementation. |
| engine-navigation | Navigation and height surfaces. Core owns live agents and sends obstacle bounds. |
| engine-animation | Skeletal animation, transitions, reach and crowd data. GPU support is optional. |
| engine-camera | Orbit, visibility and scene queries. Enable queries for static geometry. |
| engine-interaction | Animated selection and interaction queries |
| engine-streaming | Resource residency and streaming policy |
| engine-persistence | SaveDocument and district state. The host decides when and where to persist. |
| engine-core | Scene, World and HostedScene. Maps entity identifiers to subsystem inputs. |
| engine-embedded | Feature-gated facade for hosts that own the frame loop |
| engine-render, engine-viewer | Presentation and standalone execution |

## Integration

[Create bodies and checkpoint a scene](../crates/physics/tests/scene.rs).
Supply a unique ID, world coordinates in metres and unit XYZW rotations.
Each call to Physics::step advances one tick and appends contact transitions.
A checkpoint captures a complete scene in memory, including constraints and
sleep state. Consume it with `Physics::restore` to rewind or `Checkpoint::into_physics` to
start an independent branch. Discard handles from the discarded timeline. DynamicBodyState is a per-body pose and velocity
record. It does not encode scene topology or ownership.

For the surface controller, return None for a blocked axis. Test dynamic
geometry with cast_shape and acquire the support height before accepting the
step. For a moving platform use tick_on_support with displacement of the
rider's contact point and a clearance test. The returned translation already
includes the supported movement. Keep the controller and jump edge across
ticks. See the [tests](../crates/character/src/lib.rs).

Match clients import multiplayer_client::Session from the external
[Multiplayer SDK](arena.md). Core has no transport feature.

## Branch prediction

Use [BranchPrediction](../crates/gameplay/src/prediction.rs) when a client has
both an ordered authority solver and a speculative render branch. Advance
authority before confirming its inputs. On a mismatch, the next projection
forks the latest committed state and replays the unconfirmed local inputs
with the latest remote inputs. Supply a solver adapter and visual pose
layout. The solver adapter owns mutable branch state and event isolation.
Visual correction only translates poses passed to rendering.

Use `render_with_authority(output, dt, |first, missing| ...)` to avoid computing
authoritative poses that a predicted branch would overwrite. Fill the supplied
suffix starting at slot `first`. No callback runs when the visible solver covers
the output, including during sliced restore. With no branch the callback fills
the whole nonempty output. Use `render` for an already populated buffer.

Override `Simulation::merge_preview` to preserve authoritative channels
absent from remote previews. For sequenced commands, call `note_local_sequence`
before projecting or advancing the input, then `confirm_sequenced` with one
cumulative applied ID per seat on each ordered authority tick. Zero means
no command yet. Reset with `clear_projection` when the generation changes.
A repeated acknowledgment consumes at most one held tick with that ID and
leaves later commands queued, even if their controls are identical.

Use `with_replay_budget` to bound solver replay per draw. The visible branch
keeps taking fresh local steps while a private solver restores a complete
snapshot. `replay_backlog()` counts outstanding restore steps. Supply
`Simulation::authority_position` for recovery detection. When displacement
between samples exceeds `teleport_distance` times the number of confirmed
ticks (minimum one), the first restored prefix is visible immediately.
The old branch is discarded and pending commands stay queued. Further divergences
during a pass trigger one new restore from current authority after the
completed pass becomes visible. Once confirmations stabilize, the branch
converges to the exact speculative state. New steps have a separate
`max_new_ticks_per_draw` budget, reduced during long restores if necessary
to drain at least one outstanding step per draw. When speed limiting is enabled, decay and all
contact adjustments share one translation allowance per slot per draw.

Use `with_checkpoints(0, 0)` for pose sampling without solver copies.
Enable `configure_checkpoints(stride, capacity)` when previews arrive and provide
`Simulation::checkpoint` for exact suffix replay. Each saved solver owns
its mutable state. The cache retains at most `min(capacity, max_pending_ticks)`
snapshots, separated by at least `stride` ticks at batch boundaries. A
matching confirmation advances the base. An authority mismatch or explicit
invalidation evicts all snapshots. For a changed preview, only the latest
snapshot within the fully matched prefix may be consumed. Physics snapshots
share body and collider name maps until a topology mutation.

`Simulation::replay_island` may reuse unaffected state from the old endpoint
only if the adapter can prove independence throughout the complete suffix,
including contact caches and global rules. The adapter must return false
without mutation when uncertain. The default always runs the full solver.
The hook is limited to aligned endpoints and suffixes that fit in one slice.

Return exact pose centers via `Simulation::branch_position` to skip full pose
extraction on correction. With checkpoints and speed limiting enabled,
matching old and restored ticks give an early translation target during
sliced recovery. The visible branch keeps advancing. Lateral correction
has priority when the ordinary step exceeds the speed cap. The bias fades
to zero as the step fits the budget, preserving standard decay near rest.
`reused_ticks`, `island_replays` and `guided_slices` expose the active paths.

For optional remote input projection, feed only confirmed steering, throttle
and brake axes to `intent::DrivingIntent::observe`. `predict(ahead)` briefly
extrapolates sustained trends and returns to the confirmed input by tick six.
Reset on owner changes. The adapter retains all action channels.

The [kinematic example](../crates/gameplay/examples/branch_prediction.rs)
recovers from a mismatch with one replayed tick and checks pose continuity.
Run it with `cargo run --locked -p mauri-gameplay --example branch_prediction`.

## Vehicle dynamics

Cloned `LapTimer` and `Recovery` instances share immutable routes. The timer
also shares gates and its spatial index, rebuilding only the affected copy
when `verge` changes. Coverage, counters and recovery state remain private.
Before gathering other cars for `Recovery::update`, call `needs_traffic` on
the same car. When false, still call `update` with an empty slice.

[mauri-vehicle](../crates/vehicle/src/lib.rs) depends only on glam by default.
Use `Config::default()` for rear drive, `Config::front_drive()` for front drive
or `Config::all_drive()` for a fixed 50/50 split across both axles.
`Car::new` checks the supplied parameters. Keep one Car per chassis. X points
right, Y up, −Z forward. Distances are metres, forces newtons. Wheel order is
front left, front right, rear left, rear right. `Car::step` accepts contact
samples and returns wheel forces. The single-wheel function now lives in
`mauri_vehicle::suspension`.

For trajectory replay, `Car::apply_on_static_ground_cached` accepts a
`GroundReplay` record per retained car and tick. Use a bounded ring.
Only a unique static hit or a miss is reusable. Any dynamic or kinematic
layer in the mask disables reuse for that scene. New worlds and edits to
fixed geometry invalidate records. Input and state keys compare float bits.
The grip callback still runs in wheel order for each hit. Changing grip,
controls, tuning, wheel state or velocities forces a new tire solve.
No solver steps or impulses are skipped. `ray_hits` counts four-ray batches
and `force_hits` counts reused wheel solves. Use the regular API where
reuse does not save time under the actual load.

Use `Car::retune` between simulation steps to replace validated tunables
while preserving wheel angles and steering within the new range. Mass,
gravity, wheel geometry and rest length are fixed for the chassis. The
static suspension sag determines spring stiffness. The optional
`Config::max_drive_power` limits mechanical power in watts, split equally
between driven wheels. `max_drive_force` is the per-wheel limit in newtons
for a driven pair. With `Drive::All` each wheel gets half that force limit
and a quarter of the power budget. The handbrake cuts rear drive independently.
`rear_grip` scales the rear tires on top of the per-contact surface.
A failed update leaves the complete car unchanged.

Enable `physics` to use [apply_on_static_ground](../crates/vehicle/src/physics.rs)
instead of calling step directly. Supply a centred dynamic body with matching
mass, a layer mask containing only fixed ground and a function returning grip
for each wheel at its world contact point. The adapter samples normals and
applies impulses. Optional `Config::force_height` raises the impulse point
along the contact normal in metres, capped at the chassis centre plane
parallel to the surface. Zero keeps the force at the contact. A positive
offset reduces roll and pitch leverage without moving the tire sample.
Call Physics::step once after processing all chassis.
Moving surfaces need relative contact velocities and a separate reaction
model. The game owns the body collider, input mapping, surface data, models,
tracks and camera. See the [integration tests](../crates/vehicle/tests/physics.rs).

Enable `racing` to use [driver controls](../crates/vehicle/src/driver.rs).
Keep one Driver per chassis and supply the handling parameters sampled for
the current speed. The driver filters steering, applies a gearbox and speed
cap, and ramps braking at the fixed tick. CoastBrake maps a lift-off
deceleration curve to the wheel brakes from the original pedal sample. The
consumer supplies class-specific curves and pedal mappings.

## Verification

```sh
cargo test --locked -p mauri-vehicle --features physics
cargo test --locked -p engine-physics -p engine-character -p engine-time
cargo check --locked -p engine-core --no-default-features
cargo tree --locked -p engine-physics
cargo test --workspace --all-features --locked
cargo check --locked -p engine-physics --target aarch64-apple-ios-sim
```

The last check requires the simulator target. It only compiles the library.

Use `engine_physics::carry` to compute a mass-aware velocity or impulse. The caller checks reach, permissions and barriers before applying it. `engine_embedded` with feature `walk` exposes `water`, `traversal` and `seating` without graphics. Hosts provide the water level, bed, clearance and obstacle samples. A traversal plan describes desired samples. Sweep each segment against the current scene before moving a body.

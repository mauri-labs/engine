# Create a game

## Standalone 2D authoring

The [Rust binary](../docs/rust-cli.md) includes the JS/TS starter modules. With a prebuilt `mauri`, a browser is the only other program needed to view this example.

```sh
mauri new ../harbor --lang ts --renderer canvas
mauri validate ../harbor
mauri run ../harbor
```

For MCP, set the executable to the same absolute binary path and pass `["mcp", "/absolute/path/to/harbor"]`. The client starts the stdio process. See [supported operations and migration order](../docs/rust-cli.md). Contributors building from the Engine root can run `cargo +stable build --release --locked --manifest-path tools/mauri/Cargo.toml`. The executable is under `tools/mauri/target/release/`.

## Rust and 3D with mauri

Set `MAURI_SDK` to the absolute path of this Engine checkout if you keep the binary elsewhere. Rust web builds require stable Cargo, the wasm32-unknown-unknown target and wasm-bindgen CLI 0.2.108. Native builds use the desktop toolchain. Run these commands from the Engine root.

```sh
export MAURI_SDK="$PWD"
mauri new-rust ../my-game
mauri call game_test ../my-game
mauri build-rust ../my-game
mauri call scene_inspect ../my-game '{"id":"player"}'
mauri call game_route ../my-game '{"renderer":"webgpu","steps":[{"ticks":12}]}'
mauri native ../my-game
```

Use `mauri tools` to list request schemas and `mauri call NAME DIR JSON` for a single operation. Keep a single MCP session open for browser input, background jobs and subsequent captures. Catalog names match MCP tool names ([catalog.json](mauri/catalog.json), [operations](mauri/src/operations.rs)). The [migration inventory](../docs/rust-cli-inventory.md) tracks verification status.

Rust web exports need stable Cargo, the `wasm32-unknown-unknown` target and wasm-bindgen CLI 0.2.108. Chromium is needed for automated previews. A running game only needs the files in its web export.

```sh
rustup target add wasm32-unknown-unknown --toolchain stable
cargo +stable install wasm-bindgen-cli --version 0.2.108 --locked
export MAURI_SDK="$PWD"
mauri new-rust ../my-game
mauri call game_test ../my-game
mauri build-rust ../my-game
mauri serve ../my-game
```

Open the loopback URL printed by `serve`. Edit the objects and camera in `scene.json` and the rules in `src/logic.rs`. Rebuild after an edit, then reload the browser. Use `mauri build-rust` for export and `mauri serve` to serve an existing export on a free port (`--port` after the project directory). The exported `dist/` works on a static HTTP server. Serve WASM as `application/wasm`. WebGPU requires localhost or HTTPS.

The generated project's Cargo manifest references this SDK's core crate by relative path. Keep the checkout alongside the project or update that dependency when moving it. Set `WASM_BINDGEN` if the pinned executable is outside PATH. Set `CARGO_TARGET_DIR` to share compilation artifacts across projects.

For a desktop window running your own game logic, run `mauri native ../my-game`. For a 960×540 offscreen PNG after one fixed tick, use `mauri call game_native_capture ../my-game` (writes under `captures/` and returns the PNG, backend and path). This checks the native scene renderer without opening a window. The generated Cargo host lives under the project build cache. Desktop platform coverage is listed in [platforms](../docs/platforms.md).

### Optional JavaScript QA in this checkout

Authoring uses only the Rust binary. Repository tests under `qa/` and some `tools/*.test.mjs` files are optional and need Bun 1.5.0. They resolve the executable with `import {nativeBinary} from '../tools/fixtures/mauri.mjs'` (use a relative path from each script to [fixtures/mauri.mjs](fixtures/mauri.mjs)) or `MAURI_BIN`. `bun install --cwd tools --frozen-lockfile` installs dependencies for those JS unit tests, not for day-to-day CLI or MCP use.

## Project transactions and captures

The binary holds an OS file lock per project while writing. Build `mauri` first or set `MAURI_BIN`. The empty `.engine-cache/mauri.lock` file can remain after release. Never delete it to break a live lock. Recovery data lives in `.engine-cache/file-transaction.journal`. Keep the journal if recovery detects a conflict. SQLite remains a dependency of the separate district simulator.

| CLI | MCP tool | Inputs |
|---|---|---|
| `mauri call asset_links DIR JSON` | `asset_links` | Inspect or move a GLB and its references |
| `mauri call asset_links2d DIR JSON` | `asset_links2d` | Inspect or move media referenced in a 2D project |
| `mauri recover-project DIR` | `project_recover` | Recover an interrupted edit, no options |
| `mauri call lifetime_report DIR JSON` | `lifetime_report` | Project-relative `path` to a capture with resource and subscription snapshots |
| `mauri call frame_report DIR JSON` | `frame_report` | Project-relative `path` to a [zone capture](../examples/zone-trip/README.md) |

For both asset tools start with `{"op":"inspect","source":"assets/a.png"}` using the appropriate file type. Pass the returned revision as `expectedRevision` along with `op: "move"`, `source`, `to` and `dryRun: true`. Review the affected documents before repeating with `dryRun: false`. Inspect again on conflict.

## Standalone 2D

Run the [local 2D checks](../docs/2d-verification.md) from the Engine root with a built `mauri`. Use the same project directory and JSON object for `mauri call` / convenience commands and MCP.

| CLI | MCP | Purpose |
|---|---|---|
| `mauri project2d` / `mauri call project_2d` | `project_2d` | Create, inspect, edit, import, run and capture a scene project |
| `mauri call game_2d` | `game_2d` | Inspect dependencies, build, run actions and capture a frame |
| `mauri call tile_map` | `tile_map` | Inspect or change a tile, undo, check a path and capture a map |
| `mauri call sprite_atlas` | `sprite_atlas` | Pack PNG pages with frame metadata |

```sh
mauri call game_2d . '{"op":"build","entry":"examples/tap/main.ts","micro":true,"out":"target/tap-ts"}'
mauri call tile_map . '{"op":"inspect","path":"examples/breakwater/islands.tilemap.json","layer":"sea","index":49}'
```

### Create and verify a 2D project

Use a new directory. The generated project stores its entry, dimensions, renderer and resource IDs in `project.2d.json`. The starting scene is `level.scene.json`. Choose `js` or `ts` and one of `canvas`, `webgl2` or `webgpu`.

```sh
mauri project2d ../harbor '{"op":"create","id":"harbor","language":"ts","renderer":"canvas"}'
mauri project2d ../harbor '{"op":"inspect","node":"beacon"}'
mauri project2d ../harbor '{"op":"validate"}'
mauri project2d ../harbor '{"op":"import"}'
mauri project2d ../harbor '{"op":"snapshot","textureFormat":"webp"}'
```

Use the revision returned by `inspect` as `expectedRevision` for `apply`. Each change has a node path and a `set` object. Try `dryRun` first to check the change without writing it. Pass the returned `undo` object back to the same command to restore the source. See [the executable MCP walkthrough](../qa/project-2d.mjs).

Register an image with an ID in the manifest's `assets` map. Assign the ID to `components.sprite.asset` on a node or prefab. Import writes a local `.mauri2d` dependency index and content cache. The builder embeds referenced resources. The optional `textureFormat` selects lossless WebP or PNG for embedded textures. See [the strict TypeScript and texture test](../qa/types-2d.mjs).

Stage a selection in a fresh directory and print the API from its declarations.

```sh
bun tools/web-library.mjs ../harbor-sdk --types 2d/frame 2d/paint 2d/camera
bun tools/reference2d.mjs ../harbor-sdk
```

## Import art

For procedural models, import a self-contained `.sculta` recipe with `mauri call asset_import` or MCP `asset_import`. Install the external Sculta executable on the authoring machine and set `SCULTA` if it is outside PATH. MCP can return a studio PNG with `preview: true`. The game uses the cooked GLB. See the [setup, example and measurements](../docs/sculta.md).

Keep original files and their dependencies under the project's `sources/` directory to make the authoring project portable.

```sh
mauri call asset_import ../my-game '{"path":"sources/robot.gltf","name":"robot"}'
mauri call asset_import ../my-game '{"path":"sources/vehicle.blend","name":"vehicle"}'
```

Use `"shape":"mesh","asset":"assets/robot.glb"` on a scene entity. GLB and glTF 2.0 imports bake buffers and referenced images into a portable GLB. glTF sidecar paths are relative to the model's directory. Blender import runs background Blender with script auto-execution disabled, exports GLB, and records linked dependencies. Set `BLENDER` to an executable for a non-standard installation. The renderer supports ordinary embedded PNG/JPEG textures. Meshopt-compressed streams require prior decompression.

Commit `.engine-imports/` with project sources. Each record stores dependency and output SHA-256 digests. Building checks for changes and refreshes affected assets. The previous successful export stays available if game validation, Rust compilation, Blender, or asset installation fails. Browser deployment only needs `dist/`.

## Author through MCP

Point the MCP stdio client at the standalone executable and an absolute project directory. The folder must exist and can be empty.

```json
{
  "mcpServers": {
    "game": {
      "command": "/absolute/path/to/mauri",
      "args": ["mcp", "/absolute/path/to/my-game"],
      "env": {"MAURI_SDK": "/absolute/path/to/engine"}
    }
  }
}
```

1. Use `project_new` on an empty folder, then `project_info` to list the source files.
2. Use `read_file` and `write_file` to edit scene objects and Rust behavior. Use `asset_import` to cook a model. Source edits and captures are relative to the project.
3. Run `game_test` and `game_build`. Rebuild after source edits. Rust game initialization validates the exported scene, and referenced scene assets must exist.
4. Start a browser with `game_run` (optional `renderer: "webgl2"`, width and height). It loads the latest export paused. `game_input` accepts an action object, e.g. `{"actions":{"x":1,"interact":true}}`. Movement persists, interact and restart pulse. Advance with `game_step`, e.g. `{"ticks":10}`. Inspect the HUD, transforms, backend and tick with `game_inspect`.
5. `game_capture` returns a PNG with the HUD and can save it to `captures/name.png`. `game_stop` closes the browser. EOF also cleans up the session.

The development tools execute the project's Rust build scripts and tests with the current user's permissions. Configure the project root to a trusted checkout. Set `CHROME_PATH` for a non-standard Chrome installation.

## Repeat a playthrough

```sh
mauri call game_build examples/puzzle
mauri call game_route examples/puzzle '{"steps":<contents of tools/puzzle-replay.json>}'
```

Each replay entry is a route step with `ticks` and `input`. Add `"capture":true` on a step to save a PNG under `captures/route-*/`. The route report lists paths and final state.

Each replay entry specifies `ticks` and `input`. The process emits JSON containing final state, renderer backend and browser errors. Compare the game tick, entities and HUD in automated tests. Use screenshots to inspect labels and placement.

```sh
bun run --cwd tools test
bun tools/agent-e2e.mjs
```

Both are optional checkout QA and require Node plus a built `mauri` (or `MAURI_BIN`). The first includes a real Blender source and external texture reimport test when `BLENDER` is set. The second drives MCP on the Rust binary: it creates an independent external project and a custom glTF, adds a typed component, edits its Rust rule, verifies a stale revision is rejected and builds through the job API. It launches WebGL 2, moves the custom mesh onto a sensor, checks that the door opened, captures a PNG and triggers a transition into a second scene that unloads the first asset.

## Review and undo an agent edit

The CLI accepts the same JSON arguments as MCP. From the SDK root, use
`mauri call scene_inspect DIR '{"id":"player"}'` to get one entity and its document revision.
Use `expanded:true` to look up a compiled ID. Edit the source document that owns the property.

1. Pass the batch below to `scene_apply` (`mauri call scene_apply DIR JSON`) with `dryRun:true`. Review changes and proposedRevision. Validation includes scene composition. Build and gameplay checks remain separate.
2. Repeat without dryRun using the same expectedRevision. Save the returned checkpoint. On conflict inspect again.
3. Use `mauri call game_revision DIR` for disk-only export and session status. Rebuild if buildStatus is stale. Restart `game_run` if sessionStatus is stale. `game_capture` returns PNG first and revision metadata second. Unknown means no recorded revision.
4. Call `scene_undo` (`mauri call scene_undo DIR JSON`) with `{"checkpoint":"..."}`. It restores the original bytes only if the current file matches the committed revision. Its returned checkpoint can redo the edit. Local checkpoints live under .engine-cache/undo until removed. They cover one scene document and exclude asset files.

Matching compares tracked project inputs (scene, project JSON and schemas, Cargo.toml, src, sources, assets, scenes, prefabs). SDK changes, external dependencies, tool versions, manual dist edits and runtime state are outside this check. Session metadata refers to the export at launch. Hashing reads project files on demand. Avoid simultaneous external file writes during edits and builds.

Run `python3 qa/agent-sculta.py` with Sculta, Chrome, a built `mauri`, and `MAURI_BIN` set to reproduce the full MCP exercise.

## Scene transactions, resources and jobs

Use `scene_schema` to discover built-in fields and project components. Optionally declare project components in `components.schema.json`, a map from component name to JSON Schema (draft-07). Undeclared components can carry arbitrary JSON. `scene_inspect` returns scene JSON and a SHA-256 revision. `scene_apply` validates the entire batch, checks the expected revision and saves atomically. Inside one batch you can add, patch and remove entities or replace a top-level section such as camera, lighting, HUD, gravity or navigation. A root navigation link can refer to a platform inside an instance using its expanded entity ID (for example, `elevator/deck`).

```json
{
  "path": "scene.json",
  "expectedRevision": "<sha256 from scene_inspect>",
  "operations": [
    {"op":"add","entity":{"id":"goal","position":[0,0,-3],"shape":"sphere"}},
    {"op":"patch","id":"player","values":{"color":[1,0.5,0.2,1]}}
  ]
}
```

On revision conflict, inspect the latest scene and reapply the intended edit. `game_scene` switches to another exported scene under `scenes/`; asset paths in each scene resolve relative to that scene. `game_inspect` returns the engine frame and available renderer counters. Standard MCP `resources/list` and `resources/read` expose source text and `engine://schema/scene`.

Long operations can use `job_start` with `operation` set to `build`, `test` or `import`. Poll `job_status` with the returned job ID and cursor for incremental logs. `job_cancel` terminates a running job. Terminal states are succeeded, failed and cancelled. Each server retains the last 16 jobs and 64 Ki characters of output per job. Closing the server stops outstanding work.


## Mesh cooking and LOD

The offline importer welds vertices with identical attributes and reorders indices for the GPU vertex cache and fetch order. UV splits, hard normals, colors, skin weights and joint indices participate in welding. It preserves triangle ordering for models with alpha-blended materials. The stages use glTF Transform and meshoptimizer. [glTF Transform weld](https://gltf-transform.dev/modules/functions/functions/weld) · [meshoptimizer encoder and simplifier](https://github.com/zeux/meshoptimizer/tree/master/js)

```sh
mauri call asset_import ../my-game '{"path":"sources/cliff.gltf","name":"cliff","lod":0.5}'
```

This produces `assets/cliff.glb` and `assets/cliff.lod1.glb`. Set the distance in world units for an automatic per-instance switch on web and native.

```json
{"id":"cliff","shape":"mesh","asset":"assets/cliff.glb","lod":{"asset":"assets/cliff.lod1.glb","distance":25,"hysteresis":0.1}}
```

The player starts with the selected visible tier. In this example, a receding object switches beyond 27.5 units and an approaching object switches below 22.5. Distance uses the entity's world origin and camera eye. During a web fetch, the previous mesh stays visible. The host releases it after the last visible instance stops using it. Crossing a threshold can briefly allocate both models, including their textures. Different instances at different distances may need both models at the same time. Loading is serial in the browser and synchronous in the native player. The geometry switch is discrete. For very large objects choose an origin and threshold that fit their silhouettes.

Optional checkout QA: `bun tools/lod-e2e.mjs` (Node, `MAURI_BIN`) checks the startup request, both hysteresis directions, visible fallback during an artificially delayed request, shared assets, triangle counts, released GPU buffers and centre/background pixels on WebGPU and WebGL 2.

The ratio requests a triangle count subject to an error limit of 0.5% and locked borders. Small or seam-heavy geometry can retain most triangles. The optional LOD path currently supports rigid opaque geometry. The full-detail path handles skins and clips.

Each import receipt records counts before and after cooking. `dist/asset-report.json` lists exported mesh, triangle, texture and animation counts plus geometry byte estimates for the current renderer's 72-byte vertex and 16/32-bit index buffers. Texture allocation, mipmaps and driver overhead require device-level measurement. The build rejects non-triangle meshes, morph targets, excessive skin joints, unsupported texture coordinates, unavailable image formats and unsupported required extensions. Unused material features are listed as warnings. Source art remains available for future importers.

The optional project-root `ui.json` describes custom HUD panels, progress meters, buttons and bindings. Edit it through CLI project files or MCP `write_file`. Reading and writing UI does not require a separate editor. [UI format and runtime actions](../docs/ui.md)

## Prefabs and nested scenes

Use `instances` to place reusable documents from `prefabs/` or `scenes/`. `mauri compose DIR [scene.json]` prints the exact entities the runtime will receive. Both web build and native launch compile scene composition. MCP `scene_inspect` accepts `expanded:true`. See [Authoring, overrides and runtime spawning](../docs/prefabs.md).

## Procedural trees

Use the dependency-free generator during asset preparation.

```js
import {generateTree} from './vegetation.mjs'
const tree = generateTree({species:'broadleaf', height:7, seed:42})
```

Choose `palm` or `broadleaf`, a nominal height of 1–100 metres and an unsigned
32-bit seed. Coordinates are local, with Y up and the root at the origin.
Turn each stem into a tapered cylinder between `from` and `to` with radii
`base` and `tip`. Palm blades supply XYZ positions and triangle indices.
Broadleaf clusters give a centre (`center`), radius, rotation in radians and
an `outer` flag for distinguishing outer foliage from core leaves. The game
chooses materials, placement, collisions and LOD. Cache the resulting meshes
or export them with the scene. No per-frame generation is required.

## Flat room layout

Pass the layout JSON to `mauri call room_layout DIR` or MCP
`room_layout` (for example `mauri call room_layout . '{"bounds":[0,0,5,4],...}'`). Use metres on XZ. Bounds constrain the actor centre. Fixed
obstacles may extend through the wall. Each item tries its ordered candidates.
The solver backtracks when a placement overlaps another footprint or breaks
connectivity from the first point. For validation supply one candidate per item.

```json
{"bounds":[0,0,5,4],"radius":0.21,"points":[{"id":"entry","at":[0,2]},{"id":"exit","at":[5,2]}],"fixed":[],"items":[{"id":"desk","half":[0.6,0.4],"candidates":[[2,2],[3,1]]}]}
```

Check ok before using placed or paths. Rejections include up to 24 examples.
The default limit is 500 placement attempts. A limit failure is inconclusive.
Paths use axis-aligned segments and conservative rectangular clearance around
obstacles. Existing fixed objects are trusted. This does not test stairs,
moving doors, headroom, furniture interiors or interactions. Replay the paths
in the consuming game. For plain single-scene GLBs use furnish(basePath,spec,
floorY) from furnish.mjs with file instead of half per item. It measures each
model and returns report and GLB bytes without modifying the input files.

For automatic positions give every item a rule instead of candidates.
`{"type":"free"}` searches a grid nearest the room centre. Add near with a
fixed or earlier object ID to prefer its neighbourhood. For example,
`{"type":"along","near":"desk","side":"south","fraction":0.25,"gap":0.17,"access":"chair-entry","seatHeight":0.5}`
places a seat along the positive Z edge facing the desk. North reverses Z.
Fraction runs along X. Access adds a required approach outside the footprint.
Optional actors such as `[{"start":"entry","seat":"chair"}]` trigger simultaneous
route rehearsal and rejection on conflicts, including during transfer to the
seat. This is a deterministic offline check of discs, not network arbitration
or skeletal collision detection. It searches placements, without scheduling
waits or testing arbitrary rotations.

### Run the same route in a native host

Pass `{"renderer":"native"}` to `mauri call game_route` or set `renderer` to `native` in MCP
`game_route`. This compiles the project as a native game, cooks its current
scene and advances one persistent Rust runtime at 60 Hz. No browser build
or desktop window is required. State checks, movement, support probes,
controller hits, input commands and camera overrides use the same route
format. Captures render the requested scene checkpoints offscreen.
The report includes backend, dimensions and project source revision.

This path supports one scene. It rejects district switches, UI captures
and browser tracing. It does not exercise window events, audio, browser
storage or actual frame pacing. Rendering a checkpoint initializes its
own renderer, so capture duration is unsuitable for performance comparisons.

```sh
mauri call game_route GAME '{"renderer":"native","steps":<steps.json contents>}'
mauri call game_build GAME
python3 qa/native-route-parity.py GAME steps.json OUTPUT
```

`native-route-parity.py` expects `MAURI_BIN` or a `mauri` on PATH.

The comparison needs Pillow and Chrome. It checks that the browser export
matches the native project sources, compares arrival ticks, support counts
and positions, and saves paired PNGs. The default checks allow 1 mm at
waypoints and a mean absolute difference of 1 per RGB channel on a 0–255
scale. Peak pixel differences are reported separately. A failing route
returns nonzero even if both hosts detect the same obstacle. Inspect
comparison.json for the first mismatched waypoint and both failure reports.

### Check a route in a fresh browser

Build the project first. Run `mauri call game_route DIR '{"steps":[...]}'` or pass
the same array as `steps` to MCP `game_route`. The existing interactive session
stays open. Each step sets fresh input and advances the specified number of
60 Hz ticks. Checks read the resulting game state by exact property path,
including array indices written as strings. Adapt paths to `game_inspect`.

```json
[
  {"ticks":30,"input":{"x":1},"capture":true},
  {"ticks":1,"checks":[{"path":["tick"],"min":31}]}
]
```

Use inclusive numeric bounds or JSON `equals`. A missing property fails even
when expecting null. Checks run at step boundaries. The first failed checkpoint,
browser errors, requested screenshots and final frame are reported under
`captures/route-*/` with the replay and revision status. CLI exits nonzero on
failure. Check revision status separately before accepting evidence from an
older export. Replay requires the same export and initial game conditions.

### Edit linked scenes together

Use MCP `scene_batch` or `mauri call scene_batch DIR JSON`. Supply an `edits` array of
existing scene or prefab paths, each with its own `expectedRevision` and
`operations` as in scene_apply. Set top-level `dryRun:true` for the grouped
diff. All project scenes and prefabs are composed against the proposed files
under cooperative edit locks. Use the returned checkpoint with scene_undo
for the group, including restoration of original formatting.

Writes replace individual files. Readers outside the locks can see intermediate
versions. Ordinary write failures trigger rollback. After a process crash,
check for abandoned .edit-lock directories and the saved group record under
.engine-cache/undo before recovery. Undo refuses to overwrite unrelated edits.

### Inspect route timing

Rebuild the export to enable timeline.json in route reports. Interactive hosts
can pass trace:true or open ?trace=1 and call engine.traceReport(). Times are
milliseconds. The ring keeps the last 4096 completed spans plus the longest
observed main-thread span. Network waits overlap main work. Render submission
measures CPU time. WebGL2 timer queries report asynchronous GPU durations when supported. WebGPU requests timestamp-query only during tracing. When available,
gpuTiming.samples includes shadowMs and forwardMs. The total ms spans both
passes, which may overlap. A missing shadow pass has null duration. Each
sample retains its original frame, tick and district when known. Eight
readback slots and a 1024-sample history bound storage. Check skipped,
pending, invalid and dropped before interpreting a short route. A missing
timer gives null. GPU timestamps exclude presentation and browser UI. The final model list gives tracked
buffer and texture bytes once per model, current entity references and explicit
pins. Resource numbers are session-local. This covers only instrumented stages.

### Scene compilation cache

Build results include a compilation entry for each exported scene with its
transitive scene dependencies and a reuse flag. The local .engine-cache/scenes
cache skips flattening unchanged scene graphs. Changes to shared schemas or
compiler sources invalidate all entries. Model cooking, copying export files
and validating the Rust constructor remain separate steps.

### District routes and memory

See [districts](../docs/districts.md). A route step may enter a district before
advancing and may select an entity by ID before resolving a check path.
Pass an optional JSON options object after the route file (or top-level MCP
arguments) for renderer, width, height and trace. Use trace=false for a control
run. The report records browser, canvas size and backend. memory.json records
tracked model bytes and references before movement and at step boundaries.
Unowned models are investigation candidates. Cache retention can be intentional.
Worker hosts may pass a timeline as the fifth pageWorker argument and frame,
tick and resource metadata as the third prepare argument.

Route screenshots hide overlays by default. Set includeUI:true on a step to inspect the HUD or pause menu. Standalone game_capture keeps the interface visible.

## Stacked floors

Pass [the same input](../qa/fixtures/two-floors.json) to `mauri call building_layout .` or MCP `building_layout`.
Each floor has a unique ID, elevation y and flat room inputs. Use floor/point
for start and landing references. The planner places furniture separately on
each floor, then connects reachable waypoints through explicit bidirectional
stairs or ramps. Overlapping XZ positions alone never join two floors.

Lengths are in metres. maxGrade is vertical rise divided by horizontal run.
Each straight flight has equal steps. Use an intermediate landing floor to
turn. Width and overhead clearance come from the author. Reserve the flight
footprint and any floor openings as obstacles where needed. This planner
checks the supplied dimensions and landing access. Verify actual mesh
clearance, collision and moving actors in the runtime.

Paths contain XYZ samples, length and ordered connector IDs. Stair samples
follow a continuous support ramp. The solver chooses the shortest sum among
the generated floor paths and connectors. Each floor must connect its own
waypoints. For an unreachable flat layout, opensRoute lists individual
obstacles whose removal restores access. An empty list can mean multiple
obstructions. No objects are removed by the planner.

### Walk a planned path in the game

Copy a building_layout result's `paths[i].path` into a game_route step.
The same JSON array works with `mauri call game_route GAME '{"steps":[...]}'`.

```json
[{"ticks":400,"walk":{"actor":"player","pivotY":0.7,"radius":0.055,
  "vertical":0.32,"physics":true,"path":[[-1,0,-0.5],[0,0,-0.5],[6.4,3,-0.5],[7.4,3,-0.5]]}}]
```

Start at the first point. The game must map X/Z input to world axes and
expose the actor position. The runner steers through ordinary controls at
each fixed tick and stops on arrival. Do not combine walk and input in one
step. ticks limits the duration. Checks run on arrival. Reverse a copy of
the path for a return trip.

Subtract pivotY from the entity origin to locate its feet. radius is the
horizontal tracking tolerance in metres, independent of the collision
radius. Allow for one tick of travel. vertical bounds the difference from
the interpolated support height. Account for tread height and the leading
edge of the collider lifting the actor before its centre crosses a step.
A path within tolerance can still pass over a short gap. Set
`walk.requireFloor` to true to probe walkable support at the starting pose
and after each fixed tick, including arrival. The report counts successful
probes in floorChecks. no_floor means the downward character shape cast
found no walkable support within the controller separation margin.
floor_unavailable means the export lacks the API, physics or a supported
root kinematic actor. Rebuild older exports before enabling this check.

Rust games can call `World::character_on_floor(id)`. In the browser use
`engine.characterOnFloor(id)`. Both use the current collider pose, collision
groups and slope limit, ignore sensors and distinguish unavailable from
false. Only fixed tick boundaries are sampled. Leave this option off for
intentional airborne movement.

The report records reached waypoints, local ticks, feet and maximum errors.
The first deviation, missing actor, timeout or 60 ticks without measurable
progress stops the route with a screenshot. Optional physics records
controller sweeps and returns up to 16 hits from the failing tick. Floor
contacts may also appear. Recording costs time, so leave it off for timing
comparisons. The overlay is removed before capture.

Reproduce the [flight results](../qa/results/engine-2026-12-06/flight/)
with a fresh GAME directory.

```sh
bun tools/stairwell-e2e.mjs --flight GAME
bun tools/walk-acceptance.mjs GAME OUTPUT
bun tools/support-acceptance.mjs ANOTHER_EMPTY_GAME OUTPUT
```

These acceptance scripts are optional Node QA and call the Rust binary via `MAURI_BIN` / `nativeBinary()`.

### Spatial scene edits

Use `scene_inspect` with `{"expanded":true,"near":"east/cup","limit":10}` to
rank nearby authored bounds. Optionally restrict hits with
`"area":{"min":[9,0,-2],"max":[12,2,2]}` in world XYZ. A possible support or
overlap is a geometric hint. Check movement in the running game.

Operations for scene_apply and scene_batch include the following examples.

```json
[
  {"op":"repeat","id":"west","ids":["east"],"step":[10,0,0]},
  {"op":"override","id":"east","entity":"table","values":{"color":[1,0,0,1]}},
  {"op":"revert","id":"east","entity":"table"}
]
```

Inside the prefab document use
`{"op":"onTop","id":"cup","anchor":"table","offset":[1,0,0]}`
for an upright box support, or `relative` for a world-axis offset between
root origins. Revert clears all overrides for that local entity.

For a read-only placement proposal pass this to `scene_inspect` or `mauri call scene_inspect DIR`.

```json
{"expanded":true,"placement":{"ids":["west/seat","west/back"],"floor":"floor","reserved":[{"min":[-0.4,0,-2],"max":[0.4,2,3]}],"step":0.1,"radius":3,"gap":0.05}}
```

The nearest valid grid translation moves all listed parts together in world
XZ. Include every moving part. The floor must be an axis-aligned root box.
Reserved boxes keep paths clear. Other authored bounds count as obstacles.
A failed search means no fit on this grid within the radius.

Set `placement.edit` to true and use `expanded:true` to request a ready
edit. Include every descendant of each moving root. The proposal translates
each root once and converts world positions into local overrides for nested,
rotated and scaled instances. Shared prefab files stay unchanged. A null edit
means either no fit or no movement needed. Check `found` to distinguish them.

Preview the returned `edit` with `scene_apply` and `dryRun:true`, then submit
the same edit without dryRun. Keep the returned `requirePlacement` field.
The revision covers the target file. Both preview and commit also check the
proposed location against current composed geometry, including other edits
in a scene_batch. An unrelated prefab change can pass if the location still
fits. External writers can still race this check. Replay the route in
the game to verify physics. See [the CLI and MCP example](cafe-acceptance.mjs).

To locate obstacles along a planned walk, pass the following to scene_inspect.

```json
{"expanded":true,"route":{"actor":"player","targets":[[2,0.5,2],[2,0.5,5]],"margin":0.05}}
```

The sweep starts at the centre of the actor's authored world bounds. Each
target is another centre in metres. Results give the first intersected
segment (zero based), distance travelled and centre at contact for each
object. Horizontal margin widens the sweep. Touching the floor is allowed.
Pass the same route inside placement to keep all segments free when moving
furniture. Set `placement.clearRoute:true` to reject stationary blockers
anywhere along the route. Their IDs appear in `blockers`. Without this option
the route constrains only the moved group. Bounds include decorative geometry and omit animation and custom
physics shapes. Verify actual movement with game_route.

For cross-target physics replays, opt in with `features = ["deterministic-physics"]`
on the game's engine-core dependency and rebuild both targets. This enables
Rapier enhanced determinism and physics even with default features disabled.
It can change trajectories and computational cost. Keep the same settings
for replay producers and consumers. Check your own scenes against the
[paired route examples](../qa/results/engine-2026-12-06/native-route/README.md).

### Check rendered distances

`mauri call game_route` and MCP `game_route` accept `distances` on browser steps. For example,
this Switchpost step checks the right hand against the other actor's origin.

```json
[{"ticks":3,"distances":[{"from":{"entity":"ada","node":9,"offset":[0,-0.2,0]},"to":{"entity":"lev"},"min":7,"max":8}]}]
```

Each endpoint uses a glTF node index or the entity transform when omitted.
Offsets are local XYZ before scaling. At the end of the step, the report records
both world positions and their Euclidean distance in metres. Supply at least
one inclusive bound. Missing points fail the check and trigger a capture.
Split the route into steps to check several moments. Native routes currently
reject this check. For browser previews and routes select `webgpu` to require
that backend, `webgl2` to request WebGL2 or `auto` for automatic selection.

### Compare two route runs

Pass the relative `report` paths from two `game_route` calls to MCP
`game_compare` as `before` and `after`. Optionally include the `changes`
array from `scene_apply`. The equivalent CLI call is

```sh
mauri call game_compare PROJECT '{"before":"captures/route-A/report.json","after":"captures/route-B/report.json"}'
```

Open the returned HTML under the project's captures directory. It embeds
the frames and supplied change list. Check the replay warning and revisions.
Frames pair only when both step index and simulation tick match. Missing
frames stay visible as gaps. The supplied changes are caller annotations.
The report can contain private scene data and stays outside the web export.
Run `mauri serve PROJECT` to play the latest export locally.

### Packing animated rigid parts

Use `mauri call asset_pack_rigid PROJECT '{"path":"source.glb","output":"packed.glb"}'` or MCP
`asset_pack_rigid` with project-relative `path` and `output`. The destination
must be new. Compare both files before choosing which one to import.

The converter makes each mesh node a joint, retains its animation channels,
and combines compatible triangle primitives. Equivalent materials may share
one name. Keep the original for editing, material overrides and attachment
metadata. This is an opt-in runtime derivative for a fixed outfit.

Use a self-contained GLB with one scene, at most 64 rigid mesh nodes, normals,
positive uniform scales and opaque or masked triangles. Existing skins, morphs,
extensions, blended surfaces and cubic scale curves are unsupported. The
output marks the mesh for per-joint shadow bounds in compatible renderers.

For upright human-scale characters run these commands from the engine root.
The comparison uses a fixed camera, both shadow settings, two views, three
times per named clip and five populations of identical actors.

```sh
bun qa/rigid-outfit.mjs "$DIST" source.glb packed.glb gl.json webgl2
bun qa/rigid-outfit.mjs "$DIST" source.glb packed.glb gpu.json webgpu
bun qa/rigid-summary.mjs gl.json gpu.json
```

Inspect pixel differences and the intended population. Repeated rigid actors
can share draws across instances. A packed skin can cost more at high counts.
The reported submission time includes JavaScript serialization and statistics
readback. It is not a GPU timer. The summary checks inputs and triangle counts
and reports differences without silently accepting a visual tolerance.

### Watch, edit and extend a 2D project

From the Engine root use `mauri project2d DIR JSON` or `mauri call project_2d DIR JSON` with the same object as MCP `project_2d`. [Module examples](../docs/2d-modules.md) and [acceptance](../docs/2d-continuation.md) cover the standalone paths.

* `mauri watch2d DIR` monitors the entry point, manifest, scenes and declared assets. It emits one JSON object per event with revisions, changed files and affected resources. Errors go to stderr. The caller decides when to refresh the running game. [Hot reload test](../qa/hot-asset.mjs) shows the browser side.
* Use `op: "batch"` with `edits` containing one entry per scene file. Pass the relative filename in `scene`, the SHA-256 of its exact bytes as `expectedRevision` and an array of `changes`. Change operations support `{node,set}`, `{insert,parent}`, `{node,remove:true}` and `{node,components:{merge,remove}}`. Only explicit stored nodes are writable. Set `dryRun:true` for validation. Submit the returned `undo` object after a write to revert, then submit the next undo to redo. [MCP example](../qa/project-batch.mjs) covers stale revisions. Each write uses a temporary file. Rollback after a write failure does not guarantee recovery from process termination. Serialize writers.
* Use `{"op":"registry","action":"discover"}` to list local `extensions/<id>/plugin.json` manifests. Supply `{"id":"weather","api":1,"requires":[],"entry":"index.mjs"}` with a named `setup` export in the entry. `{"op":"registry","action":"enable","packages":["weather"]}` includes dependencies, writes `.mauri2d/registry.lock.json` and generates `.mauri2d/registry.mjs`. Import its `plugins` array and pass it to `createExtensions().install(plugins)`. Use `inspect` for entry hash verification and `disable` to remove a package with its dependents. This is trusted local code. Transitive imports are outside the entry hash.
* Generate the guide with `bun tools/guides2d.mjs > docs/2d-modules.md` and run `bun qa/module-examples.mjs` to check syntax and named exports. Generate API signatures from a typed library directory with `bun tools/reference2d.mjs DIR`.

## Gameplay modules and NPC diagnostics

The [gameplay roadmap](../docs/gameplay-roadmap.md) and [coverage matrix](../docs/gameplay-results.md) track what is implemented. Run from the Engine root with the sibling Multiplayer SDK checkout for the Protobuf fixture. The tools accept JSON data, do not import scripts from the inspected game, and do not write simulation state to disk.

```sh
bun tools/web-library.mjs target/my-agent --types gameplay/actions gameplay/perception gameplay/planner
bun tools/reference2d.mjs target/my-agent gameplay
mauri call gameplay . '{"op":"action.simulate","data":{"plans":{"ada":{"action":"serve","ticks":2,"locks":["desk"]}},"ticks":1}}'
mauri call gameplay . '{"op":"npc.plan","data":{"facts":{"hungry":true},"goal":{"hungry":false},"actions":[{"id":"eat","requires":{"hungry":true},"effects":{"hungry":false}}]}}'
mauri call starter . '{}'
mauri call starter . '{"name":"rts","out":"my-outpost"}'
mauri call gameplay . '{"op":"convoy.trace","data":{"inputs":[[1,1],[0,0]]}}'
bash qa/check-gameplay.sh
bash qa/check-continuation.sh
bash qa/gameplay-hosts.sh
```

`web-library.mjs` and `reference2d.mjs` are optional TypeScript staging helpers (Node). The `qa/*.sh` scripts expect `MAURI_BIN` or a built binary.

Use a fresh output directory for each library build. Import individual ESM files by name. The supplied TypeScript declarations do not add runtime dependencies. The [SDK check](../qa/gameplay-sdk.mjs) compiles and runs a one-module TypeScript consumer.

MCP `gameplay` and `mauri call gameplay` take the same object. Pass `{op, data}`. Operation examples including failure paths are in [the CLI and MCP checks](../qa/gameplay-tools.mjs).

- Use `action.simulate`, `action.explain` and `action.cancel` on actor plans or a returned snapshot. The scheduler starts at tick 1. A completed step frees all its locks immediately. Its actor starts the next step on the following tick.
- Use `npc.perception` with an observer, targets, occluded IDs and optional previous memory. Use `npc.explain` for ranked choices, `npc.plan` for a bounded goal search and `world.simulate` to advance a schedule.
- Pass definitions, entities and id to `entity.inspect`. Send its snapshot and revision as `snapshot` and `expectedRevision`, plus definitions, id and change, to `entity.patch`. To undo use `entity.undo` with the new snapshot and revision, definitions, id and the returned `previous`. The caller owns persistence and must verify its stored revision before replacing a shared state.
- Use `stat.explain`, `inventory.inspect`, `market.preview` and `quest.inspect` on copies of state. Decisions that affect a match must be validated again by the host.

### Starter projects and integrated gameplay checks

Use `mauri call starter . '{}'` to list the twelve projects in the CLI or MCP. Pass `name` and `out` to create a directory below the project root. The parent must exist. Existing paths and symlinks are rejected. Open the bundled index.html directly. To edit, serve source.html over localhost and modify main.mjs, the selected rules file and shell.mjs. The two HTML files use different entry points. Rebuild a standalone copy after edits with `mauri call game_2d my-outpost '{"op":"build","entry":"main.mjs","template":"source.html","out":"dist"}'`.

The [gameplay tests](../qa/gameplay-tools.mjs) include matching CLI and MCP requests. Use `mission.preview` with config, optional snapshot and intent. The host must supply authenticated identity for real moves, as in [watch](../examples/gameplay/watch.mjs). Use `npc.history` with actor definitions, a mind board snapshot and an optional query. Use `convoy.trace` with at most 50 input pairs, optional start state and optional expected frames to locate the first mismatch.

The continuation checks use Node 24 with node:sqlite and a local Chrome installation. Set `CONVOY_ARENA=1` to include the isolated server fixture. It requires sibling Arena and Multiplayer SDK checkouts, the wasm32-wasip2 target, PostgreSQL tools and the local postgres:17-alpine Docker image. No production environment or registry is used. The [coverage matrix](../docs/gameplay-results.md) describes the tested boundaries.

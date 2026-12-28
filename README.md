# Mauri Engine

[SDK overview](docs/sdk-overview.md) · [Standalone 2D and 3D CLI and MCP](docs/rust-cli.md) · [Save slots and district storage](docs/storage.md) · [Quick start](tools/README.md#create-a-game)

A Rust game engine for native and browser games. Run a fixed-step simulation without a renderer, or use the viewer and rendering crates for interactive scenes.

[Subsystem packages and headless verification](docs/modules.md)

## Start

Install stable Rust and run these commands from a checkout.

```sh
cargo test --locked -p engine-core
cargo test --locked --workspace
```

Explore [examples](examples), [headless integration tests](crates/core/tests/hosted.rs), the [full development guide in Russian](GUIDE.ru.md) and [feature coverage](docs/feature-parity.md).

The [development roadmap](docs/roadmap.md) and [Rust library choices](docs/rust-reuse.md) are available in Russian.

See [agent workflows](docs/agent-authoring.md) and [optional Sculta model import](docs/sculta.md) for scene and asset authoring.

## Adaptive rendering

The web player adapts resolution and screen-space LOD by default. See
[adaptive profiles](docs/adaptive-profiles.md) for the standalone browser
controller and the Rust settings for embedded renderers.

## Multiplayer

[Arena](https://github.com/mauri-labs/arena) owns the rules ABI and generates a tutorial replay. Run its `scripts/check-engine.sh /path/to/engine` to verify that the engine consumes the same views after a checkpoint restore. The replay example uses schema v1 and projects map coordinates onto XZ. Individual games define their own view payloads.

MIT licensed. See [LICENSE](LICENSE).

[Connecting Engine scenes to Arena matches](docs/arena.md)

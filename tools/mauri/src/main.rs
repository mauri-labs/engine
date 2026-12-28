mod atlas;
mod author3;
mod batch;
mod browser;
mod build;
mod cdp;
mod common;
mod compare;
mod content;
mod converter;
mod district_export;
mod district_history;
mod district_manifest;
mod district_report;
mod edit;
mod export;
mod import;
mod jobs;
mod landmarks;
mod layout;
mod links;
mod lod;
mod manifest;
mod mcp;
mod modules;
mod native;
mod operations;
mod kit;
mod kit_attach;
mod kit_mesh;
mod kit_rig;
mod kit_skin;
mod kit_split;
mod outfit;
mod preview;
mod probe_atlas;
mod project;
mod raw2;
mod registry;
mod reports;
mod route;
mod rust_export;
mod rust_new;
mod rust_wasm;
mod scaffold;
mod scene;
mod scene3;
mod scene_values;
mod spatial;
mod starter;
mod tilemap;
mod transaction;
mod trusted;
mod ui_snapshot;
mod watch;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use project::Project;
use serde_json::{json, Value};
use std::{fs, io, path::PathBuf};

#[derive(Parser)]
#[command(version, about, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(ValueEnum, Clone, Copy)]
enum Language {
    Js,
    Ts,
}
#[derive(ValueEnum, Clone, Copy)]
enum Renderer {
    Canvas,
    Webgl2,
    Webgpu,
}

#[derive(Subcommand)]
enum Command {
    /// List registered tool schemas as JSON.
    Tools,
    /// Execute an operation from the same catalog as MCP.
    Call {
        tool: String,
        path: PathBuf,
        #[arg(default_value = "{}")]
        args: String,
    },
    /// Recover a pending group of project writes.
    RecoverProject {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Create a Rust game from the embedded template.
    NewRust { path: PathBuf },
    /// Build a Rust game or its WASM module with a project-owned web entry.
    BuildRust {
        path: PathBuf,
        #[arg(long)]
        hybrid: bool,
    },
    /// Run the project's native Rust desktop host.
    Native { path: PathBuf },
    /// Scaffold a standalone 2D game in a new or empty directory.
    New {
        path: PathBuf,
        #[arg(long, value_enum, default_value = "js")]
        lang: Language,
        #[arg(long, value_enum, default_value = "canvas")]
        renderer: Renderer,
        #[arg(long, default_value = "harbor")]
        id: String,
        #[arg(long, default_value = "Harbor")]
        title: String,
        #[arg(long, default_value_t = 320)]
        width: u32,
        #[arg(long, default_value_t = 180)]
        height: u32,
    },
    /// Inspect project metadata.
    Info {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Validate the manifest, scenes, assets and module graph.
    Validate {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Build a static web export under dist/.
    Build {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Build and preview on loopback until interrupted.
    Run {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// Serve a previous export without rebuilding.
    Serve {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// Rebuild after 2D project changes. Emit one JSON object per event.
    Watch2d {
        path: PathBuf,
        #[arg(long, default_value_t = 200)]
        interval_ms: u64,
    },
    /// Expand prefab instances without modifying the source.
    Compose {
        path: PathBuf,
        #[arg(default_value = "scene.json")]
        scene: String,
    },
    /// Run one project_2d operation with JSON arguments.
    Project2d { path: PathBuf, args: String },
    /// Hold the same OS lock for a cooperating external writer until stdin closes.
    #[command(hide = true)]
    Lock { path: PathBuf },
    /// Serve MCP over stdin/stdout for one existing project directory.
    Mcp {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
}

fn main() -> Result<()> {
    let (path, args, command) = match Cli::parse().command {
        Command::NewRust { path } => {
            fs::create_dir_all(&path)?;
            (path, json!({}), "project_new")
        }
        Command::BuildRust { path, hybrid } => (path, json!({"hybrid":hybrid}), "game_build"),
        Command::Native { path } => {
            let p = Project::open(&path)?;
            native::run(&p, &json!({}))?;
            return Ok(());
        }
        Command::Tools => {
            println!("{}", operations::tools());
            return Ok(());
        }
        Command::Watch2d { path, interval_ms } => {
            return watch::watch(&Project::open(&path)?, interval_ms)
        }
        Command::Compose { path, scene } => {
            let p = Project::open(&path)?;
            let _guard = p.lock()?;
            println!("{}", scene3::compile(&p, &scene)?);
            return Ok(());
        }
        Command::RecoverProject { path } => (path, json!({}), "project_recover"),
        Command::Call { tool, path, args } => {
            let args = serde_json::from_str::<Value>(&args).context("call expects JSON")?;
            let project = Project::open(&path)?;
            println!(
                "{}",
                operations::session(&project, &mut operations::Session::default(), &tool, args)?
            );
            return Ok(());
        }
        Command::Lock { path } => {
            use io::Write;
            let _lock = Project::open(&path)?.lock()?;
            writeln!(io::stdout(), "locked")?;
            io::stdout().flush()?;
            io::copy(&mut io::stdin(), &mut io::sink())?;
            return Ok(());
        }
        Command::Mcp { path } => {
            let p = Project::open(&path)?;
            let mut preview = operations::Session::default();
            return mcp::serve(
                io::stdin().lock(),
                io::stdout().lock(),
                operations::tools(),
                |name, args| operations::session(&p, &mut preview, name, args),
            );
        }
        Command::Run { path, port } => {
            let p = Project::open(&path)?;
            operations::build_game(&p)?;
            return preview::serve(&p, port);
        }
        Command::Serve { path, port } => return preview::serve(&Project::open(&path)?, port),
        Command::Info { path } => (path, json!({}), "project_info"),
        Command::Validate { path } => (path, json!({"op":"validate"}), "project_2d"),
        Command::Build { path } => (path, json!({"op":"build"}), "project_2d"),
        Command::Project2d { path, args } => (
            path,
            serde_json::from_str::<Value>(&args).context("project2d expects JSON")?,
            "project_2d",
        ),
        Command::New {
            path,
            lang,
            renderer,
            id,
            title,
            width,
            height,
        } => (
            path,
            json!({
                "op":"create", "language":lang.to_possible_value().unwrap().get_name(),
                "renderer":renderer.to_possible_value().unwrap().get_name(), "id":id, "title":title, "width":width, "height":height
            }),
            "project_2d",
        ),
    };
    if args["op"] == "create" {
        fs::create_dir_all(&path)?;
    }
    let p = Project::open(&path)?;
    let result = if command == "project_2d" && args["op"] == "build" {
        operations::build_game(&p)?
    } else {
        operations::session(&p, &mut operations::Session::default(), command, args)?
    };
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

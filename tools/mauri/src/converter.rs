//! Optional converters. Only requested source formats invoke a local tool.
use crate::{
    common::{sha, source_path},
    project::Project,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub struct Conversion {
    pub model: Vec<u8>,
    pub dependencies: Vec<(String, String)>,
    pub generator: Option<Value>,
    pub preview: Option<Vec<u8>>,
}

fn execute(cmd: &mut Command) -> Result<String> {
    let output = cmd
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("Cannot run {:?}", cmd.get_program()))?;
    ensure!(
        output.status.success(),
        "Conversion failed: {}",
        String::from_utf8_lossy(&output.stderr)
            .chars()
            .take(2048)
            .collect::<String>()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().into())
}

fn execute_sculta(cmd: &mut Command) -> Result<String> {
    execute(cmd).map_err(|err| {
        if err
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
        {
            anyhow::anyhow!(
                "Install the optional Sculta CLI or set SCULTA to its executable. See docs/sculta.md."
            )
        } else {
            err
        }
    })
}

pub fn convert(p: &Project, path: &str, sculta: bool, preview: bool) -> Result<Conversion> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let out = dir.join("model.glb");
    let src = p.read(path)?;
    let mut dependencies = vec![(path.to_string(), sha(&src))];
    let mut generator = None;
    let png = dir.join("preview.png");
    if sculta {
        let recipe = dir.join("source.sculta");
        fs::write(&recipe, &src)?;
        let tool = std::env::var_os("SCULTA").unwrap_or_else(|| "sculta".into());
        let version = execute_sculta(Command::new(&tool).arg("--version").current_dir(dir))?;
        generator = Some(json!({"name":"sculta","scope":"scene","version":version}));
        let mut cmd = Command::new(tool);
        cmd.current_dir(dir)
            .args(["eval", "--strict", "--no-fs", "--scene", "--out"])
            .arg(&out);
        if preview {
            cmd.arg("--render").arg(&png).args(["--size", "512"]);
        }
        execute_sculta(cmd.arg(recipe))?;
    } else {
        let app = Path::new("/Applications/Blender.app/Contents/MacOS/Blender");
        let binary = std::env::var_os("BLENDER")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                if app.is_file() {
                    app.into()
                } else {
                    "blender".into()
                }
            });
        let script = dir.join("export.py");
        let deps = dir.join("deps.json");
        fs::write(&script, include_bytes!("../../export-blend.py"))?;
        execute(
            Command::new(binary)
                .current_dir(dir)
                .args(["--background", "--factory-startup", "--disable-autoexec"])
                .arg(p.resolve(path)?)
                .args(["--python-exit-code", "1", "--python"])
                .arg(&script)
                .arg("--")
                .arg(&out)
                .arg(&deps),
        )?;
        for dep in serde_json::from_slice::<Vec<PathBuf>>(&fs::read(deps)?)? {
            let rel = dep
                .strip_prefix(p.root())
                .context("Blender dependency outside project")?
                .to_str()
                .context("Invalid dependency path")?
                .replace('\\', "/");
            source_path(&rel)?;
            dependencies.push((rel.clone(), sha(&p.read(&rel)?)));
        }
    }
    let preview = if preview {
        let data = fs::read(png)?;
        ensure!(
            data.starts_with(b"\x89PNG\r\n\x1a\n"),
            "Expected PNG preview"
        );
        Some(data)
    } else {
        None
    };
    Ok(Conversion {
        model: fs::read(out)?,
        dependencies,
        generator,
        preview,
    })
}

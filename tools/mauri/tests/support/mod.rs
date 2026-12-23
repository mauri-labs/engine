//! Shared host setup for standalone CLI integration tests.
//!
//! Copies `mauri` into a tempdir outside the checkout and runs it with a
//! cleared environment and empty `PATH`. On Windows, `SystemRoot` and `WINDIR`
//! are restored from the parent so Winsock can initialize. On Linux, a
//! process-local mutex is held for each `Host` lifetime so sibling test
//! threads cannot fork while another host is copying the executable.

use anyhow::{anyhow, Context, Result};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tempfile::TempDir;

#[cfg(target_os = "linux")]
use std::sync::{Mutex, MutexGuard};

#[cfg(target_os = "linux")]
static LINUX_EXEC_LOCK: Mutex<()> = Mutex::new(());

pub struct Host {
    pub root: TempDir,
    pub bin: PathBuf,
    #[cfg(target_os = "linux")]
    _linux_exec_lock: MutexGuard<'static, ()>,
}

impl Host {
    pub fn create() -> Result<Self> {
        #[cfg(target_os = "linux")]
        let linux_exec_lock = LINUX_EXEC_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let root = tempfile::tempdir().context("tempdir for host")?;
        let src = PathBuf::from(env!("CARGO_BIN_EXE_mauri"));
        let name = src
            .file_name()
            .ok_or_else(|| anyhow!("CARGO_BIN_EXE_mauri has no file name"))?;
        let bin = root.path().join(name);
        fs::copy(&src, &bin)
            .with_context(|| format!("copy {} -> {}", src.display(), bin.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&bin)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&bin, perms)?;
        }
        Ok(Self {
            root,
            bin,
            #[cfg(target_os = "linux")]
            _linux_exec_lock: linux_exec_lock,
        })
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args)
            .env_clear()
            .env("PATH", "")
            .current_dir(self.root.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            for key in ["SystemRoot", "WINDIR"] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
        }
        cmd
    }
}

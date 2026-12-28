//! JS ↔ Rust two-way SQLite snapshot+receipt compatibility.
//!
//! Lead: `cargo test -p engine-persistence --features sqlite -- --ignored world_interop`
//! Requires `bun` on PATH. Temp DB lives under tempfile; Rust removes it on drop.

#![cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
};

use engine_persistence::world_sqlite::SqliteWorldStore;
use engine_persistence::world_store::{Snapshot, WorldStore};

/// Bodies and ids shared with `qa/world-interop.mjs`.
mod fixture {
    pub const WORLD: &str = "harbor";
    pub const BOOT_REQUEST: &str = "boot";
    pub const SHIFT_REQUEST: &str = "shift";
    pub const BOOT_BODY: &str = r#"{"districts":["pier"],"owners":{"a":1}}"#;
    pub const SHIFT_BODY: &str = r#"{"districts":["pier","yard"],"owners":{"a":1}}"#;
}

mod paths {
    use super::*;

    pub fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    pub fn interop_script() -> PathBuf {
        repo_root().join("qa/world-interop.mjs")
    }
}

mod js {
    use super::*;

    /// Run one interop phase against the shared database path.
    pub fn run_phase(phase: &str, db: &Path) {
        let script = paths::interop_script();
        let output = Command::new("bun")
            .arg(&script)
            .arg(phase)
            .arg(db)
            .current_dir(paths::repo_root())
            .output()
            .unwrap_or_else(|err| panic!("spawn bun for {phase}: {err}"));
        assert!(
            output.status.success(),
            "bun {phase} failed (code {:?})\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
#[ignore = "needs Bun; lead runs with --include-ignored"]
fn js_rust_sqlite_snapshot_receipt_interop() {
    let dir = tempfile::tempdir().expect("tempdir for interop db");
    let db = dir.path().join("world.db");

    // JS creates the world via tools/district-sqlite.mjs.
    js::run_phase("seed", &db);

    {
        let store = SqliteWorldStore::open(&db).expect("open after JS seed");
        assert_eq!(
            store.load(fixture::WORLD).expect("load"),
            Some(Snapshot {
                revision: 1,
                body: fixture::BOOT_BODY.into(),
            })
        );

        // Exact replay of the JS receipt.
        assert_eq!(
            store
                .commit(
                    fixture::WORLD,
                    0,
                    fixture::BOOT_REQUEST,
                    fixture::BOOT_BODY,
                )
                .expect("exact replay"),
            1
        );
        assert_eq!(
            store.load(fixture::WORLD).unwrap().unwrap().revision,
            1,
            "exact replay must not rewrite the world"
        );

        // Stale expected revision is rejected.
        let stale = store
            .commit(fixture::WORLD, 0, "stale", r#"{"x":1}"#)
            .expect_err("stale expected must fail");
        assert_eq!(stale.kind(), ErrorKind::WouldBlock);

        // Rust commits the second snapshot.
        assert_eq!(
            store
                .commit(
                    fixture::WORLD,
                    1,
                    fixture::SHIFT_REQUEST,
                    fixture::SHIFT_BODY,
                )
                .expect("rust second commit"),
            2
        );
        assert_eq!(
            store.load(fixture::WORLD).unwrap(),
            Some(Snapshot {
                revision: 2,
                body: fixture::SHIFT_BODY.into(),
            })
        );
    }

    // JS confirms load + exact replay of both receipts.
    js::run_phase("confirm", &db);
}

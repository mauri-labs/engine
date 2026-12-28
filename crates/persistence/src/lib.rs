//! Versioned, game-owned checkpoints. Each slot refers to an authored scene.

use serde::{Deserialize, Serialize};
pub use serde_json::Value as SaveValue;

#[derive(Deserialize, Serialize)]
pub struct SaveDocument {
    pub format: u32,
    pub game: String,
    pub scene: String,
    pub version: u32,
    pub tick: u64,
    pub state: SaveValue,
}

impl SaveDocument {
    pub fn parse(text: &str, expected_game: &str) -> Result<Self, String> {
        let document: Self =
            serde_json::from_str(text).map_err(|e| format!("Invalid save: {e}"))?;
        document.validate(expected_game)?;
        Ok(document)
    }

    pub fn validate(&self, expected_game: &str) -> Result<(), String> {
        if self.format != 1 {
            return Err(format!("Unsupported save format {}", self.format));
        }
        if expected_game.is_empty() || self.game != expected_game {
            return Err("Save belongs to a different game".into());
        }
        if self.version == 0 || self.tick > (1u64 << 53) - 1 {
            return Err("Invalid save schema version or tick".into());
        }
        if self.scene.contains(['\\', ':', '?', '#'])
            || self.scene.chars().any(char::is_control)
            || self
                .scene
                .split('/')
                .any(|s| s.is_empty() || s == "." || s == "..")
        {
            return Err("Save scene must be a project-relative path".into());
        }
        Ok(())
    }
}


#[cfg(not(target_arch="wasm32"))]
mod save_files;
#[cfg(not(target_arch="wasm32"))]
pub use save_files::FileSlots;
pub mod district_state;

mod slots;
pub use slots::{validate_slot, MemorySlots, SlotStore};
#[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
mod sqlite;
#[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
pub use sqlite::SqliteSlots;

pub mod world_store;
#[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
pub mod world_sqlite;

pub mod scoped;
pub mod session;
#[cfg(not(target_arch="wasm32"))]
pub mod atomic;

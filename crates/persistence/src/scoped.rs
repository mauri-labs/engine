//! Typed scoped saves over SlotStore. Keys stay within the 1–64 slot charset.

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::{validate_slot, SaveDocument, SaveValue, SlotStore};

const MAX_ID: usize = 64;
const SECRET_MARKERS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "api_key",
    "api-key",
    "credential",
    "privatekey",
    "private_key",
    "authorization",
    "bearer",
];

/// Isolated save families. Each family occupies its own slot namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveKind {
    Settings,
    LocalProgress,
    World,
    Match,
    Replay,
}

impl SaveKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Settings => "st",
            Self::LocalProgress => "lp",
            Self::World => "wd",
            Self::Match => "mt",
            Self::Replay => "rp",
        }
    }
}

/// Bounded owner/game/world/profile/schema address plus a named record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveAddress {
    owner: String,
    game: String,
    world: String,
    profile: String,
    schema: u32,
    kind: SaveKind,
    slot: String,
}

impl SaveAddress {
    pub fn new(
        owner: &str,
        game: &str,
        world: &str,
        profile: &str,
        schema: u32,
        kind: SaveKind,
        slot: &str,
    ) -> Result<Self, String> {
        validate_scope_id("owner", owner)?;
        validate_scope_id("game", game)?;
        validate_scope_id("world", world)?;
        validate_scope_id("profile", profile)?;
        if schema == 0 {
            return Err("Invalid scope: schema must be at least 1".into());
        }
        validate_slot(slot).map_err(|e| format!("Invalid scope: {e}"))?;
        if contains_secret(slot) {
            return Err("Invalid scope: slot must not contain secrets".into());
        }
        Ok(Self {
            owner: owner.to_owned(),
            game: game.to_owned(),
            world: world.to_owned(),
            profile: profile.to_owned(),
            schema,
            kind,
            slot: slot.to_owned(),
        })
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }
    pub fn game(&self) -> &str {
        &self.game
    }
    pub fn world(&self) -> &str {
        &self.world
    }
    pub fn profile(&self) -> &str {
        &self.profile
    }
    pub fn schema(&self) -> u32 {
        self.schema
    }
    pub fn kind(&self) -> SaveKind {
        self.kind
    }
    pub fn slot(&self) -> &str {
        &self.slot
    }

    /// Compact key. The complete address in the record guards against collisions.
    pub fn slot_key(&self) -> Result<String, String> {
        let mut canonical = Vec::new();
        for part in [
            self.owner.as_str(),
            self.game.as_str(),
            self.world.as_str(),
            self.profile.as_str(),
            self.slot.as_str(),
            self.kind.prefix(),
        ] {
            canonical.extend_from_slice(&(part.len() as u32).to_le_bytes());
            canonical.extend_from_slice(part.as_bytes());
        }
        canonical.extend_from_slice(&self.schema.to_le_bytes());
        let key = format!("{}-{:032x}", self.kind.prefix(), fnv1a128(&canonical));
        validate_slot(&key).map_err(|e| format!("Invalid scope key: {e}"))?;
        Ok(key)
    }

    fn with_schema(&self, schema: u32) -> Result<Self, String> {
        Self::new(
            &self.owner,
            &self.game,
            &self.world,
            &self.profile,
            schema,
            self.kind,
            &self.slot,
        )
    }
}

/// Adapter that writes one SaveDocument per typed address.
pub struct ScopedSaves<S> {
    slots: S,
}

impl<S: SlotStore> ScopedSaves<S> {
    pub fn new(slots: S) -> Self {
        Self { slots }
    }

    pub fn slots(&self) -> &S {
        &self.slots
    }

    pub fn write(&self, address: &SaveAddress, document: &SaveDocument) -> Result<(), String> {
        let record = encode_record(address, document)?;
        let key = address.slot_key()?;
        self.guard_collision(&key, address)?;
        self.slots.write(&key, &record).map_err(|e| e.to_string())
    }

    pub fn read(&self, address: &SaveAddress) -> Result<SaveDocument, String> {
        let key = address.slot_key()?;
        let text = self.slots.read(&key).map_err(|e| e.to_string())?;
        decode_record(&text, address)
    }

    pub fn remove(&self, address: &SaveAddress) -> Result<(), String> {
        let key = address.slot_key()?;
        if let Ok(text) = self.slots.read(&key) {
            decode_record(&text, address)?;
        }
        self.slots.remove(&key).map_err(|e| e.to_string())
    }

    /// Upgrade through an explicit callback. The new document is validated before any write.
    pub fn upgrade<F>(
        &self,
        from: &SaveAddress,
        to_schema: u32,
        migrate: F,
    ) -> Result<SaveDocument, String>
    where
        F: FnOnce(&SaveDocument) -> Result<SaveDocument, String>,
    {
        if to_schema == 0 {
            return Err("Invalid scope: schema must be at least 1".into());
        }
        if to_schema <= from.schema {
            return Err("Schema upgrade requires a newer target schema".into());
        }
        let current = self.read(from)?;
        let next = migrate(&current)?;
        let target = from.with_schema(to_schema)?;
        encode_record(&target, &next)?;
        self.write(&target, &next)?;
        Ok(next)
    }

    fn guard_collision(&self, key: &str, address: &SaveAddress) -> Result<(), String> {
        match self.slots.read(key) {
            Ok(text) => {
                decode_record(&text, address)?;
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedRecord {
    owner: String,
    game: String,
    world: String,
    profile: String,
    schema: u32,
    kind: SaveKind,
    slot: String,
    document: SaveDocument,
}

fn encode_record(address: &SaveAddress, document: &SaveDocument) -> Result<String, String> {
    document.validate(address.game())?;
    if document.version != address.schema {
        return Err("Save schema does not match the requested scope".into());
    }
    reject_secrets_in_value(&document.state)?;
    let record = ScopedRecord {
        owner: address.owner.clone(),
        game: address.game.clone(),
        world: address.world.clone(),
        profile: address.profile.clone(),
        schema: address.schema,
        kind: address.kind,
        slot: address.slot.clone(),
        document: SaveDocument {
            format: document.format,
            game: document.game.clone(),
            scene: document.scene.clone(),
            version: document.version,
            tick: document.tick,
            state: document.state.clone(),
        },
    };
    serde_json::to_string(&record).map_err(|e| format!("Invalid save: {e}"))
}

fn decode_record(text: &str, address: &SaveAddress) -> Result<SaveDocument, String> {
    let record: ScopedRecord =
        serde_json::from_str(text).map_err(|e| format!("Invalid save: {e}"))?;
    if record.owner != address.owner
        || record.game != address.game
        || record.world != address.world
        || record.profile != address.profile
        || record.schema != address.schema
        || record.kind != address.kind
        || record.slot != address.slot
    {
        return Err("Save belongs to a different scope".into());
    }
    record.document.validate(address.game())?;
    if record.document.version != address.schema {
        return Err("Save schema does not match the requested scope".into());
    }
    reject_secrets_in_value(&record.document.state)?;
    Ok(record.document)
}

fn validate_scope_id(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > MAX_ID {
        return Err(format!(
            "Invalid scope: {label} must be 1–{MAX_ID} characters"
        ));
    }
    if value == "." || value == ".." {
        return Err(format!("Invalid scope: {label} is reserved"));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "Invalid scope: {label} contains whitespace or controls"
        ));
    }
    if value.contains(['\\', '/', ':', '?', '#', '@']) {
        return Err(format!(
            "Invalid scope: {label} contains a reserved character"
        ));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "Invalid scope: {label} must be lowercase ASCII letters, digits, '.', '_' or '-'"
        ));
    }
    if contains_secret(value) {
        return Err(format!("Invalid scope: {label} must not contain secrets"));
    }
    Ok(())
}

fn contains_secret(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    SECRET_MARKERS.iter().any(|marker| lower.contains(marker))
}

fn reject_secrets_in_value(value: &SaveValue) -> Result<(), String> {
    match value {
        Json::Object(map) => {
            for (key, child) in map {
                if contains_secret(key) {
                    return Err("Save must not contain secrets".into());
                }
                reject_secrets_in_value(child)?;
            }
        }
        Json::Array(items) => {
            for child in items {
                reject_secrets_in_value(child)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn fnv1a128(bytes: &[u8]) -> u128 {
    const OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
    const PRIME: u128 = 0x0000000001000000000000000000013B;
    let mut hash = OFFSET;
    for byte in bytes {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::{SaveAddress, SaveKind, ScopedSaves};
    use crate::{MemorySlots, SaveDocument, SlotStore};
    use serde_json::json;
    use std::cell::Cell;
    use std::io::{self, ErrorKind};

    fn document(game: &str, version: u32, state: serde_json::Value) -> SaveDocument {
        SaveDocument {
            format: 1,
            game: game.into(),
            scene: "levels/start.json".into(),
            version,
            tick: 4,
            state,
        }
    }

    fn address(owner: &str, kind: SaveKind, slot: &str) -> SaveAddress {
        SaveAddress::new(owner, "studio.demo", "harbor", "local", 1, kind, slot).unwrap()
    }

    #[test]
    fn typed_kinds_use_separate_slots() {
        let store = ScopedSaves::new(MemorySlots::default());
        let kinds = [
            SaveKind::Settings,
            SaveKind::LocalProgress,
            SaveKind::World,
            SaveKind::Match,
            SaveKind::Replay,
        ];
        for (i, kind) in kinds.iter().enumerate() {
            let addr = address("ada", *kind, "quick");
            let key = addr.slot_key().unwrap();
            crate::validate_slot(&key).unwrap();
            assert!(key.len() <= 64);
            store
                .write(&addr, &document("studio.demo", 1, json!({ "n": i })))
                .unwrap();
        }
        let mut keys = store.slots().list().unwrap();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), kinds.len());
        for (i, kind) in kinds.iter().enumerate() {
            let loaded = store.read(&address("ada", *kind, "quick")).unwrap();
            assert_eq!(loaded.state["n"], json!(i));
        }
    }

    #[test]
    fn guest_isolation_and_scope_check_on_read() {
        let store = ScopedSaves::new(MemorySlots::default());
        let guest = address("guest", SaveKind::LocalProgress, "quick");
        let player = address("ada", SaveKind::LocalProgress, "quick");
        store
            .write(
                &guest,
                &document("studio.demo", 1, json!({ "who": "guest" })),
            )
            .unwrap();
        store
            .write(
                &player,
                &document("studio.demo", 1, json!({ "who": "ada" })),
            )
            .unwrap();
        assert_eq!(store.read(&guest).unwrap().state["who"], "guest");
        assert_eq!(store.read(&player).unwrap().state["who"], "ada");
        assert_ne!(guest.slot_key().unwrap(), player.slot_key().unwrap());

        let guest_bytes = store.slots().read(&guest.slot_key().unwrap()).unwrap();
        store
            .slots()
            .write(&player.slot_key().unwrap(), &guest_bytes)
            .unwrap();
        let err = store.read(&player).err().expect("operation must fail");
        assert!(err.contains("different scope"), "{err}");
        assert_eq!(store.read(&guest).unwrap().state["who"], "guest");
    }

    #[test]
    fn invalid_keys_and_scope_fail_explicitly() {
        let long_slot = "a".repeat(65);
        let long_owner = "a".repeat(65);
        let cases = [
            ("", "studio.demo", "harbor", "local", 1u32, "quick"),
            ("Guest", "studio.demo", "harbor", "local", 1, "quick"),
            ("ada", "studio.demo", "harbor", "local", 0, "quick"),
            ("ada", "studio.demo", "harbor", "local", 1, ""),
            ("ada", "studio.demo", "harbor", "local", 1, "Quick"),
            ("ada", "studio.demo", "harbor", "local", 1, "a/b"),
            ("ada/../x", "studio.demo", "harbor", "local", 1, "quick"),
            ("password1", "studio.demo", "harbor", "local", 1, "quick"),
            (
                "ada",
                "studio.demo",
                "harbor",
                "local",
                1,
                long_slot.as_str(),
            ),
            (
                long_owner.as_str(),
                "studio.demo",
                "harbor",
                "local",
                1,
                "quick",
            ),
        ];
        for (owner, game, world, profile, schema, slot) in cases {
            let err = SaveAddress::new(
                owner,
                game,
                world,
                profile,
                schema,
                SaveKind::Settings,
                slot,
            )
            .err()
            .expect("operation must fail");
            assert!(
                err.contains("Invalid scope") || err.contains("slot"),
                "{err}"
            );
        }

        let store = ScopedSaves::new(MemorySlots::default());
        let addr = address("ada", SaveKind::Settings, "quick");
        let secret = document("studio.demo", 1, json!({ "password": "nope" }));
        assert!(store
            .write(&addr, &secret)
            .err()
            .expect("operation must fail")
            .contains("secrets"));
        assert!(store.slots().list().unwrap().is_empty());

        let wrong_game = document("other.game", 1, json!({ "ok": true }));
        assert!(store.write(&addr, &wrong_game).is_err());
        let wrong_schema = document("studio.demo", 2, json!({ "ok": true }));
        assert!(store.write(&addr, &wrong_schema).is_err());
    }

    #[test]
    fn schema_upgrade_validates_before_write() {
        let store = ScopedSaves::new(MemorySlots::default());
        let v1 = address("ada", SaveKind::World, "campaign");
        store
            .write(&v1, &document("studio.demo", 1, json!({ "level": 1 })))
            .unwrap();

        let failed = store.upgrade(&v1, 2, |_| {
            Ok(document("studio.demo", 2, json!({ "token": "abc" })))
        });
        assert!(failed
            .err()
            .expect("operation must fail")
            .contains("secrets"));
        let v2 = SaveAddress::new(
            "ada",
            "studio.demo",
            "harbor",
            "local",
            2,
            SaveKind::World,
            "campaign",
        )
        .unwrap();
        assert!(store.read(&v2).is_err());
        assert_eq!(store.read(&v1).unwrap().state["level"], 1);

        let upgraded = store
            .upgrade(&v1, 2, |doc| {
                let mut next = document("studio.demo", 2, json!({ "level": 2 }));
                next.tick = doc.tick;
                Ok(next)
            })
            .unwrap();
        assert_eq!(upgraded.version, 2);
        assert_eq!(store.read(&v2).unwrap().state["level"], 2);
        assert_eq!(store.read(&v1).unwrap().state["level"], 1);

        let bad_callback = store.upgrade(&v1, 3, |_| Err("migrate rejected".into()));
        assert_eq!(
            bad_callback.err().expect("operation must fail"),
            "migrate rejected"
        );
    }

    struct InterruptOnce {
        inner: MemorySlots,
        writes_left: Cell<u32>,
    }

    impl SlotStore for InterruptOnce {
        fn write(&self, slot: &str, text: &str) -> io::Result<()> {
            if self.writes_left.get() == 0 {
                return Err(io::Error::new(ErrorKind::Interrupted, "interrupted write"));
            }
            self.writes_left.set(self.writes_left.get() - 1);
            self.inner.write(slot, text)
        }
        fn read(&self, slot: &str) -> io::Result<String> {
            self.inner.read(slot)
        }
        fn remove(&self, slot: &str) -> io::Result<()> {
            self.inner.remove(slot)
        }
        fn list(&self) -> io::Result<Vec<String>> {
            self.inner.list()
        }
    }

    #[test]
    fn interrupted_write_keeps_previous_document() {
        let store = ScopedSaves::new(InterruptOnce {
            inner: MemorySlots::default(),
            writes_left: Cell::new(1),
        });
        let addr = address("guest", SaveKind::Replay, "last");
        store
            .write(&addr, &document("studio.demo", 1, json!({ "frame": 1 })))
            .unwrap();
        let err = store
            .write(&addr, &document("studio.demo", 1, json!({ "frame": 2 })))
            .err()
            .expect("operation must fail");
        assert!(err.contains("interrupted write"), "{err}");
        assert_eq!(store.read(&addr).unwrap().state["frame"], 1);
    }
}

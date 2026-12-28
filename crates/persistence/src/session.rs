//! Bounded revisioned session saves over [`ScopedSaves`] and [`MemorySlots`].
//!
//! Default is closed. [`SessionSaves::open`] binds one owner/game/world/profile.
//! [`put`] stages a complete JSON envelope; the host persists [`pending`] then
//! [`acknowledge`]s after a durable commit. [`close`] drops the session.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::ErrorKind;

use crate::scoped::{SaveAddress, SaveKind, ScopedSaves};
use crate::{MemorySlots, SaveDocument, SlotStore};

const FORMAT: u32 = 1;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_SLOTS: usize = 32;
const SCENE: &str = "session";

/// In-memory session adapter. Closed until [`SessionSaves::open`].
#[derive(Default)]
pub struct SessionSaves {
    open: Option<OpenSession>,
}

struct OpenSession {
    owner: String,
    game: String,
    world: String,
    profile: String,
    committed: u32,
    revision: u32,
    saves: ScopedSaves<MemorySlots>,
    index: BTreeMap<String, SlotRef>,
    pending: Option<String>,
}

#[derive(Clone)]
struct SlotRef {
    kind: SaveKind,
    slot: String,
    schema: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    format: u32,
    owner: String,
    game: String,
    world: String,
    profile: String,
    revision: u32,
    base: u32,
    slots: Vec<SlotRecord>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotRecord {
    kind: SaveKind,
    slot: String,
    schema: u32,
    json: Value,
}

impl SessionSaves {
    /// Bind a session. `serialized` restores a complete envelope when present.
    pub fn open(
        owner: &str,
        game: &str,
        world: &str,
        profile: &str,
        serialized: Option<&str>,
    ) -> Result<Self, String> {
        probe_scope(owner, game, world, profile)?;
        let mut session = OpenSession {
            owner: owner.to_owned(),
            game: game.to_owned(),
            world: world.to_owned(),
            profile: profile.to_owned(),
            committed: 0,
            revision: 0,
            saves: ScopedSaves::new(MemorySlots::default()),
            index: BTreeMap::new(),
            pending: None,
        };
        if let Some(text) = serialized {
            session.restore(text)?;
        }
        Ok(Self {
            open: Some(session),
        })
    }

    /// Load one slot. Missing records return `Ok(None)`. Closed sessions fail.
    pub fn read(&self, kind: SaveKind, slot: &str, schema: u32) -> Result<Option<String>, String> {
        let session = self.require_open()?;
        let address = session.address(kind, slot, schema)?;
        match session.read_state(&address)? {
            Some(state) => Ok(Some(
                serde_json::to_string(&state).map_err(|e| format!("Invalid save: {e}"))?,
            )),
            None => Ok(None),
        }
    }

    /// Stage JSON for one slot and expose a complete pending envelope.
    pub fn put(
        &mut self,
        kind: SaveKind,
        slot: &str,
        schema: u32,
        json: &str,
    ) -> Result<(), String> {
        let session = self.require_open_mut()?;
        if json.len() >= MAX_BYTES {
            return Err("Session save exceeds 1MiB".into());
        }
        let state: Value = serde_json::from_str(json).map_err(|e| format!("Invalid save: {e}"))?;
        let address = session.address(kind, slot, schema)?;
        let key = index_key(kind, slot, schema);
        let existed = session.index.contains_key(&key);
        if !existed && session.index.len() >= MAX_SLOTS {
            return Err("Session save exceeds 32 slots".into());
        }
        if session.revision == u32::MAX {
            return Err("Session revision overflow".into());
        }
        let previous = session.read_state(&address)?;
        let document = document(&session.game, schema, state)?;
        session.saves.write(&address, &document)?;
        session.index.insert(
            key.clone(),
            SlotRef {
                kind,
                slot: slot.to_owned(),
                schema,
            },
        );
        let next_revision = session.revision + 1;
        match session.encode(next_revision, session.committed) {
            Ok(envelope) => {
                session.revision = next_revision;
                session.pending = Some(envelope);
                Ok(())
            }
            Err(err) => {
                session.rollback(&address, &key, existed, previous)?;
                Err(err)
            }
        }
    }

    /// Complete serialized envelope waiting for a durable commit.
    pub fn pending(&self) -> Option<&str> {
        self.open
            .as_ref()
            .and_then(|session| session.pending.as_deref())
    }

    /// The revision persisted before this batch. Native writers compare it
    /// under the file lock before replacing the envelope.
    pub fn committed_revision(&self) -> Result<u32, String> {
        Ok(self.require_open()?.committed)
    }

    /// Mark the pending envelope as committed. No-op when nothing is pending.
    pub fn acknowledge(&mut self) {
        if let Some(session) = self.open.as_mut() {
            if session.pending.is_some() {
                session.committed = session.revision;
                session.pending = None;
            }
        }
    }

    /// Drop slots, revision state and the open binding.
    pub fn close(&mut self) {
        self.open = None;
    }

    fn require_open(&self) -> Result<&OpenSession, String> {
        self.open.as_ref().ok_or_else(|| "Session is closed".into())
    }

    fn require_open_mut(&mut self) -> Result<&mut OpenSession, String> {
        self.open.as_mut().ok_or_else(|| "Session is closed".into())
    }
}

impl OpenSession {
    fn address(&self, kind: SaveKind, slot: &str, schema: u32) -> Result<SaveAddress, String> {
        SaveAddress::new(
            &self.owner,
            &self.game,
            &self.world,
            &self.profile,
            schema,
            kind,
            slot,
        )
    }

    fn restore(&mut self, text: &str) -> Result<(), String> {
        if text.len() >= MAX_BYTES {
            return Err("Session save exceeds 1MiB".into());
        }
        let envelope: Envelope =
            serde_json::from_str(text).map_err(|e| format!("Invalid save: {e}"))?;
        envelope.validate_header(&self.owner, &self.game, &self.world, &self.profile)?;
        if envelope.slots.len() > MAX_SLOTS {
            return Err("Session save exceeds 32 slots".into());
        }
        for record in &envelope.slots {
            let address = self.address(record.kind, &record.slot, record.schema)?;
            let key = index_key(record.kind, &record.slot, record.schema);
            if self.index.contains_key(&key) {
                return Err("Invalid save: duplicate slot".into());
            }
            let document = document(&self.game, record.schema, record.json.clone())?;
            self.saves.write(&address, &document)?;
            self.index.insert(
                key,
                SlotRef {
                    kind: record.kind,
                    slot: record.slot.clone(),
                    schema: record.schema,
                },
            );
        }
        self.committed = envelope.revision;
        self.revision = envelope.revision;
        self.pending = None;
        Ok(())
    }

    fn encode(&self, revision: u32, base: u32) -> Result<String, String> {
        let mut slots = Vec::with_capacity(self.index.len());
        for slot in self.index.values() {
            let address = self.address(slot.kind, &slot.slot, slot.schema)?;
            let document = self.saves.read(&address)?;
            slots.push(SlotRecord {
                kind: slot.kind,
                slot: slot.slot.clone(),
                schema: slot.schema,
                json: document.state,
            });
        }
        let envelope = Envelope {
            format: FORMAT,
            owner: self.owner.clone(),
            game: self.game.clone(),
            world: self.world.clone(),
            profile: self.profile.clone(),
            revision,
            base,
            slots,
        };
        let text = serde_json::to_string(&envelope).map_err(|e| format!("Invalid save: {e}"))?;
        if text.len() >= MAX_BYTES {
            return Err("Session save exceeds 1MiB".into());
        }
        Ok(text)
    }

    fn read_state(&self, address: &SaveAddress) -> Result<Option<Value>, String> {
        let key = address.slot_key()?;
        match self.saves.slots().read(&key) {
            Ok(_) => Ok(Some(self.saves.read(address)?.state)),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }

    fn rollback(
        &mut self,
        address: &SaveAddress,
        key: &str,
        existed: bool,
        previous: Option<Value>,
    ) -> Result<(), String> {
        if existed {
            let schema = address.schema();
            let state = previous.ok_or_else(|| "Invalid save: missing prior slot".to_string())?;
            let document = document(&self.game, schema, state)?;
            self.saves.write(address, &document)
        } else {
            self.index.remove(key);
            self.saves.remove(address)
        }
    }
}

impl Envelope {
    fn validate_header(
        &self,
        owner: &str,
        game: &str,
        world: &str,
        profile: &str,
    ) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!("Unsupported save format {}", self.format));
        }
        if self.owner != owner
            || self.game != game
            || self.world != world
            || self.profile != profile
        {
            return Err("Save belongs to a different scope".into());
        }
        if self.base > self.revision {
            return Err("Invalid save: expected base revision".into());
        }
        if self.revision == 0 {
            if self.base != 0 || !self.slots.is_empty() {
                return Err("Invalid save: expected base revision".into());
            }
        } else if self.slots.is_empty() {
            return Err("Invalid save: empty revision".into());
        }
        Ok(())
    }
}

fn probe_scope(owner: &str, game: &str, world: &str, profile: &str) -> Result<(), String> {
    SaveAddress::new(
        owner,
        game,
        world,
        profile,
        1,
        SaveKind::Settings,
        "session",
    )
    .map(|_| ())
}

fn document(game: &str, schema: u32, state: Value) -> Result<SaveDocument, String> {
    let document = SaveDocument {
        format: FORMAT,
        game: game.to_owned(),
        scene: SCENE.into(),
        version: schema,
        tick: 0,
        state,
    };
    document.validate(game)?;
    Ok(document)
}

fn index_key(kind: SaveKind, slot: &str, schema: u32) -> String {
    let tag = match kind {
        SaveKind::Settings => "settings",
        SaveKind::LocalProgress => "local_progress",
        SaveKind::World => "world",
        SaveKind::Match => "match",
        SaveKind::Replay => "replay",
    };
    format!("{tag}:{slot}:{schema}")
}

#[cfg(test)]
mod tests {
    use super::SessionSaves;
    use crate::scoped::SaveKind;
    use serde_json::Value;

    fn open() -> SessionSaves {
        SessionSaves::open("ada", "studio.demo", "harbor", "local", None).unwrap()
    }

    fn envelope(session: &SessionSaves) -> Value {
        serde_json::from_str(session.pending().expect("pending envelope")).unwrap()
    }

    #[test]
    fn default_is_closed_and_fails_closed() {
        let mut session = SessionSaves::default();
        assert!(session.pending().is_none());
        assert_eq!(
            session
                .read(SaveKind::Settings, "quick", 1)
                .err()
                .expect("closed read"),
            "Session is closed"
        );
        assert_eq!(
            session
                .put(SaveKind::Settings, "quick", 1, r#"{"ok":true}"#)
                .err()
                .expect("closed put"),
            "Session is closed"
        );
        session.acknowledge();
        session.close();
        assert!(session
            .read(SaveKind::Settings, "quick", 1)
            .err()
            .expect("still closed")
            .contains("closed"));
    }

    #[test]
    fn put_read_pending_acknowledge_and_revision() {
        let mut session = open();
        assert_eq!(
            session.read(SaveKind::LocalProgress, "quick", 1).unwrap(),
            None
        );
        session
            .put(SaveKind::LocalProgress, "quick", 1, r#"{"n":1}"#)
            .unwrap();
        assert_eq!(
            session
                .read(SaveKind::LocalProgress, "quick", 1)
                .unwrap()
                .unwrap(),
            r#"{"n":1}"#
        );
        let first = envelope(&session);
        assert_eq!(first["revision"], 1);
        assert_eq!(first["base"], 0);
        assert_eq!(first["owner"], "ada");
        assert_eq!(first["slots"].as_array().unwrap().len(), 1);

        session
            .put(SaveKind::Settings, "audio", 1, r#"{"mute":false}"#)
            .unwrap();
        let second = envelope(&session);
        assert_eq!(second["revision"], 2);
        assert_eq!(second["base"], 0);
        session.acknowledge();
        assert!(session.pending().is_none());
        assert_eq!(
            session
                .read(SaveKind::Settings, "audio", 1)
                .unwrap()
                .unwrap(),
            r#"{"mute":false}"#
        );

        session
            .put(SaveKind::LocalProgress, "quick", 1, r#"{"n":2}"#)
            .unwrap();
        let third = envelope(&session);
        assert_eq!(third["revision"], 3);
        assert_eq!(third["base"], 2);
    }

    #[test]
    fn reopen_restores_complete_envelope_and_isolates_owner() {
        let mut session = open();
        session
            .put(SaveKind::World, "campaign", 1, r#"{"level":4}"#)
            .unwrap();
        session.acknowledge();
        session
            .put(SaveKind::World, "campaign", 1, r#"{"level":5}"#)
            .unwrap();
        let blob = session.pending().unwrap().to_owned();

        let restored =
            SessionSaves::open("ada", "studio.demo", "harbor", "local", Some(&blob)).unwrap();
        assert!(restored.pending().is_none());
        assert_eq!(
            restored
                .read(SaveKind::World, "campaign", 1)
                .unwrap()
                .unwrap(),
            r#"{"level":5}"#
        );

        let mismatch = SessionSaves::open("guest", "studio.demo", "harbor", "local", Some(&blob));
        assert!(mismatch
            .err()
            .expect("owner isolation")
            .contains("different scope"));

        let other = SessionSaves::open("guest", "studio.demo", "harbor", "local", None).unwrap();
        assert_eq!(other.read(SaveKind::World, "campaign", 1).unwrap(), None);
    }

    #[test]
    fn rejects_unknown_secrets_limits_and_invalid_input() {
        let mut session = open();
        assert!(session
            .put(SaveKind::Settings, "quick", 0, r#"{"ok":true}"#)
            .is_err());
        assert!(session
            .put(SaveKind::Settings, "Quick", 1, r#"{"ok":true}"#)
            .is_err());
        assert!(session
            .put(SaveKind::Settings, "quick", 1, "not-json")
            .is_err());
        assert!(session
            .put(SaveKind::Settings, "quick", 1, r#"{"password":"nope"}"#)
            .err()
            .expect("secrets")
            .contains("secrets"));
        assert!(session.pending().is_none());

        for i in 0..32 {
            session
                .put(SaveKind::Replay, &format!("s{i}"), 1, r#"{"i":1}"#)
                .unwrap();
            session.acknowledge();
        }
        assert!(session
            .put(SaveKind::Replay, "s32", 1, r#"{"i":1}"#)
            .err()
            .expect("slot cap")
            .contains("32"));

        let huge = format!(r#"{{"blob":"{}"}}"#, "a".repeat(1024 * 1024));
        let mut fresh = open();
        assert!(fresh
            .put(SaveKind::Match, "big", 1, &huge)
            .err()
            .expect("size cap")
            .contains("1MiB"));

        let unknown = r#"{"format":1,"owner":"ada","game":"studio.demo","world":"harbor","profile":"local","revision":1,"base":0,"slots":[{"kind":"world","slot":"campaign","schema":1,"json":{"level":1}}],"extra":true}"#;
        assert!(
            SessionSaves::open("ada", "studio.demo", "harbor", "local", Some(unknown))
                .err()
                .expect("deny unknown")
                .contains("Invalid save")
        );

        let bad_base = r#"{"format":1,"owner":"ada","game":"studio.demo","world":"harbor","profile":"local","revision":1,"base":2,"slots":[{"kind":"world","slot":"campaign","schema":1,"json":{"level":1}}]}"#;
        assert!(
            SessionSaves::open("ada", "studio.demo", "harbor", "local", Some(bad_base))
                .err()
                .expect("base revision")
                .contains("base revision")
        );
    }

    #[test]
    fn close_clears_and_kinds_stay_separate() {
        let mut session = open();
        session
            .put(SaveKind::Settings, "quick", 1, r#"{"who":"settings"}"#)
            .unwrap();
        session
            .put(SaveKind::Match, "quick", 1, r#"{"who":"match"}"#)
            .unwrap();
        assert_eq!(
            session
                .read(SaveKind::Settings, "quick", 1)
                .unwrap()
                .unwrap(),
            r#"{"who":"settings"}"#
        );
        assert_eq!(
            session.read(SaveKind::Match, "quick", 1).unwrap().unwrap(),
            r#"{"who":"match"}"#
        );
        session.close();
        assert!(session.pending().is_none());
        assert!(session.read(SaveKind::Settings, "quick", 1).is_err());
        let reopened = open();
        assert_eq!(reopened.read(SaveKind::Settings, "quick", 1).unwrap(), None);
    }
}

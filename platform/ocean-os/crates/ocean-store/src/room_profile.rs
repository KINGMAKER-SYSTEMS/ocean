//! Rooms Phase 2 Stage 2b — the durable room profile.
//!
//! See `docs/specs/2026-09-08-ocean-rooms-phase2-room-profile-and-contributed-folders-manifest.md` §2.1.
//!
//! A profile DECLARES what a room's work depends on: repository references,
//! tool references, and named credential slots with an ordered list of places
//! to look. The owner-only agent-mention opt-in is the sole convening policy;
//! declarations grant no execution authority and contain no secrets. The
//! `resolvers` on a slot say *where to look*; what was found is computed by the
//! daemon at read/admission time and never stored.
//!
//! Writes are operator decisions and replay-safe under the same rule as the
//! Phase 1 binding: a `decision_id` presented twice with identical content is
//! idempotent (no revision bump, no audit row); presented with different
//! content it is refused. The decision namespace is room-wide across BOTH
//! ledgers — a decision that authorized an agent can never be reused to write
//! a profile, and vice versa.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use ocean_core::{RoomKey, RoomMessage, RoomMessageKind, RoomParticipantKind};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::{
    fmt_ts, parse_canonical_u64_text, parse_ts, MessageDraft, Result, RoomStoreError,
    SqliteRoomStore,
};

/// One repository the room's work is about. `remote` is a URL, never a local
/// path; `resource_id` optionally names the contributed folder (Stage 2c) that
/// is this repo's checkout on this node. Ruling §11.2: a repo may have no
/// folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRef {
    pub alias: String,
    pub remote: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
}

/// Which kind of tool surface a [`ToolRef`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolRefKind {
    Mcp,
    Plugin,
    Builtin,
}

impl ToolRefKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Plugin => "plugin",
            Self::Builtin => "builtin",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "mcp" => Some(Self::Mcp),
            "plugin" => Some(Self::Plugin),
            "builtin" => Some(Self::Builtin),
            _ => None,
        }
    }
}

/// One tool server or plugin the room's agents may be allowed to use.
/// `allowed` is an explicit tool-name allowlist; empty means none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRef {
    pub kind: ToolRefKind,
    pub name: String,
    #[serde(default)]
    pub allowed: Vec<String>,
}

/// One named credential the room's work needs. `resolvers` is an ordered list
/// of `scheme:target` strings (`oauth:claude-code`, `env:GH_TOKEN`,
/// `keychain:ocean/GH_TOKEN`); the daemon walks it on the executing node and
/// reports a STATUS, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialSlot {
    pub name: String,
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub required: bool,
    pub resolvers: Vec<String>,
}

/// The durable profile row for one room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomProfile {
    pub room_id: RoomKey,
    /// Bumped on every write that changes content. An idempotent replay does
    /// not bump it.
    pub revision: u64,
    pub repos: Vec<RepoRef>,
    pub tools: Vec<ToolRef>,
    pub credential_slots: Vec<CredentialSlot>,
    /// Room-wide fallback folder for a turn's cwd (manifest §5).
    pub default_resource_id: Option<String>,
    /// Per-agent folder, consulted before `default_resource_id` (ruling §11.4).
    pub agent_defaults: BTreeMap<String, String>,
    pub agent_mention_convening: bool,
    /// Operator principal id that made the most recent write.
    pub updated_by: String,
    pub updated_at: DateTime<Utc>,
    pub decision_id: String,
    pub request_digest: String,
}

/// One operator-approved profile write. `request_digest` is computed by the
/// caller over the canonical approved content; the store compares it but never
/// derives it, exactly as [`super::AuthorizeAgentInput`] does.
#[derive(Debug, Clone)]
pub struct PutRoomProfileInput {
    pub repos: Vec<RepoRef>,
    pub tools: Vec<ToolRef>,
    pub credential_slots: Vec<CredentialSlot>,
    pub default_resource_id: Option<String>,
    pub agent_defaults: BTreeMap<String, String>,
    pub agent_mention_convening: bool,
    pub updated_by: String,
    pub decision_id: String,
    pub request_digest: String,
}

/// DDL for profile decisions and the durable confirmed agent-turn guard. Appended to the store's idempotent
/// `CREATE TABLE IF NOT EXISTS` batch by [`SqliteRoomStore::open`].
pub(super) const ROOM_PROFILE_DDL: &str = r#"
    CREATE INDEX IF NOT EXISTS idx_messages_federated_agent ON messages(room_id)
        WHERE federated IS NOT NULL AND author_kind = 'agent';
    CREATE TABLE IF NOT EXISTS room_agent_convening (
        room_id TEXT PRIMARY KEY REFERENCES rooms(id) ON DELETE CASCADE,
        enabled INTEGER NOT NULL DEFAULT 0,
        turns INTEGER NOT NULL CHECK(turns BETWEEN 0 AND 6),
        reservations TEXT NOT NULL DEFAULT '[]'
    );
    -- Rooms Phase 2b: one declarative profile per room. Every JSON column is
    -- a canonical serde encoding of the matching ocean-store type; nothing in
    -- this table is a secret and nothing in it is federated.
    CREATE TABLE IF NOT EXISTS room_profiles (
        room_id             TEXT NOT NULL PRIMARY KEY REFERENCES rooms(id) ON DELETE CASCADE,
        revision            TEXT NOT NULL,   -- canonical decimal u64
        repos               TEXT NOT NULL,   -- JSON [RepoRef]
        tools               TEXT NOT NULL,   -- JSON [ToolRef]
        credential_slots    TEXT NOT NULL,   -- JSON [CredentialSlot]
        default_resource_id TEXT,
        agent_defaults      TEXT NOT NULL,   -- JSON {agent_member_id: resource_id}
        updated_by          TEXT NOT NULL,   -- operator principal id
        updated_at          TEXT NOT NULL,   -- RFC3339
        decision_id         TEXT NOT NULL,
        request_digest      TEXT NOT NULL
    );

    -- Immutable replay ledger for profile writes, mirroring
    -- room_agent_decisions. A consumed decision stays here forever so the
    -- same id can never approve different content later.
    CREATE TABLE IF NOT EXISTS room_profile_decisions (
        room_id        TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
        decision_id    TEXT NOT NULL,
        request_digest TEXT NOT NULL,
        consumed_at    TEXT NOT NULL,
        PRIMARY KEY (room_id, decision_id)
    );
"#;

fn encode<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| RoomStoreError::Encode(e.to_string()))
}

fn decode<T: for<'de> Deserialize<'de>>(raw: &str, what: &str) -> Result<T> {
    serde_json::from_str(raw)
        .map_err(|e| RoomStoreError::Encode(format!("bad {what} JSON in room_profiles: {e}")))
}

impl SqliteRoomStore {
    // Historical Human rows have no roster proof; none may seed a reset.
    // This table replaces the profile-column migration: CREATE IF NOT EXISTS
    // is serialized by SQLite and cannot race an ALTER on concurrent opens.
    pub(super) fn agent_guard_on(
        conn: &rusqlite::Connection,
        key: &RoomKey,
    ) -> Result<(usize, bool, Vec<String>)> {
        let existing: Option<(usize, bool, String)> = conn
            .query_row(
                "SELECT turns, enabled, reservations FROM room_agent_convening WHERE room_id = ?1",
                params![key.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((turns, enabled, pending)) = existing {
            return Ok((turns, enabled, decode(&pending, "reservations")?));
        }
        conn.execute(
            "INSERT INTO room_agent_convening (room_id, turns)
             SELECT ?1, COUNT(*) FROM (SELECT 1 FROM messages
             WHERE room_id = ?1 AND federated IS NOT NULL AND author_kind = 'agent' LIMIT 6)",
            params![key.as_str()],
        )?;
        Self::agent_guard_on(conn, key)
    }

    // Called before first credential installation, in that same transaction.
    pub(super) fn bootstrap_agent_policy_on(
        conn: &rusqlite::Connection,
        key: &RoomKey,
        member: &str,
    ) -> Result<()> {
        let decision: Option<String> = conn.query_row(
            "SELECT p.decision_id FROM room_profiles p JOIN room_agent_convening c USING(room_id)
             WHERE p.room_id = ?1 AND c.enabled = 1
             AND NOT EXISTS(SELECT 1 FROM room_federation WHERE room_id = ?1)",
            params![key.as_str()], |r| r.get(0),
        ).optional()?;
        if let Some(decision) = decision {
            conn.execute(
                "UPDATE room_agent_convening SET enabled = 0 WHERE room_id = ?1",
                params![key.as_str()],
            )?;
            if !Self::room_policy_owner_on(conn, key, Some(member))? {
                return Ok(());
            }
            Self::allocate_outbox_pending_on(
                conn,
                key,
                member,
                &format!("agent-policy:{decision}"),
                "message",
                serde_json::json!({"body":"ocean:agent-mention-policy:v1:true"}),
                vec![],
            )?;
        }
        Ok(())
    }

    pub(super) fn ingest_agent_policy_on(
        conn: &rusqlite::Connection,
        key: &RoomKey,
        event: &super::ConfirmedEvent,
    ) -> Result<bool> {
        let Some(value) = event.body.strip_prefix("ocean:agent-mention-policy:v1:") else {
            return Ok(false);
        };
        // Only the authenticated Owner can project this policy-only decision.
        if let Ok(enabled) = value.parse::<bool>() {
            if event.author_kind_confirmed
                && event.author_kind == RoomParticipantKind::Human
                && Self::room_policy_owner_on(conn, key, Some(&event.author_id))?
            {
                conn.execute(
                    "UPDATE room_agent_convening SET enabled = ?2 WHERE room_id = ?1",
                    params![key.as_str(), enabled],
                )?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Stored effective policy, including authenticated Owner projections.
    pub fn agent_mention_convening(&self, key: &RoomKey) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT COALESCE((SELECT enabled FROM room_agent_convening WHERE room_id = ?1), 0)",
            params![key.as_str()],
            |r| r.get(0),
        )?)
    }

    // `member = None` proves the local credential (or Local room owner);
    // a projected decision must instead prove its authenticated ledger author.
    fn room_policy_owner_on(
        conn: &rusqlite::Connection,
        key: &RoomKey,
        member: Option<&str>,
    ) -> Result<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_access a
                LEFT JOIN room_federation f ON f.room_id = a.room_id,
                json_each(a.member_projection) m
             WHERE a.room_id = ?1 AND a.state IN ('live', 'recovering')
               AND json_extract(m.value, '$.member_id') = COALESCE(?2, f.local_human_member_id)
               AND json_extract(m.value, '$.actor_type') = 'user'
               AND json_extract(m.value, '$.role_in_room') = 'owner')
             OR (?2 IS NULL AND NOT EXISTS(SELECT 1 FROM room_access WHERE room_id = ?1 AND state != 'local')
                 AND EXISTS(SELECT 1 FROM room_local_roles r JOIN participants p
                     ON p.room_id = r.room_id AND p.id = r.member_id
                     WHERE r.room_id = ?1 AND r.role = 'owner' AND p.kind = 'human'))",
            params![key.as_str(), member], |r| r.get(0),
        )?)
    }

    /// The room's profile, or `None` when the room has never had one written.
    /// Unknown room is an error, not `None`, so a caller cannot mistake
    /// "no such room" for "no profile yet".
    pub fn room_profile(&self, key: &RoomKey) -> Result<Option<RoomProfile>> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM rooms WHERE id = ?1",
                params![key.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(RoomStoreError::UnknownRoom(key.clone()));
        }
        self.conn
            .query_row(
                "SELECT revision, repos, tools, credential_slots, default_resource_id,
                        agent_defaults, updated_by, updated_at, decision_id, request_digest,
                        COALESCE((SELECT enabled FROM room_agent_convening WHERE room_id = ?1), 0)
                   FROM room_profiles WHERE room_id = ?1",
                params![key.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, String>(9)?,
                        row.get::<_, bool>(10)?,
                    ))
                },
            )
            .optional()?
            .map(
                |(
                    revision,
                    repos,
                    tools,
                    slots,
                    default_resource_id,
                    agent_defaults,
                    updated_by,
                    updated_at,
                    decision_id,
                    request_digest,
                    agent_mention_convening,
                )| {
                    Ok(RoomProfile {
                        room_id: key.clone(),
                        revision: parse_canonical_u64_text(&revision)?,
                        repos: decode(&repos, "repos")?,
                        tools: decode(&tools, "tools")?,
                        credential_slots: decode(&slots, "credential_slots")?,
                        default_resource_id,
                        agent_defaults: decode(&agent_defaults, "agent_defaults")?,
                        agent_mention_convening,
                        updated_by,
                        updated_at: parse_ts(&updated_at)?,
                        decision_id,
                        request_digest,
                    })
                },
            )
            .transpose()
    }

    /// Whether `decision_id` has already been consumed in this room by ANY
    /// authority ledger, and with what digest. The namespace is room-wide so
    /// one approval can never be replayed across authority kinds.
    pub fn room_profile_decision(
        &self,
        key: &RoomKey,
        decision_id: &str,
    ) -> Result<Option<String>> {
        super::room_resources::consumed_decision_on(&self.conn, key, decision_id)
    }

    /// Write the room's profile under one operator decision.
    ///
    /// Returns `(profile, changed, audit)`. `changed` is false and `audit` is
    /// `None` for an exact replay. A replay with different content, or a
    /// decision id already consumed by the agent-binding ledger, is refused
    /// with [`RoomStoreError::DecisionReplayMismatch`] and writes nothing.
    pub fn put_room_profile(
        &mut self,
        key: &RoomKey,
        input: PutRoomProfileInput,
        now: DateTime<Utc>,
    ) -> Result<(RoomProfile, bool, Option<RoomMessage>)> {
        if input.decision_id.trim().is_empty()
            || input.request_digest.trim().is_empty()
            || input.updated_by.trim().is_empty()
        {
            return Err(RoomStoreError::Encode(
                "decision id, request digest, and updated_by are required".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM rooms WHERE id = ?1 AND closed_at IS NULL",
                params![key.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(RoomStoreError::UnknownRoom(key.clone()));
        }

        // Replay check FIRST, across both ledgers, before any content is
        // compared: a consumed id with a different digest is a refusal even
        // if the current row happens to already carry the new content.
        let prior_profile: Option<String> = tx
            .query_row(
                "SELECT request_digest FROM room_profile_decisions
                  WHERE room_id = ?1 AND decision_id = ?2",
                params![key.as_str(), input.decision_id],
                |row| row.get(0),
            )
            .optional()?;
        let prior_any = super::room_resources::consumed_decision_on(&tx, key, &input.decision_id)?;
        if prior_any.is_some() && prior_profile.is_none() {
            // Consumed by another ledger: an approval for one authority kind
            // never mints another, whatever its digest.
            return Err(RoomStoreError::DecisionReplayMismatch {
                room: key.clone(),
                decision_id: input.decision_id,
            });
        }
        if let Some(prior_digest) = prior_profile {
            if prior_digest != input.request_digest {
                return Err(RoomStoreError::DecisionReplayMismatch {
                    room: key.clone(),
                    decision_id: input.decision_id,
                });
            }
            drop(tx);
            let current = self.room_profile(key)?.ok_or_else(|| {
                RoomStoreError::Encode("consumed decision without a profile row".into())
            })?;
            return Ok((current, false, None));
        }

        let current_opt_in: bool = tx.query_row(
            "SELECT COALESCE((SELECT enabled FROM room_agent_convening WHERE room_id = ?1), 0)",
            params![key.as_str()],
            |r| r.get(0),
        )?;
        if (input.agent_mention_convening || current_opt_in)
            && !Self::room_policy_owner_on(&tx, key, None)?
        {
            return Err(RoomStoreError::InvalidAgentOwner {
                agent: key.as_str().to_string(),
                owner: input.updated_by.clone(),
                reason: "room_owner_required".into(),
            });
        }

        // A profile's grant references and decision must be checked in the
        // same write transaction. Otherwise a revoke can commit after a
        // separate caller-side check and before this profile is persisted.
        super::room_resources::validate_profile_resource_refs_on(
            &tx,
            key,
            input
                .repos
                .iter()
                .filter_map(|repo| repo.resource_id.clone())
                .chain(input.default_resource_id.clone())
                .chain(input.agent_defaults.values().cloned()),
            now,
        )?;

        let existing_revision: Option<String> = tx
            .query_row(
                "SELECT revision FROM room_profiles WHERE room_id = ?1",
                params![key.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let created = existing_revision.is_none();
        let revision = match existing_revision {
            Some(raw) => parse_canonical_u64_text(&raw)?.saturating_add(1),
            None => 1,
        };

        let repos = encode(&input.repos)?;
        let tools = encode(&input.tools)?;
        let slots = encode(&input.credential_slots)?;
        let agent_defaults = encode(&input.agent_defaults)?;
        let updated_at = fmt_ts(now);
        tx.execute(
            "INSERT INTO room_profiles (
                room_id, revision, repos, tools, credential_slots, default_resource_id,
                agent_defaults, updated_by, updated_at, decision_id, request_digest
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(room_id) DO UPDATE SET
                revision = excluded.revision,
                repos = excluded.repos,
                tools = excluded.tools,
                credential_slots = excluded.credential_slots,
                default_resource_id = excluded.default_resource_id,
                agent_defaults = excluded.agent_defaults,
                updated_by = excluded.updated_by,
                updated_at = excluded.updated_at,
                decision_id = excluded.decision_id,
                request_digest = excluded.request_digest",
            params![
                key.as_str(),
                revision.to_string(),
                repos,
                tools,
                slots,
                input.default_resource_id,
                agent_defaults,
                input.updated_by,
                updated_at,
                input.decision_id,
                input.request_digest,
            ],
        )?;
        tx.execute(
            "INSERT INTO room_profile_decisions (room_id, decision_id, request_digest, consumed_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                key.as_str(),
                input.decision_id,
                input.request_digest,
                fmt_ts(now)
            ],
        )?;

        if input.agent_mention_convening != current_opt_in
            || Self::room_policy_owner_on(&tx, key, None)?
        {
            Self::agent_guard_on(&tx, key)?;
            let local: Option<String> = tx
                .query_row(
                    "SELECT local_human_member_id FROM room_federation WHERE room_id = ?1",
                    params![key.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(owner) = local {
                Self::allocate_outbox_pending_on(
                    &tx,
                    key,
                    &owner,
                    &format!("agent-policy:{}", input.decision_id),
                    "message",
                    serde_json::json!({"body":format!("ocean:agent-mention-policy:v1:{}", input.agent_mention_convening)}),
                    vec![],
                )?;
            } else {
                tx.execute(
                    "UPDATE room_agent_convening SET enabled = ?2 WHERE room_id = ?1",
                    params![key.as_str(), input.agent_mention_convening],
                )?;
            }
        }

        // Content-minimal audit (manifest §8): actor, action, revision, and
        // COUNTS. No remote, no slot name, no resolver — the row is a ledger
        // of that a write happened, not a copy of what was written.
        let audit_body = serde_json::to_string(&serde_json::json!({
            "type": if created { "room.profile.created" } else { "room.profile.updated" },
            "room_id": key.as_str(),
            "revision": revision.to_string(),
            "updated_by": input.updated_by,
            "decision_id": input.decision_id,
            "repos": input.repos.len(),
            "tools": input.tools.len(),
            "credential_slots": input.credential_slots.len(),
        }))
        .map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        let audit = Self::insert_message_on(
            &tx,
            key,
            MessageDraft {
                author_id: "system",
                author_kind: RoomParticipantKind::System,
                kind: RoomMessageKind::System,
                body: &audit_body,
                thread_parent_seq: None,
                session_id: None,
                attachment_id: None,
            },
            now,
        )?;
        Self::touch_on(&tx, key, now)?;
        tx.commit()?;

        let profile = RoomProfile {
            room_id: key.clone(),
            revision,
            repos: input.repos,
            tools: input.tools,
            credential_slots: input.credential_slots,
            default_resource_id: input.default_resource_id,
            agent_defaults: input.agent_defaults,
            agent_mention_convening: input.agent_mention_convening,
            updated_by: input.updated_by,
            updated_at: now,
            decision_id: input.decision_id,
            request_digest: input.request_digest,
        };
        Ok((profile, true, Some(audit)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActivationPolicy, AuthorizeAgentInput, ContextPolicy, GrantRoomResourceInput, MemoryScope,
        ResourceAccessMode, ResourceStatus, RoomStore, SetResourceStatusInput,
    };
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        thread,
        time::{Duration, Instant},
    };

    static PROFILE_WRITER_BUSY_HANDLER_REACHED: AtomicBool = AtomicBool::new(false);
    static RELEASE_PROFILE_WRITER_BUSY_HANDLER: AtomicBool = AtomicBool::new(false);

    fn pause_profile_writer_on_busy(_attempts: i32) -> bool {
        PROFILE_WRITER_BUSY_HANDLER_REACHED.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !RELEASE_PROFILE_WRITER_BUSY_HANDLER.load(Ordering::Acquire)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(1));
        }
        RELEASE_PROFILE_WRITER_BUSY_HANDLER.load(Ordering::Acquire)
    }

    fn store() -> SqliteRoomStore {
        SqliteRoomStore::open_in_memory().unwrap()
    }

    fn room() -> (SqliteRoomStore, RoomKey) {
        let mut s = store();
        let key = RoomKey::new("hq");
        s.create(key.clone(), "HQ", None, Utc::now()).unwrap();
        (s, key)
    }

    fn input(decision: &str, digest: &str) -> PutRoomProfileInput {
        PutRoomProfileInput {
            repos: vec![RepoRef {
                alias: "source".into(),
                remote: "https://github.com/example/app.git".into(),
                default_branch: Some("main".into()),
                resource_id: None,
            }],
            tools: vec![ToolRef {
                kind: ToolRefKind::Mcp,
                name: "github".into(),
                allowed: vec!["list_prs".into()],
            }],
            credential_slots: vec![CredentialSlot {
                name: "GH_TOKEN".into(),
                purpose: "gh CLI".into(),
                required: true,
                resolvers: vec!["oauth:github".into(), "env:GH_TOKEN".into()],
            }],
            default_resource_id: None,
            agent_defaults: BTreeMap::new(),
            agent_mention_convening: false,
            updated_by: "operator-1".into(),
            decision_id: decision.into(),
            request_digest: digest.into(),
        }
    }

    #[test]
    fn closed_profiles_refuse_fresh_and_replayed_writes_even_after_retention() {
        let (mut s, key) = room();
        let (before, _, _) = s
            .put_room_profile(&key, input("dec-1", "digest-1"), Utc::now())
            .unwrap();
        s.close_with_marker(&key, crate::RoomCloser::Operator("operator"), Utc::now())
            .unwrap();
        for cut in [false, true] {
            if cut {
                s.cut_closed_room(&key).unwrap();
            }
            let messages = s
                .get_including_closed(&key)
                .unwrap()
                .unwrap()
                .transcript
                .len();
            for request in [input("dec-1", "digest-1"), input("dec-2", "digest-2")] {
                assert!(matches!(
                    s.put_room_profile(&key, request, Utc::now()),
                    Err(RoomStoreError::UnknownRoom(_))
                ));
            }
            assert_eq!(s.room_profile(&key).unwrap(), Some(before.clone()));
            assert!(s.room_profile_decision(&key, "dec-2").unwrap().is_none());
            assert_eq!(
                s.get_including_closed(&key)
                    .unwrap()
                    .unwrap()
                    .transcript
                    .len(),
                messages
            );
        }
    }

    #[test]
    fn a_room_without_a_profile_reads_none_but_an_unknown_room_is_an_error() {
        let (s, key) = room();
        assert_eq!(s.room_profile(&key).unwrap(), None);
        let err = s.room_profile(&RoomKey::new("nope")).unwrap_err();
        assert!(matches!(err, RoomStoreError::UnknownRoom(_)), "{err:?}");
    }

    #[test]
    fn first_write_creates_revision_one_with_one_audit_row() {
        let (mut s, key) = room();
        let (p, changed, audit) = s
            .put_room_profile(&key, input("dec-1", "d1"), Utc::now())
            .unwrap();
        assert!(changed);
        assert_eq!(p.revision, 1);
        assert!(!p.agent_mention_convening);
        let audit = audit.expect("a real write leaves an audit row");
        assert_eq!(audit.kind, RoomMessageKind::System);
        let body: serde_json::Value = serde_json::from_str(&audit.body).unwrap();
        assert_eq!(body["type"], "room.profile.created");
        assert_eq!(body["revision"], "1");
        assert_eq!(body["credential_slots"], 1);
        // Content-minimal: no remote, no slot name, no resolver in the ledger.
        assert!(!audit.body.contains("github.com"));
        assert!(!audit.body.contains("GH_TOKEN"));
        // Round-trips exactly.
        assert_eq!(s.room_profile(&key).unwrap().unwrap(), p);
    }

    #[test]
    fn a_second_decision_bumps_revision_and_replaces_content() {
        let (mut s, key) = room();
        s.put_room_profile(&key, input("dec-1", "d1"), Utc::now())
            .unwrap();
        let mut next = input("dec-2", "d2");
        next.repos.clear();
        let (p, changed, audit) = s.put_room_profile(&key, next, Utc::now()).unwrap();
        assert!(changed);
        assert_eq!(p.revision, 2);
        assert!(p.repos.is_empty());
        let body: serde_json::Value = serde_json::from_str(&audit.unwrap().body).unwrap();
        assert_eq!(body["type"], "room.profile.updated");
    }

    #[test]
    fn replaying_a_decision_with_identical_content_is_idempotent() {
        let (mut s, key) = room();
        s.put_room_profile(&key, input("dec-1", "d1"), Utc::now())
            .unwrap();
        let (p, changed, audit) = s
            .put_room_profile(&key, input("dec-1", "d1"), Utc::now())
            .unwrap();
        assert!(!changed);
        assert!(audit.is_none(), "a replay must not mint a second audit row");
        assert_eq!(p.revision, 1);
    }

    #[test]
    fn replaying_a_decision_with_different_content_is_refused_and_writes_nothing() {
        let (mut s, key) = room();
        s.put_room_profile(&key, input("dec-1", "d1"), Utc::now())
            .unwrap();
        let err = s
            .put_room_profile(&key, input("dec-1", "d1-CHANGED"), Utc::now())
            .unwrap_err();
        assert!(
            matches!(err, RoomStoreError::DecisionReplayMismatch { .. }),
            "{err:?}"
        );
        let p = s.room_profile(&key).unwrap().unwrap();
        assert_eq!(p.revision, 1);
        assert_eq!(p.request_digest, "d1");
    }

    #[test]
    fn a_decision_consumed_by_the_agent_ledger_cannot_write_a_profile() {
        let (mut s, key) = room();
        s.add_participant(
            &key,
            ocean_core::RoomParticipant {
                id: "human-1".into(),
                kind: RoomParticipantKind::Human,
                display_name: "H".into(),
            },
            Utc::now(),
        )
        .unwrap();
        s.authorize_room_agent(
            &key,
            AuthorizeAgentInput {
                agent_member_id: "agent-1".into(),
                agent_package_id: "pkg".into(),
                agent_definition_digest: "sha256:x".into(),
                agent_definition_revision: None,
                display_name: "A".into(),
                owner_member_id: "human-1".into(),
                authorized_by: "operator-1".into(),
                activation_policy: ActivationPolicy::default(),
                context_policy: ContextPolicy::default(),
                memory_scope: MemoryScope::default(),
                requested_capabilities: vec![],
                room_capability_grants: vec![],
                decision_id: "dec-shared".into(),
                request_digest: "agent-digest".into(),
            },
            Utc::now(),
        )
        .unwrap();
        let err = s
            .put_room_profile(&key, input("dec-shared", "agent-digest"), Utc::now())
            .unwrap_err();
        assert!(
            matches!(err, RoomStoreError::DecisionReplayMismatch { .. }),
            "{err:?}"
        );
        assert_eq!(s.room_profile(&key).unwrap(), None);
        assert_eq!(
            s.room_profile_decision(&key, "dec-shared")
                .unwrap()
                .as_deref(),
            Some("agent-digest"),
            "the room-wide namespace reports the agent ledger's consumption"
        );
    }

    #[test]
    fn writing_to_an_unknown_room_is_an_error() {
        let mut s = store();
        let err = s
            .put_room_profile(&RoomKey::new("nope"), input("dec-1", "d1"), Utc::now())
            .unwrap_err();
        assert!(matches!(err, RoomStoreError::UnknownRoom(_)), "{err:?}");
    }

    #[test]
    fn agent_defaults_and_default_resource_round_trip() {
        let (mut s, key) = room();
        let (room_grant, _, _) = s
            .grant_room_resource(
                &key,
                grant_input("grant-room", "grant-room", "/tmp/profile-room"),
                Utc::now(),
            )
            .unwrap();
        let (agent_grant, _, _) = s
            .grant_room_resource(
                &key,
                grant_input("grant-builder", "grant-builder", "/tmp/profile-builder"),
                Utc::now(),
            )
            .unwrap();
        let mut i = input("dec-1", "d1");
        i.repos[0].resource_id = Some(room_grant.resource_id.clone());
        i.default_resource_id = Some(room_grant.resource_id.clone());
        i.agent_defaults
            .insert("builder".into(), agent_grant.resource_id.clone());
        s.put_room_profile(&key, i, Utc::now()).unwrap();
        let p = s.room_profile(&key).unwrap().unwrap();
        assert_eq!(p.default_resource_id, Some(room_grant.resource_id));
        assert_eq!(
            p.agent_defaults.get("builder").map(String::as_str),
            Some(agent_grant.resource_id.as_str())
        );
    }

    #[test]
    fn a_new_profile_write_refuses_each_missing_grant_reference_without_consuming_its_decision() {
        for field in ["repo", "default", "agent-default"] {
            let (mut store, key) = room();
            let decision_id = format!("profile-missing-{field}");
            let mut profile = input(&decision_id, &decision_id);
            match field {
                "repo" => profile.repos[0].resource_id = Some("res-missing".into()),
                "default" => profile.default_resource_id = Some("res-missing".into()),
                "agent-default" => {
                    profile
                        .agent_defaults
                        .insert("builder".into(), "res-missing".into());
                }
                _ => unreachable!("test field is enumerated above"),
            }

            let err = store
                .put_room_profile(&key, profile, Utc::now())
                .unwrap_err();
            assert!(matches!(
                err,
                RoomStoreError::UnknownResourceGrant { ref resource_id, .. }
                    if resource_id == "res-missing"
            ));
            assert_eq!(store.room_profile(&key).unwrap(), None);
            assert_eq!(
                store.room_profile_decision(&key, &decision_id).unwrap(),
                None,
                "a missing {field} grant must not consume the profile decision"
            );
        }
    }

    fn grant_input(decision: &str, digest: &str, root: &str) -> GrantRoomResourceInput {
        GrantRoomResourceInput {
            display_name: "source".into(),
            local_root: root.into(),
            access_mode: ResourceAccessMode::Read,
            authorized_agent_member_ids: vec!["helper".into()],
            expires_at: None,
            granted_by: "operator-1".into(),
            decision_id: decision.into(),
            request_digest: digest.into(),
        }
    }

    fn profile_referencing(decision: &str, digest: &str, resource_id: &str) -> PutRoomProfileInput {
        let mut profile = input(decision, digest);
        profile.default_resource_id = Some(resource_id.into());
        profile
    }

    fn revoke_input() -> SetResourceStatusInput {
        SetResourceStatusInput {
            status: ResourceStatus::Revoked,
            actor: "operator-1".into(),
            decision_id: "revoke-source".into(),
            request_digest: "revoke-source".into(),
        }
    }

    #[test]
    fn exact_profile_replay_survives_revocation_of_a_referenced_grant() {
        let (mut store, key) = room();
        let (grant, _, _) = store
            .grant_room_resource(
                &key,
                grant_input("grant-source", "grant-source", "/tmp/profile-replay"),
                Utc::now(),
            )
            .unwrap();
        let request = profile_referencing("profile-1", "profile-1", &grant.resource_id);
        let (before, changed, audit) = store
            .put_room_profile(&key, request.clone(), Utc::now())
            .unwrap();
        assert!(changed);
        assert!(audit.is_some());

        store
            .set_room_resource_status(&key, &grant.resource_id, revoke_input(), Utc::now())
            .unwrap();

        let (replayed, changed, audit) = store.put_room_profile(&key, request, Utc::now()).unwrap();
        assert!(!changed);
        assert!(audit.is_none());
        assert_eq!(replayed, before);
    }

    #[test]
    fn mismatched_profile_replay_is_refused_before_revalidating_revoked_grants() {
        let (mut store, key) = room();
        let (grant, _, _) = store
            .grant_room_resource(
                &key,
                grant_input("grant-source", "grant-source", "/tmp/profile-mismatch"),
                Utc::now(),
            )
            .unwrap();
        store
            .put_room_profile(
                &key,
                profile_referencing("profile-1", "profile-1", &grant.resource_id),
                Utc::now(),
            )
            .unwrap();
        store
            .set_room_resource_status(&key, &grant.resource_id, revoke_input(), Utc::now())
            .unwrap();

        let err = store
            .put_room_profile(
                &key,
                profile_referencing("profile-1", "different-content", &grant.resource_id),
                Utc::now(),
            )
            .unwrap_err();
        assert!(matches!(err, RoomStoreError::DecisionReplayMismatch { .. }));
    }

    #[test]
    fn profile_write_waits_for_revocation_and_cannot_persist_a_new_revoked_reference() {
        use std::sync::mpsc;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rooms.db");
        let key = RoomKey::new("hq");
        let mut seed = SqliteRoomStore::open(&path).unwrap();
        seed.create(key.clone(), "HQ", None, Utc::now()).unwrap();
        let (grant, _, _) = seed
            .grant_room_resource(
                &key,
                grant_input("grant-source", "grant-source", "/tmp/profile-race"),
                Utc::now(),
            )
            .unwrap();
        drop(seed);

        PROFILE_WRITER_BUSY_HANDLER_REACHED.store(false, Ordering::Release);
        RELEASE_PROFILE_WRITER_BUSY_HANDLER.store(false, Ordering::Release);
        let mut writer_store = SqliteRoomStore::open(&path).unwrap();
        let mut revoker = SqliteRoomStore::open(&path).unwrap();
        let revoke_tx = revoker
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        revoke_tx
            .execute(
                "UPDATE room_resource_grants
                    SET status = 'revoked', revoked_at = ?3, revoked_by = 'operator-1', generation = '2'
                  WHERE room_id = ?1 AND resource_id = ?2",
                params![key.as_str(), grant.resource_id, fmt_ts(Utc::now())],
            )
            .unwrap();

        let writer_key = key.clone();
        let resource_id = grant.resource_id.clone();
        writer_store
            .conn
            .busy_handler(Some(pause_profile_writer_on_busy))
            .unwrap();
        let (finished_tx, finished_rx) = mpsc::channel();
        let writer = thread::spawn(move || {
            let result = writer_store.put_room_profile(
                &writer_key,
                profile_referencing("profile-after-revoke", "profile-after-revoke", &resource_id),
                Utc::now(),
            );
            finished_tx
                .send(matches!(
                    result,
                    Err(RoomStoreError::UnknownResourceGrant { .. })
                ))
                .unwrap();
        });

        // SQLite invokes this handler only after the writer actually hits the
        // revoker's IMMEDIATE transaction lock. Hold it there so the test
        // proves the ordering instead of inferring it from a sleep timeout.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !PROFILE_WRITER_BUSY_HANDLER_REACHED.load(Ordering::Acquire)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            PROFILE_WRITER_BUSY_HANDLER_REACHED.load(Ordering::Acquire),
            "profile writer did not contend with the revocation lock"
        );
        assert!(matches!(
            finished_rx.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        revoke_tx.commit().unwrap();
        RELEASE_PROFILE_WRITER_BUSY_HANDLER.store(true, Ordering::Release);

        assert!(finished_rx.recv_timeout(Duration::from_secs(5)).unwrap());
        writer.join().unwrap();
        assert_eq!(
            revoker.room_profile(&key).unwrap(),
            None,
            "a write that loses to revocation must leave no profile row"
        );
    }
}

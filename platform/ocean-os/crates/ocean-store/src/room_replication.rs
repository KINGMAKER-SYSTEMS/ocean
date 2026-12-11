//! Transactional transcript primitives for an explicitly configured ordering node.
//! Network authentication and roster replication belong to the daemon.
use super::*;
use rusqlite::{params, OptionalExtension, TransactionBehavior};

pub(crate) const ROOM_REPLICATION_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS room_replication (
  room_id TEXT PRIMARY KEY REFERENCES rooms(id) ON DELETE CASCADE,
  ordering_node TEXT NOT NULL,
  local_role TEXT NOT NULL CHECK(local_role IN ('ordering','replica'))
);
CREATE TABLE IF NOT EXISTS room_ordering_legacy_quarantine (
 room_id TEXT PRIMARY KEY REFERENCES rooms(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS room_ordering_federated_history
ON messages(room_id) WHERE federated IS NOT NULL;
-- Ordering authority is local-only. Prevent a later Bedrock transition from
-- invalidating an already issued read permit without passing its fence.
CREATE TRIGGER IF NOT EXISTS ordering_local_access_insert
BEFORE INSERT ON room_access
WHEN NEW.state <> 'local' AND EXISTS (SELECT 1 FROM room_replication WHERE room_id=NEW.room_id AND local_role='ordering')
BEGIN SELECT RAISE(ABORT, 'ordering room cannot become federated'); END;
CREATE TRIGGER IF NOT EXISTS ordering_local_access_update
BEFORE UPDATE OF state, room_id ON room_access
WHEN NEW.state <> 'local' AND EXISTS (SELECT 1 FROM room_replication WHERE room_id=NEW.room_id AND local_role='ordering')
BEGIN SELECT RAISE(ABORT, 'ordering room cannot become federated'); END;
CREATE TRIGGER IF NOT EXISTS ordering_no_federation_insert
BEFORE INSERT ON room_federation
WHEN EXISTS (SELECT 1 FROM room_replication WHERE room_id=NEW.room_id AND local_role='ordering')
BEGIN SELECT RAISE(ABORT, 'ordering room cannot gain federation credentials'); END;
CREATE TRIGGER IF NOT EXISTS ordering_no_federation_update
BEFORE UPDATE OF room_id ON room_federation
WHEN EXISTS (SELECT 1 FROM room_replication WHERE room_id=NEW.room_id AND local_role='ordering')
BEGIN SELECT RAISE(ABORT, 'ordering room cannot gain federation credentials'); END;
CREATE TRIGGER IF NOT EXISTS ordering_reject_existing_federation
BEFORE INSERT ON room_replication
WHEN NEW.local_role='ordering' AND (
 COALESCE((SELECT state FROM room_access WHERE room_id=NEW.room_id),'local') <> 'local'
 OR EXISTS(SELECT 1 FROM room_federation WHERE room_id=NEW.room_id))
BEGIN SELECT RAISE(ABORT, 'federated room cannot become ordering authority'); END;
CREATE TRIGGER IF NOT EXISTS ordering_reject_federated_history
BEFORE INSERT ON room_replication
WHEN NEW.local_role='ordering' AND EXISTS(SELECT 1 FROM messages WHERE room_id=NEW.room_id AND federated IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'federated history requires explicit migration'); END;
CREATE TRIGGER IF NOT EXISTS ordering_no_federated_message_insert
BEFORE INSERT ON messages
WHEN NEW.federated IS NOT NULL AND EXISTS(SELECT 1 FROM room_replication WHERE room_id=NEW.room_id AND local_role='ordering')
BEGIN SELECT RAISE(ABORT, 'ordering room cannot accept federated messages'); END;
CREATE TRIGGER IF NOT EXISTS ordering_no_federated_message_update
BEFORE UPDATE OF federated, room_id ON messages
WHEN NEW.federated IS NOT NULL AND EXISTS(SELECT 1 FROM room_replication WHERE room_id=NEW.room_id AND local_role='ordering')
BEGIN SELECT RAISE(ABORT, 'ordering room cannot accept federated messages'); END;
-- Preserve a durable deny for preexisting conflicts even if an operator later
-- clears the visible federation metadata. No automatic migration is implied.
INSERT OR IGNORE INTO room_ordering_legacy_quarantine(room_id)
SELECT p.room_id FROM room_replication p WHERE p.local_role='ordering' AND (
 COALESCE((SELECT state FROM room_access WHERE room_id=p.room_id),'local') <> 'local'
 OR EXISTS(SELECT 1 FROM room_federation WHERE room_id=p.room_id)
 OR EXISTS(SELECT 1 FROM messages WHERE room_id=p.room_id AND federated IS NOT NULL));
-- Access to imported state must remain held during a partial synchronization.
CREATE TABLE IF NOT EXISTS room_replication_import_holds (
 room_id TEXT PRIMARY KEY REFERENCES rooms(id) ON DELETE CASCADE,
 generation INTEGER NOT NULL CHECK(generation > 0),
 active INTEGER NOT NULL CHECK(active IN (0,1))
);
-- This row exists only inside an IMMEDIATE import transaction. SQLite rolls it
-- back after a crash and serializes other writers until it is removed.
CREATE TABLE IF NOT EXISTS room_replication_import_guard (
  room_id TEXT PRIMARY KEY REFERENCES rooms(id) ON DELETE CASCADE
);
CREATE TRIGGER IF NOT EXISTS room_replication_no_replica_append
BEFORE INSERT ON messages
WHEN EXISTS (SELECT 1 FROM room_replication WHERE room_id=NEW.room_id AND local_role='replica')
 AND NOT EXISTS (SELECT 1 FROM room_replication_import_guard WHERE room_id=NEW.room_id)
BEGIN SELECT RAISE(ABORT, 'replica transcript is ordering-node controlled'); END;
CREATE TABLE IF NOT EXISTS room_replication_outbox (
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 event_id TEXT NOT NULL, source_node TEXT NOT NULL, author_id TEXT NOT NULL,
 body TEXT NOT NULL, position INTEGER PRIMARY KEY AUTOINCREMENT,
 UNIQUE(room_id,event_id)
);
CREATE TABLE IF NOT EXISTS room_replication_work_outbox (
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 event_id TEXT NOT NULL, source_node TEXT NOT NULL, author_id TEXT NOT NULL,
 body TEXT NOT NULL, job_id TEXT NOT NULL, repo TEXT NOT NULL, harness TEXT NOT NULL,
 position INTEGER PRIMARY KEY AUTOINCREMENT,
 UNIQUE(room_id,event_id)
);
-- A single monotonic sequence records the commit order of both kinds.
CREATE TABLE IF NOT EXISTS room_replication_queue_order (
 position INTEGER PRIMARY KEY AUTOINCREMENT,
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 event_id TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('message','work')),
 UNIQUE(room_id,event_id)
);
CREATE TRIGGER IF NOT EXISTS replica_message_order AFTER INSERT ON room_replication_outbox
BEGIN INSERT INTO room_replication_queue_order(room_id,event_id,kind) VALUES(NEW.room_id,NEW.event_id,'message'); END;
CREATE TRIGGER IF NOT EXISTS replica_work_order AFTER INSERT ON room_replication_work_outbox
BEGIN INSERT INTO room_replication_queue_order(room_id,event_id,kind) VALUES(NEW.room_id,NEW.event_id,'work'); END;
CREATE TRIGGER IF NOT EXISTS replica_message_order_delete AFTER DELETE ON room_replication_outbox
BEGIN DELETE FROM room_replication_queue_order WHERE room_id=OLD.room_id AND event_id=OLD.event_id AND kind='message'; END;
CREATE TRIGGER IF NOT EXISTS replica_work_order_delete AFTER DELETE ON room_replication_work_outbox
BEGIN DELETE FROM room_replication_queue_order WHERE room_id=OLD.room_id AND event_id=OLD.event_id AND kind='work'; END;
CREATE TABLE IF NOT EXISTS room_replication_outbox_done (
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 event_id TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('message','work')),
 source_node TEXT NOT NULL, author_id TEXT NOT NULL, body TEXT NOT NULL,
 job_id TEXT, repo TEXT, harness TEXT,
 PRIMARY KEY(room_id,event_id)
);
-- Original authoritative receipts survive queue removal and job state changes.
CREATE TABLE IF NOT EXISTS room_replication_receipts (
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 event_id TEXT NOT NULL, scope TEXT NOT NULL CHECK(scope IN ('ordering','replica')),
 seq INTEGER NOT NULL, job_json TEXT,
 PRIMARY KEY(room_id,event_id,scope)
);
CREATE TABLE IF NOT EXISTS room_replication_rejections (
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 event_id TEXT NOT NULL, scope TEXT NOT NULL CHECK(scope IN ('ordering','replica')),
 item_json TEXT NOT NULL, reason TEXT NOT NULL,
 PRIMARY KEY(room_id,event_id,scope)
);
CREATE TABLE IF NOT EXISTS room_replication_principals (
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 event_id TEXT NOT NULL, scope TEXT NOT NULL CHECK(scope IN ('ordering','replica')),
 user_id TEXT NOT NULL,
 PRIMARY KEY(room_id,event_id,scope)
);
CREATE TABLE IF NOT EXISTS room_replication_submissions (
  room_id TEXT NOT NULL,
  event_id TEXT NOT NULL,
  source_node TEXT NOT NULL,
  author_id TEXT NOT NULL,
  body TEXT NOT NULL,
  seq INTEGER NOT NULL,
  PRIMARY KEY(room_id,event_id),
  FOREIGN KEY(room_id,seq) REFERENCES messages(room_id,seq) ON DELETE CASCADE
);
-- Immutable original intent. Old submissions have no such row and cannot be
-- safely replayed; later job attachment cannot reveal their original type.
CREATE TABLE IF NOT EXISTS room_replication_submission_types (
 room_id TEXT NOT NULL, event_id TEXT NOT NULL,
 kind TEXT NOT NULL CHECK(kind IN ('message','work')),
 job_id TEXT, repo TEXT, harness TEXT,
 PRIMARY KEY(room_id,event_id),
 FOREIGN KEY(room_id,event_id) REFERENCES room_replication_submissions(room_id,event_id) ON DELETE CASCADE
);
"#;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicationPending {
    pub event_id: String,
    pub source_node: String,
    pub author_id: String,
    pub user_id: u64,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicationMessageRejection {
    pub item: ReplicationPending,
    pub reason: String,
}

/// A durable request only; it grants neither room authority nor execution.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicationWorkPending {
    pub event_id: String,
    pub source_node: String,
    pub author_id: String,
    pub user_id: u64,
    pub body: String,
    pub job_id: String,
    pub repo: String,
    pub harness: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicationRejection {
    pub item: ReplicationWorkPending,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderingRejection {
    Rejected,
    AlreadyAccepted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplicationQueueItem {
    Message(ReplicationPending),
    Work(ReplicationWorkPending),
}

pub(crate) fn check_replication_principal(
    tx: &rusqlite::Transaction<'_>,
    room: &RoomKey,
    event_id: &str,
    scope: &str,
    user_id: u64,
    new: bool,
) -> Result<()> {
    if user_id == 0 {
        return Err(RoomStoreError::Encode("invalid replication user".into()));
    }
    let prior: Option<String> = tx.query_row(
        "SELECT user_id FROM room_replication_principals WHERE room_id=?1 AND event_id=?2 AND scope=?3",
        params![room.as_str(),event_id,scope], |r| r.get(0)).optional()?;
    match prior {
        Some(id) if id == user_id.to_string() => Ok(()),
        Some(_) => Err(RoomStoreError::Encode(
            "replication user identity changed".into(),
        )),
        None if !new => Err(RoomStoreError::Encode(
            "legacy replication principal unavailable".into(),
        )),
        None => {
            tx.execute("INSERT INTO room_replication_principals(room_id,event_id,scope,user_id) VALUES(?1,?2,?3,?4)", params![room.as_str(),event_id,scope,user_id.to_string()])?;
            Ok(())
        }
    }
}

fn decode_replication_user(raw: String) -> rusqlite::Result<u64> {
    let value = raw
        .parse::<u64>()
        .ok()
        .filter(|n| *n != 0 && n.to_string() == raw)
        .ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid replication user",
                )),
            )
        })?;
    Ok(value)
}

impl SqliteRoomStore {
    fn require_replica_ordering_on(
        tx: &rusqlite::Transaction<'_>,
        room: &RoomKey,
        expected: &AuthorityEnrollment,
    ) -> Result<()> {
        room_authority::require_current_on(
            tx,
            expected,
            &expected.node_key,
            expected.user_id,
            &expected.member_id,
        )?;
        let matches: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication WHERE room_id=?1 AND local_role='replica' AND ordering_node=?2)",params![room.as_str(),expected.node_key],|r|r.get(0))?;
        if !matches {
            return Err(RoomStoreError::Encode(
                "unexpected room ordering enrollment".into(),
            ));
        }
        Ok(())
    }
    fn require_replica_settlement_on(tx: &rusqlite::Transaction<'_>, room: &RoomKey) -> Result<()> {
        if !Self::room_is_open_on(tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let pending: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_pending_close WHERE room_id=?1) OR EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=?1)", [room.as_str()], |r| r.get(0))?;
        if pending {
            return Err(RoomStoreError::Encode(
                "room authority change pending".into(),
            ));
        }
        Ok(())
    }
    pub(crate) fn migrate_room_replication(&self) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute_batch(ROOM_REPLICATION_DDL)?;
        tx.execute_batch(room_trigger_delivery::DDL)?;
        // Every open/restart starts replicas held. Increment the generation
        // so an older concurrent sync can never clear the new hold.
        let exhausted: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_import_holds h JOIN rooms r ON r.id=h.room_id WHERE r.closed_at IS NULL AND h.generation=9223372036854775807)", [], |r| r.get(0))?;
        if exhausted {
            return Err(RoomStoreError::Encode(
                "replica import generation exhausted".into(),
            ));
        }
        tx.execute("UPDATE room_replication_import_holds SET active=1,generation=generation+1 WHERE room_id IN (SELECT id FROM rooms WHERE closed_at IS NULL)", [])?;
        tx.execute("INSERT OR IGNORE INTO room_replication_import_holds(room_id,generation,active) SELECT p.room_id,1,1 FROM room_replication p JOIN rooms r ON r.id=p.room_id WHERE p.local_role='replica' AND r.closed_at IS NULL", [])?;
        // Pre-sequence databases can be upgraded automatically only when a
        // room has one kind of pending request; mixed history has no ordering
        // evidence and stays blocked for explicit recovery.
        tx.execute_batch("INSERT OR IGNORE INTO room_replication_queue_order(room_id,event_id,kind) SELECT o.room_id,o.event_id,'message' FROM room_replication_outbox o WHERE NOT EXISTS(SELECT 1 FROM room_replication_work_outbox w WHERE w.room_id=o.room_id) ORDER BY o.position; INSERT OR IGNORE INTO room_replication_queue_order(room_id,event_id,kind) SELECT o.room_id,o.event_id,'work' FROM room_replication_work_outbox o WHERE NOT EXISTS(SELECT 1 FROM room_replication_outbox m WHERE m.room_id=o.room_id) ORDER BY o.position;")?;
        tx.commit()?;
        Ok(())
    }

    /// Establish a fixed ordering node. This requires trusted local configuration;
    /// it is not a remotely callable enrollment or an ownership-transfer protocol.
    pub fn configure_room_replication(
        &mut self,
        room: &RoomKey,
        ordering_node: &str,
        ordering: bool,
    ) -> Result<()> {
        if ordering_node.trim().is_empty() || ordering_node.len() > 512 {
            return Err(RoomStoreError::Encode("invalid ordering node".into()));
        }
        let role = if ordering { "ordering" } else { "replica" };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT ordering_node,local_role FROM room_replication WHERE room_id=?1",
                [room.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match existing {
            Some((node, previous)) if node == ordering_node && previous == role => {}
            Some(_) => {
                return Err(RoomStoreError::Encode(
                    "room ordering configuration cannot be replaced".into(),
                ))
            }
            None => {
                tx.execute("INSERT INTO room_replication(room_id,ordering_node,local_role) VALUES(?1,?2,?3)", params![room.as_str(), ordering_node, role])?;
                if !ordering {
                    tx.execute("INSERT INTO room_replication_import_holds(room_id,generation,active) VALUES(?1,1,1)", [room.as_str()])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Read the locally configured ordering identity and role.
    pub fn room_replication_config(&self, room: &RoomKey) -> Result<Option<(String, bool)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT ordering_node,local_role FROM room_replication WHERE room_id=?1",
                [room.as_str()],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
            .map(|(node, role)| (node, role == "ordering")))
    }

    /// Check ordering role, exact enrollment generation and current membership
    /// in one transaction. The daemon must still fence the subsequent grant
    /// and every revocation through its shared authority mechanism.
    pub fn ordering_live_authority(
        &self,
        room: &RoomKey,
        enrollment: &AuthorityEnrollment,
    ) -> Result<bool> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let ordering = room_ordering_open::ordering_local_eligible_on(&tx, room)?;
        let valid = ordering
            && room_authority::lookup_on(&tx, &enrollment.certificate_sha256)?.as_ref()
                == Some(enrollment)
            && room_authority::room_member_on(&tx, room, &enrollment.member_id)?;
        tx.commit()?;
        Ok(valid)
    }

    /// Start a durable deny before draining readers or importing any page.
    pub fn begin_replica_import(&mut self, room: &RoomKey) -> Result<i64> {
        self.begin_replica_import_inner(room, None)
    }
    pub fn begin_replica_import_bound(
        &mut self,
        room: &RoomKey,
        expected: &AuthorityEnrollment,
    ) -> Result<i64> {
        self.begin_replica_import_inner(room, Some(expected))
    }
    fn begin_replica_import_inner(
        &mut self,
        room: &RoomKey,
        expected: Option<&AuthorityEnrollment>,
    ) -> Result<i64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected {
            Self::require_replica_ordering_on(&tx, room, expected)?;
        }
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let generation: i64 = tx.query_row("SELECT h.generation FROM room_replication_import_holds h JOIN room_replication p ON p.room_id=h.room_id WHERE h.room_id=?1 AND p.local_role='replica'", [room.as_str()], |r| r.get(0))?;
        let next = generation
            .checked_add(1)
            .ok_or_else(|| RoomStoreError::Encode("replica import generation exhausted".into()))?;
        tx.execute(
            "UPDATE room_replication_import_holds SET generation=?2,active=1 WHERE room_id=?1",
            params![room.as_str(), next],
        )?;
        tx.commit()?;
        Ok(next)
    }

    /// Only the exact completed import can lift its hold; stale workers fail.
    pub fn finish_replica_import(&mut self, room: &RoomKey, generation: i64) -> Result<bool> {
        self.finish_replica_import_inner(room, generation, None)
    }
    pub fn finish_replica_import_bound(
        &mut self,
        room: &RoomKey,
        generation: i64,
        expected: &AuthorityEnrollment,
    ) -> Result<bool> {
        self.finish_replica_import_inner(room, generation, Some(expected))
    }
    fn finish_replica_import_inner(
        &mut self,
        room: &RoomKey,
        generation: i64,
        expected: Option<&AuthorityEnrollment>,
    ) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected {
            Self::require_replica_ordering_on(&tx, room, expected)?;
        }
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let changed = tx.execute("UPDATE room_replication_import_holds SET active=0 WHERE room_id=?1 AND generation=?2 AND active=1 AND NOT EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=?1) AND NOT EXISTS(SELECT 1 FROM room_pending_close WHERE room_id=?1)", params![room.as_str(),generation])?;
        tx.commit()?;
        Ok(changed == 1)
    }

    /// A missing or malformed hold is unavailable, never a grant of access.
    pub fn replica_import_held(&self, room: &RoomKey) -> Result<bool> {
        let active: Option<(i64,bool)> = self.conn.query_row("SELECT h.active, EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=h.room_id) OR EXISTS(SELECT 1 FROM room_pending_close WHERE room_id=h.room_id) FROM room_replication_import_holds h JOIN room_replication p ON p.room_id=h.room_id WHERE h.room_id=?1 AND p.local_role='replica'", [room.as_str()], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        Ok(active != Some((0, false)))
    }

    /// Check the local half of a live ordering permit in one transaction.
    /// A true result is not authority unless the caller also holds the exact
    /// current, connection-bound ordering permit through output delivery.
    pub fn replica_live_authority(
        &self,
        room: &RoomKey,
        ordering: &AuthorityEnrollment,
        local: &AuthorityEnrollment,
    ) -> Result<bool> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let configured: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication p JOIN rooms r ON r.id=p.room_id WHERE p.room_id=?1 AND p.local_role='replica' AND p.ordering_node=?2 AND r.closed_at IS NULL)",params![room.as_str(),ordering.node_key],|r|r.get(0))?;
        let valid = configured
            && ordering.node_key != local.node_key
            && room_authority::lookup_on(&tx, &ordering.certificate_sha256)?.as_ref()
                == Some(ordering)
            && room_authority::lookup_on(&tx, &local.certificate_sha256)?.as_ref() == Some(local)
            && room_authority::room_member_on(&tx, room, &local.member_id)?
            && !self.replica_import_held(room)?;
        tx.commit()?;
        Ok(valid)
    }

    /// Used only to avoid repeatedly draining an already-held generation.
    pub fn active_replica_import_generation(&self, room: &RoomKey) -> Result<Option<i64>> {
        Ok(self.conn.query_row("SELECT generation FROM room_replication_import_holds WHERE room_id=?1 AND active=1",[room.as_str()],|r|r.get(0)).optional()?)
    }

    /// Raw pending rows, including ones hidden by a stale roster.
    pub fn replica_has_pending(&self, room: &RoomKey) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_outbox WHERE room_id=?1) OR EXISTS(SELECT 1 FROM room_replication_work_outbox WHERE room_id=?1)", [room.as_str()], |r| r.get(0))?)
    }

    /// Revalidate the no-op decision in one read transaction after the network
    /// fetch. This is a scheduling optimization, never fresh read authority.
    pub fn replica_noop_matches(
        &self,
        room: &RoomKey,
        ordering_node: &str,
        after: Option<u64>,
        roster: &[RoomParticipant],
        expected_ordering: &AuthorityEnrollment,
    ) -> Result<bool> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut expected: Vec<_> = roster
            .iter()
            .filter(|p| p.kind == RoomParticipantKind::Human)
            .cloned()
            .collect();
        expected.sort_by(|a, b| a.id.cmp(&b.id));
        let mut actual: Vec<_> = self
            .room_participants(room)?
            .into_iter()
            .filter(|p| p.kind == RoomParticipantKind::Human)
            .collect();
        actual.sort_by(|a, b| a.id.cmp(&b.id));
        let same = self.room_replication_config(room)? == Some((ordering_node.to_owned(), false))
            && self.room_latest_durable_seq(room)? == after
            && !self.replica_import_held(room)?
            && !self.replica_has_pending(room)?
            && self.authority_lookup_node(ordering_node)?.as_ref() == Some(expected_ordering)
            && actual == expected;
        tx.commit()?;
        Ok(same)
    }

    /// Return room metadata, roster and transcript from one authoritative SQLite
    /// snapshot. Membership and ordering role are checked in that same snapshot,
    /// so another connection cannot revoke a member between the check and read.
    pub fn authorized_replication_snapshot(
        &mut self,
        room: &RoomKey,
        member: &str,
        after: Option<u64>,
    ) -> Result<(String, Vec<RoomParticipant>, TranscriptPage)> {
        self.authorized_replication_snapshot_inner(room, member, after, None)
    }

    /// Snapshot authorized by the exact current connection enrollment.
    pub fn authorized_replication_snapshot_bound(
        &mut self,
        room: &RoomKey,
        enrollment: &AuthorityEnrollment,
        after: Option<u64>,
    ) -> Result<(String, Vec<RoomParticipant>, TranscriptPage)> {
        self.authorized_replication_snapshot_inner(
            room,
            &enrollment.member_id,
            after,
            Some(enrollment),
        )
    }

    fn authorized_replication_snapshot_inner(
        &mut self,
        room: &RoomKey,
        member: &str,
        after: Option<u64>,
        enrollment: Option<&AuthorityEnrollment>,
    ) -> Result<(String, Vec<RoomParticipant>, TranscriptPage)> {
        // An immediate transaction serializes admission with an enrollment
        // revoke on another SQLite connection, not only the in-process mutex.
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if let Some(expected) = enrollment {
            room_authority::require_current_on(
                &tx,
                expected,
                &expected.node_key,
                expected.user_id,
                member,
            )?;
            room_authority::require_room_member_on(&tx, room, member)?;
        }
        let name: Option<String> = tx
            .query_row(
                "SELECT r.name FROM rooms r JOIN room_replication p ON p.room_id=r.id \
             JOIN participants m ON m.room_id=r.id AND m.id=?2 AND m.kind='human' \
             WHERE r.id=?1 AND r.closed_at IS NULL AND p.local_role='ordering'",
                params![room.as_str(), member],
                |r| r.get(0),
            )
            .optional()?;
        let name =
            name.ok_or_else(|| RoomStoreError::Encode("replication access denied".into()))?;
        let roster = self.load_participants(room)?;
        let page = self.load_transcript_page(room, after, 128)?;
        tx.commit()?;
        Ok((name, roster, page))
    }

    /// Replace the replica's human roster with a snapshot supplied by the
    /// authenticated ordering node. The caller must authenticate the transport;
    /// this persisted snapshot alone never grants fresh read authority.
    pub fn apply_replica_roster(
        &mut self,
        room: &RoomKey,
        ordering_node: &str,
        roster: &[RoomParticipant],
    ) -> Result<()> {
        self.apply_replica_roster_inner(room, ordering_node, roster, None)
    }
    pub fn apply_replica_roster_bound(
        &mut self,
        room: &RoomKey,
        ordering_node: &str,
        roster: &[RoomParticipant],
        expected: &AuthorityEnrollment,
    ) -> Result<()> {
        self.apply_replica_roster_inner(room, ordering_node, roster, Some(expected))
    }
    fn apply_replica_roster_inner(
        &mut self,
        room: &RoomKey,
        ordering_node: &str,
        roster: &[RoomParticipant],
        expected: Option<&AuthorityEnrollment>,
    ) -> Result<()> {
        let humans: Vec<_> = roster
            .iter()
            .filter(|p| p.kind == RoomParticipantKind::Human)
            .collect();
        let mut ids = std::collections::HashSet::new();
        if humans.len() > 128
            || humans.iter().any(|p| {
                p.id.trim().is_empty()
                    || p.id.trim() != p.id
                    || p.display_name.trim().is_empty()
                    || !ids.insert(&p.id)
            })
        {
            return Err(RoomStoreError::Encode("invalid replica roster".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected {
            Self::require_replica_ordering_on(&tx, room, expected)?;
        }
        let configured: Option<(String, String)> = tx
            .query_row(
                "SELECT ordering_node,local_role FROM room_replication WHERE room_id=?1",
                [room.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if configured.as_ref().map(|(n, r)| (n.as_str(), r.as_str()))
            != Some((ordering_node, "replica"))
            || !Self::room_is_open_on(&tx, room)?
        {
            return Err(RoomStoreError::Encode(
                "unexpected room ordering node".into(),
            ));
        }
        let held: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_import_holds WHERE room_id=?1 AND active=1)", [room.as_str()], |r| r.get(0))?;
        if !held {
            return Err(RoomStoreError::Encode(
                "replica import hold required".into(),
            ));
        }
        let pending_deny: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=?1) OR EXISTS(SELECT 1 FROM room_pending_close WHERE room_id=?1)", [room.as_str()], |r| r.get(0))?;
        if pending_deny {
            return Err(RoomStoreError::Encode(
                "room authority change pending".into(),
            ));
        }
        tx.execute(
            "DELETE FROM participants WHERE room_id=?1 AND kind='human'",
            [room.as_str()],
        )?;
        for (position, p) in humans.iter().enumerate() {
            tx.execute("INSERT INTO participants(room_id,id,kind,display_name,position) VALUES(?1,?2,'human',?3,?4)",
                params![room.as_str(),p.id,p.display_name,position as i64])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Provision a new empty replica from trusted local configuration. The
    /// roster is a bootstrap snapshot; transcript rows still arrive in order.
    /// No existing room or local authority can be overwritten.
    pub fn provision_room_replica(
        &mut self,
        room: &RoomKey,
        name: &str,
        ordering_node: &str,
        roster: &[RoomParticipant],
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.provision_room_replica_inner(room, name, ordering_node, roster, now, None)
    }
    pub fn provision_room_replica_bound(
        &mut self,
        room: &RoomKey,
        name: &str,
        ordering_node: &str,
        roster: &[RoomParticipant],
        now: DateTime<Utc>,
        expected: &AuthorityEnrollment,
    ) -> Result<()> {
        self.provision_room_replica_inner(room, name, ordering_node, roster, now, Some(expected))
    }
    fn provision_room_replica_inner(
        &mut self,
        room: &RoomKey,
        name: &str,
        ordering_node: &str,
        roster: &[RoomParticipant],
        now: DateTime<Utc>,
        expected: Option<&AuthorityEnrollment>,
    ) -> Result<()> {
        if room.as_str().trim().is_empty()
            || room.as_str().trim() != room.as_str()
            || name.trim().is_empty()
            || ordering_node.trim().is_empty()
            || roster.is_empty()
            || roster.len() > 128
        {
            return Err(RoomStoreError::Encode("invalid replica bootstrap".into()));
        }
        let mut ids = std::collections::HashSet::new();
        if roster.iter().any(|p| {
            p.kind != RoomParticipantKind::Human
                || p.id.trim().is_empty()
                || p.id.trim() != p.id
                || p.display_name.trim().is_empty()
                || !ids.insert(p.id.as_str())
        }) {
            return Err(RoomStoreError::Encode("invalid replica roster".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected {
            if expected.node_key != ordering_node {
                return Err(RoomStoreError::Encode(
                    "unexpected room ordering enrollment".into(),
                ));
            }
            room_authority::require_current_on(
                &tx,
                expected,
                &expected.node_key,
                expected.user_id,
                &expected.member_id,
            )?;
        }
        let exists: Option<i64> = tx
            .query_row("SELECT 1 FROM rooms WHERE id=?1", [room.as_str()], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_some() {
            let existing: Option<(String,String,String)> = tx.query_row(
                "SELECT r.name,p.ordering_node,p.local_role FROM rooms r JOIN room_replication p ON p.room_id=r.id WHERE r.id=?1 AND r.closed_at IS NULL",
                [room.as_str()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
            ).optional()?;
            let mut stmt = tx.prepare(
                "SELECT id,kind,display_name FROM participants WHERE room_id=?1 ORDER BY position",
            )?;
            let stored = stmt
                .query_map([room.as_str()], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let expected: Vec<_> = roster
                .iter()
                .map(|p| (p.id.clone(), "human".to_string(), p.display_name.clone()))
                .collect();
            if existing
                == Some((
                    name.to_owned(),
                    ordering_node.to_owned(),
                    "replica".to_owned(),
                ))
                && stored == expected
            {
                return Ok(());
            }
            return Err(RoomStoreError::AlreadyExists(room.clone()));
        }
        tx.execute(
            "INSERT INTO rooms(id,name,created_at,updated_at) VALUES(?1,?2,?3,?3)",
            params![room.as_str(), name, fmt_ts(now)],
        )?;
        for (position, p) in roster.iter().enumerate() {
            tx.execute("INSERT INTO participants(room_id,id,kind,display_name,position) VALUES(?1,?2,'human',?3,?4)",params![room.as_str(),p.id,p.display_name,position as i64])?;
        }
        tx.execute("INSERT INTO room_replication(room_id,ordering_node,local_role) VALUES(?1,?2,'replica')",params![room.as_str(),ordering_node])?;
        tx.execute(
            "INSERT INTO room_replication_import_holds(room_id,generation,active) VALUES(?1,1,1)",
            [room.as_str()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Ordering-node append. Caller must authenticate the source node and its
    /// member binding; roster membership and exact retries are checked here in
    /// the same transaction as transcript sequence allocation.
    pub fn submit_replicated_human_message(
        &mut self,
        room: &RoomKey,
        source_node: &str,
        member: &str,
        user_id: u64,
        event_id: &str,
        body: &str,
        now: DateTime<Utc>,
    ) -> Result<RoomMessage> {
        self.submit_replicated_human_message_inner(
            room,
            source_node,
            member,
            user_id,
            event_id,
            body,
            now,
            None,
        )
    }

    /// Append a replica message only while its live connection enrollment is current.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_replicated_human_message_bound(
        &mut self,
        room: &RoomKey,
        source_node: &str,
        member: &str,
        user_id: u64,
        event_id: &str,
        body: &str,
        now: DateTime<Utc>,
        enrollment: &AuthorityEnrollment,
    ) -> Result<RoomMessage> {
        self.submit_replicated_human_message_inner(
            room,
            source_node,
            member,
            user_id,
            event_id,
            body,
            now,
            Some(enrollment),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_replicated_human_message_inner(
        &mut self,
        room: &RoomKey,
        source_node: &str,
        member: &str,
        user_id: u64,
        event_id: &str,
        body: &str,
        now: DateTime<Utc>,
        enrollment: Option<&AuthorityEnrollment>,
    ) -> Result<RoomMessage> {
        if [source_node, member, event_id]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 512)
            || body.is_empty()
            || body.len() > 65536
        {
            return Err(RoomStoreError::Encode(
                "invalid replicated submission".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = enrollment {
            room_authority::require_current_on(&tx, expected, source_node, user_id, member)?;
            room_authority::require_room_member_on(&tx, room, member)?;
        }
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let role: Option<String> = tx
            .query_row(
                "SELECT local_role FROM room_replication WHERE room_id=?1",
                [room.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        if role.as_deref() != Some("ordering") {
            return Err(RoomStoreError::Encode("not room ordering node".into()));
        }
        let rejected: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_rejections WHERE room_id=?1 AND event_id=?2 AND scope='ordering')",params![room.as_str(),event_id],|r|r.get(0))?;
        if rejected {
            return Err(RoomStoreError::Encode(
                "event was definitively rejected".into(),
            ));
        }
        let current: Option<String> = tx
            .query_row(
                "SELECT kind FROM participants WHERE room_id=?1 AND id=?2",
                params![room.as_str(), member],
                |r| r.get(0),
            )
            .optional()?;
        if current.as_deref() != Some("human") {
            return Err(RoomStoreError::Encode(
                "submission requires current human member".into(),
            ));
        }
        let prior: Option<(String,String,String,i64)> = tx.query_row("SELECT source_node,author_id,body,seq FROM room_replication_submissions WHERE room_id=?1 AND event_id=?2", params![room.as_str(),event_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        check_replication_principal(&tx, room, event_id, "ordering", user_id, prior.is_none())?;
        if let Some((node, author, old_body, seq)) = prior {
            if node != source_node || author != member || old_body != body {
                return Err(RoomStoreError::Encode(
                    "conflicting replicated submission replay".into(),
                ));
            }
            let kind: Option<String> = tx.query_row(
                "SELECT kind FROM room_replication_submission_types WHERE room_id=?1 AND event_id=?2",
                params![room.as_str(), event_id], |r| r.get(0)).optional()?;
            if kind.as_deref() != Some("message") {
                return Err(RoomStoreError::Encode(
                    "replicated event type unavailable or conflict".into(),
                ));
            }
            let msg = tx
                .query_row(
                    &format!(
                        "SELECT {MESSAGE_ROW_COLUMNS} FROM messages WHERE room_id=?1 AND seq=?2"
                    ),
                    params![room.as_str(), seq],
                    RawMessageRow::read,
                )?
                .decode()?;
            if msg.author_id != member
                || msg.author_kind != RoomParticipantKind::Human
                || msg.kind != RoomMessageKind::Message
                || msg.body != body
            {
                return Err(RoomStoreError::Encode(
                    "replicated submission differs from transcript".into(),
                ));
            }
            return Ok(msg);
        }
        let message = Self::insert_message_on(
            &tx,
            room,
            MessageDraft {
                author_id: member,
                author_kind: RoomParticipantKind::Human,
                kind: RoomMessageKind::Message,
                body,
                thread_parent_seq: None,
                session_id: None,
                attachment_id: None,
            },
            now,
        )?;
        room_trigger_delivery::enqueue_on(&tx, room, &message)?;
        tx.execute("INSERT INTO room_replication_submissions(room_id,event_id,source_node,author_id,body,seq) VALUES(?1,?2,?3,?4,?5,?6)",params![room.as_str(),event_id,source_node,member,body,i64::try_from(message.seq).map_err(|_| RoomStoreError::Encode("sequence overflow".into()))?])?;
        tx.execute("INSERT INTO room_replication_submission_types(room_id,event_id,kind) VALUES(?1,?2,'message')",params![room.as_str(),event_id])?;
        Self::touch_on(&tx, room, now)?;
        tx.commit()?;
        Ok(message)
    }

    /// Persist a local replica submission before attempting transport. The
    /// caller must prove that source_node is this daemon's authenticated node.
    pub fn enqueue_replica_message(
        &mut self,
        room: &RoomKey,
        source_node: &str,
        author: &str,
        user_id: u64,
        event_id: &str,
        body: &str,
    ) -> Result<()> {
        self.enqueue_replica_message_inner(
            room,
            source_node,
            author,
            user_id,
            event_id,
            body,
            false,
            None,
        )
    }

    /// Client intake additionally requires a canonical stable event ID and an
    /// unheld current local projection. The daemon must separately authenticate
    /// the caller and prove fresh ordering authority before exposing this API.
    pub fn enqueue_replica_client_message(
        &mut self,
        room: &RoomKey,
        source_node: &str,
        author: &str,
        user_id: u64,
        event_id: &str,
        body: &str,
    ) -> Result<()> {
        if event_id.len() != 64
            || !event_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(RoomStoreError::Encode("invalid client event ID".into()));
        }
        self.enqueue_replica_message_inner(
            room,
            source_node,
            author,
            user_id,
            event_id,
            body,
            true,
            None,
        )
    }

    /// Persist a non-authoritative local intent for an exact live principal.
    /// Current local and ordering enrollments are checked in the same write
    /// transaction. Only the ordering node can accept or reject the intent;
    /// this local record is never a grant of fresh ordering authority.
    pub fn enqueue_replica_client_message_bound(
        &mut self,
        room: &RoomKey,
        local: &AuthorityEnrollment,
        ordering: &AuthorityEnrollment,
        event_id: &str,
        body: &str,
    ) -> Result<()> {
        if event_id.len() != 64
            || !event_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(RoomStoreError::Encode("invalid client event ID".into()));
        }
        self.enqueue_replica_message_inner(
            room,
            &local.node_key,
            &local.member_id,
            local.user_id,
            event_id,
            body,
            true,
            Some((local, ordering)),
        )
    }

    fn enqueue_replica_message_inner(
        &mut self,
        room: &RoomKey,
        source_node: &str,
        author: &str,
        user_id: u64,
        event_id: &str,
        body: &str,
        client: bool,
        bound: Option<(&AuthorityEnrollment, &AuthorityEnrollment)>,
    ) -> Result<()> {
        if [source_node, author, event_id]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 512)
            || body.is_empty()
            || body.len() > 65536
        {
            return Err(RoomStoreError::Encode(
                "invalid replication outbox request".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((local, ordering)) = bound {
            room_authority::require_current_on(&tx, local, source_node, user_id, author)?;
            room_authority::require_current_on(
                &tx,
                ordering,
                &ordering.node_key,
                ordering.user_id,
                &ordering.member_id,
            )?;
            let matches: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM room_replication WHERE room_id=?1 AND local_role='replica' AND ordering_node=?2)",
                params![room.as_str(), ordering.node_key], |row| row.get(0),
            )?;
            if !matches || ordering.node_key == local.node_key {
                return Err(RoomStoreError::Encode(
                    "replica ordering authority changed".into(),
                ));
            }
        }
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        if client {
            let ready: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_import_holds h JOIN room_replication p ON p.room_id=h.room_id WHERE h.room_id=?1 AND p.local_role='replica' AND h.active=0) AND NOT EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=?1) AND NOT EXISTS(SELECT 1 FROM room_pending_close WHERE room_id=?1)",[room.as_str()],|r|r.get(0))?;
            if !ready || !room_authority::room_member_on(&tx, room, author)? {
                return Err(RoomStoreError::Encode(
                    "replica client authority unavailable".into(),
                ));
            }
        }
        let role: Option<String> = tx
            .query_row(
                "SELECT local_role FROM room_replication WHERE room_id=?1",
                [room.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        let kind: Option<String> = tx
            .query_row(
                "SELECT kind FROM participants WHERE room_id=?1 AND id=?2",
                params![room.as_str(), author],
                |r| r.get(0),
            )
            .optional()?;
        if role.as_deref() != Some("replica") || kind.as_deref() != Some("human") {
            return Err(RoomStoreError::Encode(
                "replica or member unavailable".into(),
            ));
        }
        let work_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_replication_work_outbox WHERE room_id=?1 AND event_id=?2)",
            params![room.as_str(),event_id], |r| r.get(0))?;
        if work_exists {
            return Err(RoomStoreError::Encode("replica event type conflict".into()));
        }
        let rejected: Option<(String,String)> = tx.query_row("SELECT item_json,reason FROM room_replication_rejections WHERE room_id=?1 AND event_id=?2 AND scope='replica'",params![room.as_str(),event_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if let Some((json, reason)) = rejected {
            check_replication_principal(&tx, room, event_id, "replica", user_id, false)?;
            let old: ReplicationPending = serde_json::from_str(&json)
                .map_err(|_| RoomStoreError::Encode("replica event type conflict".into()))?;
            return if reason == "cancelled_by_submitter"
                && old
                    == (ReplicationPending {
                        event_id: event_id.into(),
                        source_node: source_node.into(),
                        author_id: author.into(),
                        user_id,
                        body: body.into(),
                    })
            {
                Ok(())
            } else {
                Err(RoomStoreError::Encode(
                    "conflicting rejected event replay".into(),
                ))
            };
        }
        let known: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_outbox WHERE room_id=?1 AND event_id=?2) OR EXISTS(SELECT 1 FROM room_replication_outbox_done WHERE room_id=?1 AND event_id=?2)",params![room.as_str(),event_id],|r|r.get(0))?;
        check_replication_principal(&tx, room, event_id, "replica", user_id, !known)?;
        let done: Option<(String,String,String,String)> = tx.query_row(
            "SELECT kind,source_node,author_id,body FROM room_replication_outbox_done WHERE room_id=?1 AND event_id=?2",
            params![room.as_str(),event_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        if let Some((kind, node, id, text)) = done {
            return if (kind.as_str(), node.as_str(), id.as_str(), text.as_str())
                == ("message", source_node, author, body)
            {
                Ok(())
            } else {
                Err(RoomStoreError::Encode(
                    "conflicting completed event replay".into(),
                ))
            };
        }
        let prior: Option<(String,String,String)> = tx.query_row("SELECT source_node,author_id,body FROM room_replication_outbox WHERE room_id=?1 AND event_id=?2",params![room.as_str(),event_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        match prior {
            Some((node, id, text)) if node == source_node && id == author && text == body => {
                return Ok(())
            }
            Some(_) => {
                return Err(RoomStoreError::Encode(
                    "conflicting replica outbox replay".into(),
                ))
            }
            None => {}
        }
        tx.execute("INSERT INTO room_replication_outbox(room_id,event_id,source_node,author_id,body) VALUES(?1,?2,?3,?4,?5)",params![room.as_str(),event_id,source_node,author,body])?;
        tx.commit()?;
        Ok(())
    }

    /// Persist a work request for later authenticated delivery. Callers must
    /// authenticate the local node/member and check fresh ordering authority;
    /// the local roster is only a fail-closed filter, never an authority grant.
    pub fn enqueue_replica_work(
        &mut self,
        room: &RoomKey,
        item: &ReplicationWorkPending,
    ) -> Result<()> {
        if [
            &item.source_node,
            &item.author_id,
            &item.event_id,
            &item.job_id,
            &item.repo,
            &item.harness,
        ]
        .iter()
        .any(|s| s.trim().is_empty() || s.len() > 512)
            || item.body.is_empty()
            || item.body.len() > 65536
        {
            return Err(RoomStoreError::Encode("invalid replica work".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let eligible: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_replication p JOIN rooms r ON r.id=p.room_id JOIN participants m ON m.room_id=p.room_id WHERE p.room_id=?1 AND p.local_role='replica' AND r.closed_at IS NULL AND m.kind='human' AND m.id=?2)",
            params![room.as_str(),item.author_id], |r| r.get(0))?;
        if !eligible {
            return Err(RoomStoreError::Encode(
                "replica or member unavailable".into(),
            ));
        }
        let rejection: Option<String> = tx.query_row("SELECT item_json FROM room_replication_rejections WHERE room_id=?1 AND event_id=?2 AND scope='replica'",params![room.as_str(),item.event_id],|r|r.get(0)).optional()?;
        if let Some(json) = rejection {
            let old: ReplicationWorkPending =
                serde_json::from_str(&json).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
            return if old == *item {
                Ok(())
            } else {
                Err(RoomStoreError::Encode(
                    "conflicting rejected event replay".into(),
                ))
            };
        }
        let message_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_replication_outbox WHERE room_id=?1 AND event_id=?2)",
            params![room.as_str(), item.event_id],
            |r| r.get(0),
        )?;
        if message_exists {
            return Err(RoomStoreError::Encode("replica event type conflict".into()));
        }
        let known: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_work_outbox WHERE room_id=?1 AND event_id=?2) OR EXISTS(SELECT 1 FROM room_replication_outbox_done WHERE room_id=?1 AND event_id=?2)",params![room.as_str(),item.event_id],|r|r.get(0))?;
        check_replication_principal(&tx, room, &item.event_id, "replica", item.user_id, !known)?;
        let done: Option<(String,String,String,String,Option<String>,Option<String>,Option<String>)> = tx.query_row(
            "SELECT kind,source_node,author_id,body,job_id,repo,harness FROM room_replication_outbox_done WHERE room_id=?1 AND event_id=?2",
            params![room.as_str(),item.event_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional()?;
        if let Some((kind, node, id, text, job, repo, harness)) = done {
            return if kind == "work"
                && node == item.source_node
                && id == item.author_id
                && text == item.body
                && job.as_deref() == Some(item.job_id.as_str())
                && repo.as_deref() == Some(item.repo.as_str())
                && harness.as_deref() == Some(item.harness.as_str())
            {
                Ok(())
            } else {
                Err(RoomStoreError::Encode(
                    "conflicting completed event replay".into(),
                ))
            };
        }
        let prior = tx.query_row("SELECT event_id,source_node,author_id,body,job_id,repo,harness FROM room_replication_work_outbox WHERE room_id=?1 AND event_id=?2", params![room.as_str(),item.event_id], |r| Ok(ReplicationWorkPending { event_id:r.get(0)?,source_node:r.get(1)?,author_id:r.get(2)?,user_id:item.user_id,body:r.get(3)?,job_id:r.get(4)?,repo:r.get(5)?,harness:r.get(6)? })).optional()?;
        match prior {
            Some(existing) if existing == *item => return Ok(()),
            Some(_) => {
                return Err(RoomStoreError::Encode(
                    "conflicting replica work replay".into(),
                ))
            }
            None => {}
        }
        tx.execute("INSERT INTO room_replication_work_outbox(room_id,event_id,source_node,author_id,body,job_id,repo,harness) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![room.as_str(),item.event_id,item.source_node,item.author_id,item.body,item.job_id,item.repo,item.harness])?;
        tx.commit()?;
        Ok(())
    }

    pub fn pending_replica_work(&self, room: &RoomKey) -> Result<Vec<ReplicationWorkPending>> {
        let mut stmt = self.conn.prepare("SELECT o.event_id,o.source_node,o.author_id,o.body,o.job_id,o.repo,o.harness,q.user_id FROM room_replication_work_outbox o JOIN room_replication_principals q ON q.room_id=o.room_id AND q.event_id=o.event_id AND q.scope='replica' JOIN participants p ON p.room_id=o.room_id AND p.id=o.author_id AND p.kind='human' JOIN rooms r ON r.id=o.room_id AND r.closed_at IS NULL WHERE o.room_id=?1 ORDER BY o.position LIMIT 128")?;
        let rows = stmt
            .query_map([room.as_str()], |r| {
                Ok(ReplicationWorkPending {
                    event_id: r.get(0)?,
                    source_node: r.get(1)?,
                    author_id: r.get(2)?,
                    body: r.get(3)?,
                    job_id: r.get(4)?,
                    repo: r.get(5)?,
                    harness: r.get(6)?,
                    user_id: decode_replication_user(r.get(7)?)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The legacy outboxes have independent sequence counters. Their relative
    /// order cannot be reconstructed, including for currently ineligible rows.
    pub fn replica_outbox_has_mixed_types(&self, room: &RoomKey) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_outbox WHERE room_id=?1) AND EXISTS(SELECT 1 FROM room_replication_work_outbox WHERE room_id=?1)", [room.as_str()], |r| r.get(0))?)
    }

    pub fn pending_replica_batch(
        &self,
        room: &RoomKey,
        local_node: &str,
        local_member: &str,
        local_user: u64,
    ) -> Result<(Vec<ReplicationWorkPending>, Vec<ReplicationPending>)> {
        if local_user == 0 {
            return Err(RoomStoreError::Encode("invalid replication user".into()));
        }
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred)?;
        let rebind: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_replication_outbox o WHERE o.room_id=?1 AND (o.source_node<>?2 OR o.author_id<>?3 OR NOT EXISTS(SELECT 1 FROM room_replication_principals p WHERE p.room_id=o.room_id AND p.event_id=o.event_id AND p.scope='replica' AND p.user_id=?4))) OR EXISTS(SELECT 1 FROM room_replication_work_outbox o WHERE o.room_id=?1 AND (o.source_node<>?2 OR o.author_id<>?3 OR NOT EXISTS(SELECT 1 FROM room_replication_principals p WHERE p.room_id=o.room_id AND p.event_id=o.event_id AND p.scope='replica' AND p.user_id=?4)))",
            params![room.as_str(),local_node,local_member,local_user.to_string()], |r| r.get(0))?;
        if rebind {
            return Err(RoomStoreError::Encode(
                "replica outbox node or member identity changed".into(),
            ));
        }
        let missing: bool = self.conn.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_outbox o WHERE o.room_id=?1 AND NOT EXISTS(SELECT 1 FROM room_replication_queue_order q WHERE q.room_id=o.room_id AND q.event_id=o.event_id AND q.kind='message')) OR EXISTS(SELECT 1 FROM room_replication_work_outbox o WHERE o.room_id=?1 AND NOT EXISTS(SELECT 1 FROM room_replication_queue_order q WHERE q.room_id=o.room_id AND q.event_id=o.event_id AND q.kind='work'))", [room.as_str()], |r| r.get(0))?;
        if missing {
            return Err(RoomStoreError::Encode(
                "legacy replica outbox ordering requires recovery".into(),
            ));
        }
        let batch = (
            self.pending_replica_work(room)?,
            self.pending_replica_messages(room)?,
        );
        tx.commit()?;
        Ok(batch)
    }

    /// Preserve the committed interleaving. A stale roster may hide the head;
    /// in that case hold the entire suffix rather than delivering out of order.
    pub fn pending_replica_ordered(
        &self,
        room: &RoomKey,
        node: &str,
        member: &str,
        user: u64,
    ) -> Result<Vec<ReplicationQueueItem>> {
        let (work, messages) = self.pending_replica_batch(room, node, member, user)?;
        let mut stmt = self.conn.prepare("SELECT event_id,kind FROM room_replication_queue_order WHERE room_id=?1 ORDER BY position LIMIT 128")?;
        let order = stmt
            .query_map([room.as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut result = Vec::new();
        for (event, kind) in order {
            match kind.as_str() {
                "message" => match messages.iter().find(|item| item.event_id == event) {
                    Some(item) => result.push(ReplicationQueueItem::Message(item.clone())),
                    None => break,
                },
                "work" => match work.iter().find(|item| item.event_id == event) {
                    Some(item) => result.push(ReplicationQueueItem::Work(item.clone())),
                    None => break,
                },
                _ => return Err(RoomStoreError::Encode("invalid replica queue kind".into())),
            }
        }
        Ok(result)
    }

    /// Atomically reserve an exact policy rejection only when no accepted
    /// submission exists. An already accepted event must be resolved through
    /// the original authoritative receipt, never converted to a rejection.
    pub fn reject_ordering_work(
        &mut self,
        room: &RoomKey,
        item: &ReplicationWorkPending,
    ) -> Result<OrderingRejection> {
        self.reject_ordering_work_inner(room, item, None)
    }

    /// Explicitly abandon an exact message. This is never an automatic retry
    /// policy: if acceptance already committed, the caller must fetch the
    /// original receipt instead of recording a rejection.
    pub fn cancel_ordering_message_bound(
        &mut self,
        room: &RoomKey,
        item: &ReplicationPending,
        enrollment: &AuthorityEnrollment,
    ) -> Result<OrderingRejection> {
        if [&item.source_node, &item.author_id, &item.event_id]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 512)
            || item.user_id == 0
            || item.body.is_empty()
            || item.body.len() > 65_536
        {
            return Err(RoomStoreError::Encode(
                "invalid cancellation request".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        room_authority::require_current_on(
            &tx,
            enrollment,
            &item.source_node,
            item.user_id,
            &item.author_id,
        )?;
        room_authority::require_room_member_on(&tx, room, &item.author_id)?;
        let ordering: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication p JOIN rooms r ON r.id=p.room_id WHERE p.room_id=?1 AND p.local_role='ordering' AND r.closed_at IS NULL)",[room.as_str()],|r|r.get(0))?;
        if !ordering {
            return Err(RoomStoreError::Encode(
                "ordering authority unavailable".into(),
            ));
        }
        let accepted: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_submissions WHERE room_id=?1 AND event_id=?2)",params![room.as_str(),item.event_id],|r|r.get(0))?;
        if accepted {
            return Ok(OrderingRejection::AlreadyAccepted);
        }
        let json =
            serde_json::to_string(item).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        let prior: Option<(String,String)> = tx.query_row("SELECT item_json,reason FROM room_replication_rejections WHERE room_id=?1 AND event_id=?2 AND scope='ordering'",params![room.as_str(),item.event_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        match prior {
            Some((old, reason)) if old == json && reason == "cancelled_by_submitter" => {
                check_replication_principal(
                    &tx,
                    room,
                    &item.event_id,
                    "ordering",
                    item.user_id,
                    false,
                )?;
            }
            Some(_) => {
                return Err(RoomStoreError::Encode(
                    "conflicting rejected event replay".into(),
                ))
            }
            None => {
                check_replication_principal(
                    &tx,
                    room,
                    &item.event_id,
                    "ordering",
                    item.user_id,
                    true,
                )?;
                tx.execute("INSERT INTO room_replication_rejections(room_id,event_id,scope,item_json,reason) VALUES(?1,?2,'ordering',?3,'cancelled_by_submitter')",params![room.as_str(),item.event_id,json])?;
            }
        }
        tx.commit()?;
        Ok(OrderingRejection::Rejected)
    }

    /// Apply only a caller-validated authenticated exact cancellation receipt.
    pub fn reject_replica_message(
        &mut self,
        room: &RoomKey,
        rejection: &ReplicationMessageRejection,
    ) -> Result<bool> {
        self.reject_replica_message_inner(room, rejection, None)
    }
    pub fn reject_replica_message_bound(
        &mut self,
        room: &RoomKey,
        rejection: &ReplicationMessageRejection,
        expected: &AuthorityEnrollment,
    ) -> Result<bool> {
        self.reject_replica_message_inner(room, rejection, Some(expected))
    }
    fn reject_replica_message_inner(
        &mut self,
        room: &RoomKey,
        rejection: &ReplicationMessageRejection,
        expected: Option<&AuthorityEnrollment>,
    ) -> Result<bool> {
        if rejection.reason != "cancelled_by_submitter" {
            return Err(RoomStoreError::Encode("unknown rejection reason".into()));
        }
        let item = &rejection.item;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected {
            Self::require_replica_ordering_on(&tx, room, expected)?;
        }
        Self::require_replica_settlement_on(&tx, room)?;
        check_replication_principal(&tx, room, &item.event_id, "replica", item.user_id, false)?;
        let removed = tx.execute("DELETE FROM room_replication_outbox WHERE room_id=?1 AND event_id=?2 AND source_node=?3 AND author_id=?4 AND body=?5",params![room.as_str(),item.event_id,item.source_node,item.author_id,item.body])?;
        if removed != 1 {
            return Ok(false);
        }
        let json =
            serde_json::to_string(item).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        tx.execute("INSERT INTO room_replication_rejections(room_id,event_id,scope,item_json,reason) VALUES(?1,?2,'replica',?3,?4)",params![room.as_str(),item.event_id,json,rejection.reason])?;
        tx.commit()?;
        Ok(true)
    }

    /// Reject an exact pending work item only while its caller remains enrolled.
    pub fn reject_ordering_work_bound(
        &mut self,
        room: &RoomKey,
        item: &ReplicationWorkPending,
        enrollment: &AuthorityEnrollment,
    ) -> Result<OrderingRejection> {
        self.reject_ordering_work_inner(room, item, Some(enrollment))
    }

    fn reject_ordering_work_inner(
        &mut self,
        room: &RoomKey,
        item: &ReplicationWorkPending,
        enrollment: Option<&AuthorityEnrollment>,
    ) -> Result<OrderingRejection> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = enrollment {
            room_authority::require_current_on(
                &tx,
                expected,
                &item.source_node,
                item.user_id,
                &item.author_id,
            )?;
            room_authority::require_room_member_on(&tx, room, &item.author_id)?;
        }
        let eligible: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication p JOIN rooms r ON r.id=p.room_id JOIN participants m ON m.room_id=p.room_id WHERE p.room_id=?1 AND p.local_role='ordering' AND r.closed_at IS NULL AND m.kind='human' AND m.id=?2)",params![room.as_str(),item.author_id],|r|r.get(0))?;
        if !eligible {
            return Err(RoomStoreError::Encode(
                "ordering authority unavailable".into(),
            ));
        }
        let accepted: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_submissions WHERE room_id=?1 AND event_id=?2)",params![room.as_str(),item.event_id],|r|r.get(0))?;
        if accepted {
            return Ok(OrderingRejection::AlreadyAccepted);
        }
        let json =
            serde_json::to_string(item).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        if json.len() > 70_000
            || item.event_id.is_empty()
            || item.source_node.is_empty()
            || item.author_id.is_empty()
            || item.user_id == 0
        {
            return Err(RoomStoreError::Encode("invalid rejection request".into()));
        }
        let prior: Option<(String,String)> = tx.query_row("SELECT item_json,reason FROM room_replication_rejections WHERE room_id=?1 AND event_id=?2 AND scope='ordering'",params![room.as_str(),item.event_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        match prior {
            Some((old, reason)) if old == json && reason == "policy_denied" => {
                check_replication_principal(
                    &tx,
                    room,
                    &item.event_id,
                    "ordering",
                    item.user_id,
                    false,
                )?;
            }
            Some(_) => {
                return Err(RoomStoreError::Encode(
                    "conflicting rejected event replay".into(),
                ))
            }
            None => {
                if enrollment.is_some()
                    && room_authority::factory_rule_on(&tx, room, &item.repo, &item.harness)?
                {
                    // Existing rejections replay above even after a later policy
                    // change, but a stale policy check cannot create a new one.
                    return Err(RoomStoreError::Encode("factory policy changed".into()));
                }
                super::room_replication::check_replication_principal(
                    &tx,
                    room,
                    &item.event_id,
                    "ordering",
                    item.user_id,
                    true,
                )?;
                tx.execute("INSERT INTO room_replication_rejections(room_id,event_id,scope,item_json,reason) VALUES(?1,?2,'ordering',?3,'policy_denied')",params![room.as_str(),item.event_id,json])?;
            }
        }
        tx.commit()?;
        Ok(OrderingRejection::Rejected)
    }

    /// Persist only an authenticated ordering-node rejection for the exact
    /// queued work item. All transport errors leave the queue unchanged.
    pub fn reject_replica_work(
        &mut self,
        room: &RoomKey,
        rejection: &ReplicationRejection,
    ) -> Result<bool> {
        self.reject_replica_work_inner(room, rejection, None)
    }
    pub fn reject_replica_work_bound(
        &mut self,
        room: &RoomKey,
        rejection: &ReplicationRejection,
        expected: &AuthorityEnrollment,
    ) -> Result<bool> {
        self.reject_replica_work_inner(room, rejection, Some(expected))
    }
    fn reject_replica_work_inner(
        &mut self,
        room: &RoomKey,
        rejection: &ReplicationRejection,
        expected: Option<&AuthorityEnrollment>,
    ) -> Result<bool> {
        if rejection.reason != "policy_denied" {
            return Err(RoomStoreError::Encode("unknown rejection reason".into()));
        }
        let item = &rejection.item;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected {
            Self::require_replica_ordering_on(&tx, room, expected)?;
        }
        Self::require_replica_settlement_on(&tx, room)?;
        check_replication_principal(&tx, room, &item.event_id, "replica", item.user_id, false)?;
        let removed = tx.execute("DELETE FROM room_replication_work_outbox WHERE room_id=?1 AND event_id=?2 AND source_node=?3 AND author_id=?4 AND body=?5 AND job_id=?6 AND repo=?7 AND harness=?8",params![room.as_str(),item.event_id,item.source_node,item.author_id,item.body,item.job_id,item.repo,item.harness])?;
        if removed != 1 {
            return Ok(false);
        }
        let json =
            serde_json::to_string(item).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        tx.execute("INSERT INTO room_replication_rejections(room_id,event_id,scope,item_json,reason) VALUES(?1,?2,'replica',?3,?4)",params![room.as_str(),item.event_id,json,rejection.reason])?;
        tx.commit()?;
        Ok(true)
    }

    /// Forget only an exact request whose human transcript row is durable.
    /// The caller first validates the authoritative factory receipt in full.
    pub fn confirm_replica_work(
        &mut self,
        room: &RoomKey,
        item: &ReplicationWorkPending,
        seq: u64,
        job: &FactoryJob,
    ) -> Result<bool> {
        self.confirm_replica_work_inner(room, item, seq, job, None)
    }
    pub fn confirm_replica_work_bound(
        &mut self,
        room: &RoomKey,
        item: &ReplicationWorkPending,
        seq: u64,
        job: &FactoryJob,
        expected: &AuthorityEnrollment,
    ) -> Result<bool> {
        self.confirm_replica_work_inner(room, item, seq, job, Some(expected))
    }
    fn confirm_replica_work_inner(
        &mut self,
        room: &RoomKey,
        item: &ReplicationWorkPending,
        seq: u64,
        job: &FactoryJob,
        expected: Option<&AuthorityEnrollment>,
    ) -> Result<bool> {
        if job.id != item.job_id
            || job.room_id != room.as_str()
            || u64::try_from(job.message_seq).ok() != Some(seq)
            || job.requested_by != item.author_id
            || job.prompt != item.body
            || job.repo != item.repo
            || job.harness != item.harness
        {
            return Err(RoomStoreError::Encode("work receipt mismatch".into()));
        }
        let job_json =
            serde_json::to_string(job).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        let seq = i64::try_from(seq)
            .map_err(|_| RoomStoreError::Encode("replica sequence overflow".into()))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected {
            Self::require_replica_ordering_on(&tx, room, expected)?;
        }
        Self::require_replica_settlement_on(&tx, room)?;
        check_replication_principal(&tx, room, &item.event_id, "replica", item.user_id, false)?;
        let matched: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE room_id=?1 AND seq=?2 AND author_id=?3 AND author_kind='human' AND kind='message' AND body=?4)",params![room.as_str(),seq,item.author_id,item.body],|r|r.get(0))?;
        if !matched {
            return Err(RoomStoreError::Encode(
                "confirmed work message absent from replica".into(),
            ));
        }
        let removed = tx.execute("DELETE FROM room_replication_work_outbox WHERE room_id=?1 AND event_id=?2 AND source_node=?3 AND author_id=?4 AND body=?5 AND job_id=?6 AND repo=?7 AND harness=?8",params![room.as_str(),item.event_id,item.source_node,item.author_id,item.body,item.job_id,item.repo,item.harness])?;
        if removed == 1 {
            tx.execute("INSERT INTO room_replication_outbox_done(room_id,event_id,kind,source_node,author_id,body,job_id,repo,harness) VALUES(?1,?2,'work',?3,?4,?5,?6,?7,?8)",params![room.as_str(),item.event_id,item.source_node,item.author_id,item.body,item.job_id,item.repo,item.harness])?;
            tx.execute("INSERT INTO room_replication_receipts(room_id,event_id,scope,seq,job_json) VALUES(?1,?2,'replica',?3,?4)",params![room.as_str(),item.event_id,seq,job_json])?;
        }
        tx.commit()?;
        Ok(removed == 1)
    }

    pub fn pending_replica_messages(&self, room: &RoomKey) -> Result<Vec<ReplicationPending>> {
        let mut stmt = self.conn.prepare("SELECT o.event_id,o.source_node,o.author_id,o.body,q.user_id FROM room_replication_outbox o JOIN room_replication_principals q ON q.room_id=o.room_id AND q.event_id=o.event_id AND q.scope='replica' JOIN participants p ON p.room_id=o.room_id AND p.id=o.author_id AND p.kind='human' JOIN rooms r ON r.id=o.room_id AND r.closed_at IS NULL WHERE o.room_id=?1 ORDER BY o.position LIMIT 128")?;
        let rows = stmt
            .query_map([room.as_str()], |r| {
                Ok(ReplicationPending {
                    event_id: r.get(0)?,
                    source_node: r.get(1)?,
                    author_id: r.get(2)?,
                    body: r.get(3)?,
                    user_id: decode_replication_user(r.get(4)?)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Return the immutable receipt for a previously confirmed exact event.
    /// The caller must authenticate the principal and obtain fresh ordering
    /// authorization, then call the matching enqueue method to check all
    /// request fields before exposing this result.
    pub fn replica_receipt(
        &self,
        room: &RoomKey,
        event: &str,
        node: &str,
        member: &str,
        user: u64,
    ) -> Result<Option<(RoomMessage, Option<FactoryJob>)>> {
        let row: Option<(i64, Option<String>, String)> = self.conn.query_row(
            "SELECT x.seq,x.job_json,d.kind FROM room_replication_receipts x JOIN room_replication_outbox_done d ON d.room_id=x.room_id AND d.event_id=x.event_id JOIN room_replication_principals p ON p.room_id=x.room_id AND p.event_id=x.event_id AND p.scope='replica' JOIN participants m ON m.room_id=x.room_id AND m.id=d.author_id AND m.kind='human' JOIN rooms r ON r.id=x.room_id AND r.closed_at IS NULL WHERE x.room_id=?1 AND x.event_id=?2 AND x.scope='replica' AND d.source_node=?3 AND d.author_id=?4 AND p.user_id=?5",
            params![room.as_str(),event,node,member,user.to_string()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        let Some((seq, json, kind)) = row else {
            return Ok(None);
        };
        let message = self
            .conn
            .query_row(
                &format!("SELECT {MESSAGE_ROW_COLUMNS} FROM messages WHERE room_id=?1 AND seq=?2"),
                params![room.as_str(), seq],
                RawMessageRow::read,
            )?
            .decode()?;
        let job = match (kind.as_str(), json) {
            ("message", None) => None,
            ("work", Some(json)) => Some(
                serde_json::from_str::<FactoryJob>(&json)
                    .map_err(|e| RoomStoreError::Encode(e.to_string()))?,
            ),
            _ => return Err(RoomStoreError::Encode("invalid replica receipt".into())),
        };
        Ok(Some((message, job)))
    }

    /// Remove an outbox entry only after the exact acknowledged transcript row
    /// has been durably imported on the replica.
    pub fn confirm_replica_message(
        &mut self,
        room: &RoomKey,
        pending: &ReplicationPending,
        seq: u64,
    ) -> Result<bool> {
        self.confirm_replica_message_inner(room, pending, seq, None)
    }
    pub fn confirm_replica_message_bound(
        &mut self,
        room: &RoomKey,
        pending: &ReplicationPending,
        seq: u64,
        expected: &AuthorityEnrollment,
    ) -> Result<bool> {
        self.confirm_replica_message_inner(room, pending, seq, Some(expected))
    }
    fn confirm_replica_message_inner(
        &mut self,
        room: &RoomKey,
        pending: &ReplicationPending,
        seq: u64,
        expected: Option<&AuthorityEnrollment>,
    ) -> Result<bool> {
        let seq = i64::try_from(seq)
            .map_err(|_| RoomStoreError::Encode("replica sequence overflow".into()))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected {
            Self::require_replica_ordering_on(&tx, room, expected)?;
        }
        Self::require_replica_settlement_on(&tx, room)?;
        check_replication_principal(
            &tx,
            room,
            &pending.event_id,
            "replica",
            pending.user_id,
            false,
        )?;
        let matched: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE room_id=?1 AND seq=?2 AND author_id=?3 AND author_kind='human' AND kind='message' AND body=?4)",params![room.as_str(),seq,pending.author_id,pending.body],|r|r.get(0))?;
        if !matched {
            return Err(RoomStoreError::Encode(
                "confirmed message absent from replica".into(),
            ));
        }
        let removed = tx.execute("DELETE FROM room_replication_outbox WHERE room_id=?1 AND event_id=?2 AND source_node=?3 AND author_id=?4 AND body=?5",params![room.as_str(),pending.event_id,pending.source_node,pending.author_id,pending.body])?;
        if removed == 1 {
            tx.execute("INSERT INTO room_replication_outbox_done(room_id,event_id,kind,source_node,author_id,body) VALUES(?1,?2,'message',?3,?4,?5)",params![room.as_str(),pending.event_id,pending.source_node,pending.author_id,pending.body])?;
            tx.execute("INSERT INTO room_replication_receipts(room_id,event_id,scope,seq) VALUES(?1,?2,'replica',?3)",params![room.as_str(),pending.event_id,seq])?;
        }
        tx.commit()?;
        Ok(removed == 1)
    }

    /// Apply an ordering node's transcript row. Exact replay is harmless;
    /// gaps and mismatched history fail without writing. Caller must authenticate
    /// `ordering_node` against the actual connection, not a request field.
    pub fn ingest_replicated_room_message(
        &mut self,
        room: &RoomKey,
        ordering_node: &str,
        message: &RoomMessage,
    ) -> Result<bool> {
        self.ingest_replicated_room_message_inner(room, ordering_node, message, None)
    }
    pub fn ingest_replicated_room_message_bound(
        &mut self,
        room: &RoomKey,
        ordering_node: &str,
        message: &RoomMessage,
        expected: &AuthorityEnrollment,
    ) -> Result<bool> {
        self.ingest_replicated_room_message_inner(room, ordering_node, message, Some(expected))
    }
    fn ingest_replicated_room_message_inner(
        &mut self,
        room: &RoomKey,
        ordering_node: &str,
        message: &RoomMessage,
        expected: Option<&AuthorityEnrollment>,
    ) -> Result<bool> {
        let seq = i64::try_from(message.seq)
            .map_err(|_| RoomStoreError::Encode("replicated sequence overflow".into()))?;
        let parent = message
            .thread_parent_seq
            .map(encode_thread_parent_seq)
            .transpose()?;
        let fed = message
            .federated
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected {
            Self::require_replica_ordering_on(&tx, room, expected)?;
        }
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let configured: Option<(String, String)> = tx
            .query_row(
                "SELECT ordering_node,local_role FROM room_replication WHERE room_id=?1",
                [room.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if configured.as_ref().map(|(n, r)| (n.as_str(), r.as_str()))
            != Some((ordering_node, "replica"))
        {
            return Err(RoomStoreError::Encode(
                "unexpected room ordering node".into(),
            ));
        }
        let held: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_import_holds WHERE room_id=?1 AND active=1)", [room.as_str()], |r| r.get(0))?;
        if !held {
            return Err(RoomStoreError::Encode(
                "replica import hold required".into(),
            ));
        }
        let existing = tx
            .query_row(
                &format!("SELECT {MESSAGE_ROW_COLUMNS} FROM messages WHERE room_id=?1 AND seq=?2"),
                params![room.as_str(), seq],
                RawMessageRow::read,
            )
            .optional()?;
        if let Some(raw) = existing {
            return if raw.decode()? == *message {
                Ok(false)
            } else {
                Err(RoomStoreError::Encode(
                    "conflicting replicated transcript".into(),
                ))
            };
        }
        let next: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq)+1,0) FROM messages WHERE room_id=?1",
            [room.as_str()],
            |r| r.get(0),
        )?;
        if seq != next {
            return Err(RoomStoreError::Encode("replicated transcript gap".into()));
        }
        tx.execute(
            "INSERT INTO room_replication_import_guard(room_id) VALUES(?1)",
            [room.as_str()],
        )?;
        tx.execute("INSERT INTO messages(room_id,seq,author_id,author_kind,kind,body,created_at,federated,thread_parent_seq,session_id,attachment_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",params![room.as_str(),seq,message.author_id,encode_participant_kind(message.author_kind),encode_message_kind(message.kind),message.body,fmt_ts(message.created_at),fed,parent,message.session_id,message.attachment_id])?;
        tx.execute(
            "DELETE FROM room_replication_import_guard WHERE room_id=?1",
            [room.as_str()],
        )?;
        Self::touch_on(&tx, room, message.created_at)?;
        tx.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_rooms_cannot_gain_federation_or_reactivate_legacy_conflicts() {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let room = RoomKey::new("ordering");
        let now = Utc::now();
        store.create(room.clone(), "Ordering", None, now).unwrap();
        store
            .add_participant(
                &room,
                RoomParticipant {
                    id: "alice".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Alice".into(),
                },
                now,
            )
            .unwrap();
        store
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let enrollment = store
            .authority_enroll([1; 32], "nodekey:alice", 1, "alice")
            .unwrap();
        assert!(store.ordering_live_authority(&room, &enrollment).unwrap());
        let mut access = store.room_access(&room).unwrap();
        access.state = ocean_core::RoomAccessState::Live;
        assert!(store.replace_room_access(&room, &access).is_err());
        assert!(store
            .install_room_credential(&room, "credential", "alice")
            .is_err());
        let meta = ocean_core::FederatedMessageMeta {
            ledger_event_id: "event".into(),
            global_sequence: 1,
            source_id: "source".into(),
            source_sequence: 1,
            client_event_id: "client".into(),
            origin_principal_id: "principal".into(),
            origin_member_id: "alice".into(),
        };
        assert!(store
            .append_federated_message(
                &room,
                "alice",
                RoomParticipantKind::Human,
                RoomMessageKind::Message,
                "captured sync",
                &meta,
                now
            )
            .is_err());
        assert!(store
            .conn
            .execute(
                "UPDATE messages SET federated='{}' WHERE room_id=?1",
                [room.as_str()]
            )
            .is_err());

        let former = RoomKey::new("former");
        store.create(former.clone(), "Former", None, now).unwrap();
        store
            .append_federated_message(
                &former,
                "alice",
                RoomParticipantKind::Human,
                RoomMessageKind::Message,
                "historical",
                &meta,
                now,
            )
            .unwrap();
        assert!(store
            .configure_room_replication(&former, "nodekey:owner", true)
            .is_err());

        // Simulate a conflict persisted by a pre-guard release; migration must
        // retain a deny even after the visible credential is removed.
        store
            .conn
            .execute_batch("DROP TRIGGER ordering_no_federation_insert")
            .unwrap();
        store
            .install_room_credential(&room, "old", "alice")
            .unwrap();
        store.migrate_room_replication().unwrap();
        assert!(!store.ordering_live_authority(&room, &enrollment).unwrap());
        store.revoke_room_credential(&room).unwrap();
        assert!(!store.ordering_live_authority(&room, &enrollment).unwrap());
    }

    #[test]
    fn replica_import_hold_survives_restart_and_rejects_stale_finish() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replica.db");
        let room = RoomKey::new("shared");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut store = SqliteRoomStore::open(&path).unwrap();
        store
            .provision_room_replica(&room, "Shared", "node-a", &[bob.clone()], Utc::now())
            .unwrap();
        assert!(store.replica_import_held(&room).unwrap());
        let first = store.begin_replica_import(&room).unwrap();
        let second = store.begin_replica_import(&room).unwrap();
        assert!(!store.finish_replica_import(&room, first).unwrap());
        assert!(store.replica_import_held(&room).unwrap());
        assert!(store.finish_replica_import(&room, second).unwrap());
        assert!(!store.replica_import_held(&room).unwrap());
        assert!(store.apply_replica_roster(&room, "node-a", &[bob]).is_err());
        drop(store);
        let mut reopened = SqliteRoomStore::open(&path).unwrap();
        assert!(reopened.replica_import_held(&room).unwrap());
        assert!(!reopened.finish_replica_import(&room, second).unwrap());
        let third = reopened.begin_replica_import(&room).unwrap();
        assert!(reopened.finish_replica_import(&room, third).unwrap());
        assert!(!reopened.replica_import_held(&room).unwrap());
    }

    #[test]
    fn replica_import_cannot_erase_pending_roster_or_close_denials() {
        for pending_close in [false, true] {
            let room = RoomKey::new("shared");
            let bob = RoomParticipant {
                id: "bob".into(),
                kind: RoomParticipantKind::Human,
                display_name: "Bob".into(),
            };
            let mut store = SqliteRoomStore::open_in_memory().unwrap();
            store
                .provision_room_replica(&room, "Shared", "node-a", &[bob.clone()], Utc::now())
                .unwrap();
            let generation = store.begin_replica_import(&room).unwrap();
            if pending_close {
                store
                    .authority_begin_room_close(&room, Some("bob"))
                    .unwrap();
            } else {
                assert!(store.authority_begin_roster_revoke(&room, "bob").unwrap());
            }
            assert!(store.apply_replica_roster(&room, "node-a", &[bob]).is_err());
            assert!(!store.finish_replica_import(&room, generation).unwrap());
            assert!(store.replica_import_held(&room).unwrap());
            assert!(!store.authority_room_member(&room, "bob").unwrap());
        }
    }

    #[test]
    fn replica_receipts_and_rejections_cannot_commit_during_pending_authority_changes() {
        for pending_close in [false, true] {
            let room = RoomKey::new("shared");
            let now = Utc::now();
            let bob = RoomParticipant {
                id: "bob".into(),
                kind: RoomParticipantKind::Human,
                display_name: "Bob".into(),
            };
            let mut owner = SqliteRoomStore::open_in_memory().unwrap();
            owner.create(room.clone(), "Shared", None, now).unwrap();
            owner.add_participant(&room, bob.clone(), now).unwrap();
            owner
                .configure_room_replication(&room, "node-a", true)
                .unwrap();
            let mut replica = SqliteRoomStore::open_in_memory().unwrap();
            replica
                .provision_room_replica(&room, "Shared", "node-a", &[bob], now)
                .unwrap();
            replica
                .enqueue_replica_message(&room, "node-b", "bob", 2, "message", "hello")
                .unwrap();
            let pending = replica.pending_replica_messages(&room).unwrap().remove(0);
            let work = ReplicationWorkPending {
                event_id: "work".into(),
                source_node: "node-b".into(),
                author_id: "bob".into(),
                user_id: 2,
                body: "fix".into(),
                job_id: "job".into(),
                repo: "org/repo".into(),
                harness: "ocean".into(),
            };
            replica.enqueue_replica_work(&room, &work).unwrap();
            let message = owner
                .submit_replicated_human_message(&room, "node-b", "bob", 2, "message", "hello", now)
                .unwrap();
            let (work_message, job) = owner
                .submit_factory_message(
                    &room, "node-b", "bob", 2, "work", "fix", "job", "org/repo", "ocean", now,
                )
                .unwrap();
            for row in owner.transcript(&room, None).unwrap() {
                replica
                    .ingest_replicated_room_message(&room, "node-a", &row)
                    .unwrap();
            }
            if pending_close {
                replica
                    .authority_begin_room_close(&room, Some("bob"))
                    .unwrap();
            } else {
                assert!(replica.authority_begin_roster_revoke(&room, "bob").unwrap());
            }
            assert!(replica
                .confirm_replica_message(&room, &pending, message.seq)
                .is_err());
            assert!(replica
                .confirm_replica_work(&room, &work, work_message.seq, &job)
                .is_err());
            assert!(replica
                .reject_replica_message(
                    &room,
                    &ReplicationMessageRejection {
                        item: pending,
                        reason: "cancelled_by_submitter".into()
                    }
                )
                .is_err());
            assert!(replica
                .reject_replica_work(
                    &room,
                    &ReplicationRejection {
                        item: work,
                        reason: "policy_denied".into()
                    }
                )
                .is_err());
            assert!(replica.replica_has_pending(&room).unwrap());
        }
    }

    #[test]
    fn ordering_revocation_between_response_and_import_blocks_every_commit() {
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut owner = SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner.add_participant(&room, bob.clone(), now).unwrap();
        owner
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let mut replica = SqliteRoomStore::open_in_memory().unwrap();
        let ordering = replica
            .authority_enroll([1; 32], "nodekey:owner", 1, "alice")
            .unwrap();
        replica
            .provision_room_replica_bound(
                &room,
                "Shared",
                "nodekey:owner",
                &[bob.clone()],
                now,
                &ordering,
            )
            .unwrap();
        let generation = replica
            .begin_replica_import_bound(&room, &ordering)
            .unwrap();
        replica
            .enqueue_replica_message(&room, "node-b", "bob", 2, "message", "hello")
            .unwrap();
        let pending = replica.pending_replica_messages(&room).unwrap().remove(0);
        let work = ReplicationWorkPending {
            event_id: "work".into(),
            source_node: "node-b".into(),
            author_id: "bob".into(),
            user_id: 2,
            body: "fix".into(),
            job_id: "job".into(),
            repo: "org/repo".into(),
            harness: "ocean".into(),
        };
        replica.enqueue_replica_work(&room, &work).unwrap();
        let message = owner
            .submit_replicated_human_message(&room, "node-b", "bob", 2, "message", "hello", now)
            .unwrap();
        let (work_message, job) = owner
            .submit_factory_message(
                &room, "node-b", "bob", 2, "work", "fix", "job", "org/repo", "ocean", now,
            )
            .unwrap();
        for row in owner.transcript(&room, None).unwrap() {
            replica
                .ingest_replicated_room_message_bound(&room, "nodekey:owner", &row, &ordering)
                .unwrap();
        }
        // Model a verified network response, followed by a revoke before the
        // response is committed to any replica transaction.
        assert!(replica.authority_revoke(&[1; 32]).unwrap());
        assert!(replica
            .apply_replica_roster_bound(&room, "nodekey:owner", &[bob.clone()], &ordering)
            .is_err());
        assert!(replica
            .ingest_replicated_room_message_bound(&room, "nodekey:owner", &message, &ordering)
            .is_err());
        assert!(replica
            .confirm_replica_message_bound(&room, &pending, message.seq, &ordering)
            .is_err());
        assert!(replica
            .confirm_replica_work_bound(&room, &work, work_message.seq, &job, &ordering)
            .is_err());
        assert!(replica
            .reject_replica_message_bound(
                &room,
                &ReplicationMessageRejection {
                    item: pending,
                    reason: "cancelled_by_submitter".into()
                },
                &ordering
            )
            .is_err());
        assert!(replica
            .reject_replica_work_bound(
                &room,
                &ReplicationRejection {
                    item: work,
                    reason: "policy_denied".into()
                },
                &ordering
            )
            .is_err());
        assert!(replica
            .finish_replica_import_bound(&room, generation, &ordering)
            .is_err());
        assert!(replica.replica_import_held(&room).unwrap());
        assert!(replica.replica_has_pending(&room).unwrap());
        assert!(replica
            .provision_room_replica_bound(
                &RoomKey::new("other"),
                "Other",
                "nodekey:owner",
                &[bob],
                now,
                &ordering
            )
            .is_err());
    }

    #[test]
    fn ordering_live_authority_serializes_pending_revocation() {
        use std::sync::mpsc;
        for certificate_revoke in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("ordering.db");
            let room = RoomKey::new("shared");
            let mut store = SqliteRoomStore::open(&path).unwrap();
            store
                .create(room.clone(), "Shared", None, Utc::now())
                .unwrap();
            store
                .add_participant(
                    &room,
                    RoomParticipant {
                        id: "bob".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Bob".into(),
                    },
                    Utc::now(),
                )
                .unwrap();
            let enrollment = store
                .authority_enroll([2; 32], "nodekey:b", 2, "bob")
                .unwrap();
            assert!(!store.ordering_live_authority(&room, &enrollment).unwrap());
            store
                .configure_room_replication(&room, "nodekey:owner", true)
                .unwrap();
            assert!(store.ordering_live_authority(&room, &enrollment).unwrap());

            let mut other = SqliteRoomStore::open(&path).unwrap();
            let tx = other
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            if certificate_revoke {
                tx.execute(
                    "INSERT INTO room_authority_pending_revocation(certificate_sha256) VALUES(?1)",
                    [&[2u8; 32][..]],
                )
                .unwrap();
            } else {
                tx.execute("INSERT INTO room_roster_pending_revocation(room_id,member_id) VALUES(?1,'bob')", [room.as_str()]).unwrap();
            }
            let (started_tx, started_rx) = mpsc::channel();
            let (result_tx, result_rx) = mpsc::channel();
            let room2 = room.clone();
            let task = std::thread::spawn(move || {
                started_tx.send(()).unwrap();
                result_tx
                    .send(store.ordering_live_authority(&room2, &enrollment))
                    .unwrap();
            });
            started_rx.recv().unwrap();
            assert!(result_rx
                .recv_timeout(std::time::Duration::from_millis(50))
                .is_err());
            tx.commit().unwrap();
            assert!(!result_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .unwrap());
            task.join().unwrap();
        }
    }

    #[test]
    fn replica_live_authority_requires_both_current_bindings_and_clear_hold() {
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let ordering = store
            .authority_enroll([1; 32], "nodekey:owner", 1, "alice")
            .unwrap();
        let local = store
            .authority_enroll([2; 32], "nodekey:b", 2, "bob")
            .unwrap();
        store
            .provision_room_replica_bound(&room, "Shared", "nodekey:owner", &[bob], now, &ordering)
            .unwrap();
        assert!(!store
            .replica_live_authority(&room, &ordering, &local)
            .unwrap());
        let generation = store.begin_replica_import_bound(&room, &ordering).unwrap();
        assert!(store
            .finish_replica_import_bound(&room, generation, &ordering)
            .unwrap());
        assert!(store
            .replica_live_authority(&room, &ordering, &local)
            .unwrap());
        store.authority_begin_roster_revoke(&room, "bob").unwrap();
        assert!(!store
            .replica_live_authority(&room, &ordering, &local)
            .unwrap());
    }

    #[test]
    fn no_op_revalidation_detects_concurrent_hold_queue_and_revocation() {
        let room = RoomKey::new("shared");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        store
            .provision_room_replica(&room, "Shared", "nodekey:owner", &[bob.clone()], Utc::now())
            .unwrap();
        let ordering = store
            .authority_enroll([1; 32], "nodekey:owner", 1, "alice")
            .unwrap();
        let generation = store.begin_replica_import(&room).unwrap();
        assert!(store.finish_replica_import(&room, generation).unwrap());
        assert!(store
            .replica_noop_matches(&room, "nodekey:owner", None, &[bob.clone()], &ordering)
            .unwrap());
        let racing = store.begin_replica_import(&room).unwrap();
        assert!(!store
            .replica_noop_matches(&room, "nodekey:owner", None, &[bob.clone()], &ordering)
            .unwrap());
        assert!(store.finish_replica_import(&room, racing).unwrap());
        store
            .enqueue_replica_message(&room, "node-b", "bob", 2, "event", "hello")
            .unwrap();
        assert!(!store
            .replica_noop_matches(&room, "nodekey:owner", None, &[bob.clone()], &ordering)
            .unwrap());
        store
            .conn
            .execute(
                "DELETE FROM room_replication_outbox WHERE room_id=?1",
                [room.as_str()],
            )
            .unwrap();
        assert!(store.authority_revoke(&[1; 32]).unwrap());
        assert!(!store
            .replica_noop_matches(&room, "nodekey:owner", None, &[bob.clone()], &ordering)
            .unwrap());
        store
            .authority_enroll([9; 32], "nodekey:owner", 1, "alice")
            .unwrap();
        assert!(!store
            .replica_noop_matches(&room, "nodekey:owner", None, &[bob.clone()], &ordering)
            .unwrap());
        let current = store
            .authority_lookup_node("nodekey:owner")
            .unwrap()
            .unwrap();
        assert!(store.authority_begin_roster_revoke(&room, "bob").unwrap());
        assert!(!store
            .replica_noop_matches(&room, "nodekey:owner", None, &[bob], &current)
            .unwrap());
    }

    #[test]
    fn no_op_revalidation_waits_for_concurrent_revocation_commit() {
        use std::sync::mpsc;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("replica.db");
        let room = RoomKey::new("shared");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut store = SqliteRoomStore::open(&path).unwrap();
        store
            .provision_room_replica(&room, "Shared", "nodekey:owner", &[bob.clone()], Utc::now())
            .unwrap();
        let ordering = store
            .authority_enroll([1; 32], "nodekey:owner", 1, "alice")
            .unwrap();
        let mut other = SqliteRoomStore::open(&path).unwrap();
        let generation = store.begin_replica_import(&room).unwrap();
        assert!(store.finish_replica_import(&room, generation).unwrap());
        let tx = other
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        tx.execute(
            "INSERT INTO room_authority_pending_revocation(certificate_sha256) VALUES(?1)",
            [&[1u8; 32][..]],
        )
        .unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let room2 = room.clone();
        let task = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            result_tx
                .send(store.replica_noop_matches(&room2, "nodekey:owner", None, &[bob], &ordering))
                .unwrap();
        });
        started_rx.recv().unwrap();
        assert!(result_rx
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_err());
        tx.commit().unwrap();
        assert!(!result_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap());
        task.join().unwrap();
    }

    #[test]
    fn replica_client_intake_fails_closed_on_holds_and_pending_denials() {
        let room = RoomKey::new("shared");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        store
            .provision_room_replica(&room, "Shared", "node-a", &[bob], Utc::now())
            .unwrap();
        let id = "a".repeat(64);
        assert!(store
            .enqueue_replica_client_message(&room, "node-b", "bob", 2, &id, "hello")
            .is_err());
        let generation = store.begin_replica_import(&room).unwrap();
        assert!(store.finish_replica_import(&room, generation).unwrap());
        assert!(store
            .enqueue_replica_client_message(&room, "node-b", "bob", 2, &"A".repeat(64), "hello")
            .is_err());
        store
            .enqueue_replica_client_message(&room, "node-b", "bob", 2, &id, "hello")
            .unwrap();
        store
            .enqueue_replica_client_message(&room, "node-b", "bob", 2, &id, "hello")
            .unwrap();
        assert!(store
            .enqueue_replica_client_message(&room, "node-b", "bob", 2, &id, "changed")
            .is_err());
        let generation = store.begin_replica_import(&room).unwrap();
        assert!(store
            .enqueue_replica_client_message(&room, "node-b", "bob", 2, &id, "hello")
            .is_err());
        assert!(store.finish_replica_import(&room, generation).unwrap());
        assert!(store.authority_begin_roster_revoke(&room, "bob").unwrap());
        assert!(store
            .enqueue_replica_client_message(&room, "node-b", "bob", 2, &id, "hello")
            .is_err());
        assert_eq!(store.pending_replica_messages(&room).unwrap().len(), 1);
    }

    #[test]
    fn bound_client_intent_rechecks_both_enrollments_and_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replica.db");
        let room = RoomKey::new("shared");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut store = SqliteRoomStore::open(&path).unwrap();
        store
            .provision_room_replica(&room, "Shared", "nodekey:ordering", &[bob], Utc::now())
            .unwrap();
        let local = store
            .authority_enroll([1; 32], "nodekey:replica", 2, "bob")
            .unwrap();
        let ordering = store
            .authority_enroll([2; 32], "nodekey:ordering", 1, "alice")
            .unwrap();
        let generation = store.begin_replica_import(&room).unwrap();
        assert!(store.finish_replica_import(&room, generation).unwrap());
        let id = "a".repeat(64);
        store
            .enqueue_replica_client_message_bound(&room, &local, &ordering, &id, "hello")
            .unwrap();
        store
            .enqueue_replica_client_message_bound(&room, &local, &ordering, &id, "hello")
            .unwrap();
        assert!(store
            .enqueue_replica_client_message_bound(&room, &local, &ordering, &id, "changed")
            .is_err());
        assert!(store
            .authority_begin_revoke(&ordering.certificate_sha256)
            .unwrap());
        assert!(store
            .enqueue_replica_client_message_bound(
                &room,
                &local,
                &ordering,
                &"b".repeat(64),
                "hello"
            )
            .is_err());
        drop(store);
        let mut store = SqliteRoomStore::open(&path).unwrap();
        assert!(store
            .enqueue_replica_client_message_bound(
                &room,
                &local,
                &ordering,
                &"c".repeat(64),
                "hello"
            )
            .is_err());
        assert_eq!(store.pending_replica_messages(&room).unwrap().len(), 1);
    }

    #[test]
    fn explicit_message_cancel_never_replaces_acceptance_and_survives_restart() {
        let temp = tempfile::tempdir().unwrap();
        let owner_path = temp.path().join("owner.db");
        let replica_path = temp.path().join("replica.db");
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut owner = SqliteRoomStore::open(&owner_path).unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner.add_participant(&room, bob.clone(), now).unwrap();
        owner
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let enrollment = owner
            .authority_enroll([2; 32], "nodekey:b", 2, "bob")
            .unwrap();
        let accepted = ReplicationPending {
            event_id: "accepted".into(),
            source_node: "nodekey:b".into(),
            author_id: "bob".into(),
            user_id: 2,
            body: "hello".into(),
        };
        let original = owner
            .submit_replicated_human_message_bound(
                &room,
                &accepted.source_node,
                &accepted.author_id,
                accepted.user_id,
                &accepted.event_id,
                &accepted.body,
                now,
                &enrollment,
            )
            .unwrap();
        assert_eq!(
            owner
                .cancel_ordering_message_bound(&room, &accepted, &enrollment)
                .unwrap(),
            OrderingRejection::AlreadyAccepted
        );
        let mut cancelled = accepted.clone();
        cancelled.event_id = "cancelled".into();
        assert_eq!(
            owner
                .cancel_ordering_message_bound(&room, &cancelled, &enrollment)
                .unwrap(),
            OrderingRejection::Rejected
        );
        assert!(owner
            .submit_replicated_human_message_bound(
                &room,
                &cancelled.source_node,
                &cancelled.author_id,
                cancelled.user_id,
                &cancelled.event_id,
                &cancelled.body,
                now,
                &enrollment
            )
            .is_err());
        drop(owner);
        let mut owner = SqliteRoomStore::open(&owner_path).unwrap();
        assert_eq!(
            owner
                .submit_replicated_human_message_bound(
                    &room,
                    &accepted.source_node,
                    &accepted.author_id,
                    accepted.user_id,
                    &accepted.event_id,
                    &accepted.body,
                    now,
                    &enrollment
                )
                .unwrap(),
            original
        );
        assert_eq!(
            owner
                .cancel_ordering_message_bound(&room, &cancelled, &enrollment)
                .unwrap(),
            OrderingRejection::Rejected
        );
        let mut changed = cancelled.clone();
        changed.body = "different".into();
        assert!(owner
            .cancel_ordering_message_bound(&room, &changed, &enrollment)
            .is_err());
        owner.conn.execute("DELETE FROM room_replication_principals WHERE room_id=?1 AND event_id=?2 AND scope='ordering'",params![room.as_str(),cancelled.event_id]).unwrap();
        assert!(owner
            .cancel_ordering_message_bound(&room, &cancelled, &enrollment)
            .is_err());
        let mut replica = SqliteRoomStore::open(&replica_path).unwrap();
        replica
            .provision_room_replica(&room, "Shared", "nodekey:owner", &[bob], now)
            .unwrap();
        replica
            .enqueue_replica_message(
                &room,
                &cancelled.source_node,
                &cancelled.author_id,
                cancelled.user_id,
                &cancelled.event_id,
                &cancelled.body,
            )
            .unwrap();
        let rejection = ReplicationMessageRejection {
            item: cancelled.clone(),
            reason: "cancelled_by_submitter".into(),
        };
        assert!(replica.reject_replica_message(&room, &rejection).unwrap());
        drop(replica);
        let mut replica = SqliteRoomStore::open(&replica_path).unwrap();
        replica
            .enqueue_replica_message(
                &room,
                &cancelled.source_node,
                &cancelled.author_id,
                cancelled.user_id,
                &cancelled.event_id,
                &cancelled.body,
            )
            .unwrap();
        assert!(replica.pending_replica_messages(&room).unwrap().is_empty());
        assert!(replica
            .enqueue_replica_message(
                &room,
                &changed.source_node,
                &changed.author_id,
                changed.user_id,
                &changed.event_id,
                &changed.body
            )
            .is_err());
    }

    #[test]
    fn concurrent_message_cancel_and_submit_have_one_authoritative_outcome() {
        use std::sync::{Arc, Barrier};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("owner.db");
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let mut store = SqliteRoomStore::open(&path).unwrap();
        store.create(room.clone(), "Shared", None, now).unwrap();
        store
            .add_participant(
                &room,
                RoomParticipant {
                    id: "bob".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Bob".into(),
                },
                now,
            )
            .unwrap();
        store
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let enrollment = store
            .authority_enroll([2; 32], "nodekey:b", 2, "bob")
            .unwrap();
        drop(store);
        let barrier = Arc::new(Barrier::new(2));
        let path2 = path.clone();
        let room2 = room.clone();
        let enrollment2 = enrollment.clone();
        let barrier2 = barrier.clone();
        let submit = std::thread::spawn(move || {
            let mut s = SqliteRoomStore::open(path2).unwrap();
            barrier2.wait();
            s.submit_replicated_human_message_bound(
                &room2,
                "nodekey:b",
                "bob",
                2,
                "event",
                "hello",
                now,
                &enrollment2,
            )
            .is_ok()
        });
        let mut store = SqliteRoomStore::open(path).unwrap();
        let item = ReplicationPending {
            event_id: "event".into(),
            source_node: "nodekey:b".into(),
            author_id: "bob".into(),
            user_id: 2,
            body: "hello".into(),
        };
        barrier.wait();
        let outcome = store
            .cancel_ordering_message_bound(&room, &item, &enrollment)
            .unwrap();
        assert_eq!(
            submit.join().unwrap(),
            outcome == OrderingRejection::AlreadyAccepted
        );
    }

    #[test]
    fn rejected_work_is_durable_and_cannot_replace_a_lost_acceptance() {
        let temp = tempfile::tempdir().unwrap();
        let owner_path = temp.path().join("owner.db");
        let replica_path = temp.path().join("replica.db");
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut owner = SqliteRoomStore::open(&owner_path).unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner.add_participant(&room, bob.clone(), now).unwrap();
        owner
            .configure_room_replication(&room, "node-a", true)
            .unwrap();
        let item = ReplicationWorkPending {
            event_id: "event".into(),
            source_node: "node-b".into(),
            author_id: "bob".into(),
            user_id: 2,
            body: "work".into(),
            job_id: "job".into(),
            repo: "org/repo".into(),
            harness: "ocean".into(),
        };
        let (message, job) = owner
            .submit_factory_message(
                &room, "node-b", "bob", 2, "event", "work", "job", "org/repo", "ocean", now,
            )
            .unwrap();
        assert_eq!(
            owner.reject_ordering_work(&room, &item).unwrap(),
            OrderingRejection::AlreadyAccepted
        );
        drop(owner);
        let mut owner = SqliteRoomStore::open(&owner_path).unwrap();
        assert_eq!(
            owner
                .submit_factory_message(
                    &room, "node-b", "bob", 2, "event", "work", "job", "org/repo", "ocean", now
                )
                .unwrap(),
            (message, job)
        );
        let mut rejected = item.clone();
        rejected.event_id = "rejected".into();
        rejected.job_id = "other-job".into();
        assert_eq!(
            owner.reject_ordering_work(&room, &rejected).unwrap(),
            OrderingRejection::Rejected
        );
        drop(owner);
        let mut owner = SqliteRoomStore::open(&owner_path).unwrap();
        assert_eq!(
            owner.reject_ordering_work(&room, &rejected).unwrap(),
            OrderingRejection::Rejected
        );
        assert!(owner
            .submit_factory_message(
                &room,
                "node-b",
                "bob",
                2,
                "rejected",
                "work",
                "other-job",
                "org/repo",
                "ocean",
                now
            )
            .is_err());
        let mut changed = rejected.clone();
        changed.body = "changed".into();
        assert!(owner.reject_ordering_work(&room, &changed).is_err());
        let mut replica = SqliteRoomStore::open(&replica_path).unwrap();
        replica
            .provision_room_replica(&room, "Shared", "node-a", &[bob], now)
            .unwrap();
        replica.enqueue_replica_work(&room, &rejected).unwrap();
        replica
            .enqueue_replica_message(&room, "node-b", "bob", 2, "next", "next")
            .unwrap();
        let bad = ReplicationRejection {
            item: changed,
            reason: "policy_denied".into(),
        };
        assert!(!replica.reject_replica_work(&room, &bad).unwrap());
        assert_eq!(
            replica
                .pending_replica_ordered(&room, "node-b", "bob", 2)
                .unwrap()
                .len(),
            2
        );
        let good = ReplicationRejection {
            item: rejected.clone(),
            reason: "policy_denied".into(),
        };
        assert!(replica.reject_replica_work(&room, &good).unwrap());
        drop(replica);
        let mut replica = SqliteRoomStore::open(&replica_path).unwrap();
        replica.enqueue_replica_work(&room, &rejected).unwrap();
        assert!(matches!(
            &replica
                .pending_replica_ordered(&room, "node-b", "bob", 2)
                .unwrap()[..],
            [ReplicationQueueItem::Message(_)]
        ));
    }

    #[test]
    fn replica_receipts_survive_restart_and_enforce_exact_retry() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("replica.db");
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut owner = SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner.add_participant(&room, bob.clone(), now).unwrap();
        owner
            .configure_room_replication(&room, "node-a", true)
            .unwrap();
        let mut replica = SqliteRoomStore::open(&path).unwrap();
        replica
            .provision_room_replica(&room, "Shared", "node-a", &[bob], now)
            .unwrap();
        let item = ReplicationWorkPending {
            event_id: "work".into(),
            source_node: "node-b".into(),
            author_id: "bob".into(),
            user_id: 2,
            body: "fix".into(),
            job_id: "job".into(),
            repo: "org/repo".into(),
            harness: "ocean".into(),
        };
        replica.enqueue_replica_work(&room, &item).unwrap();
        let (message, job) = owner
            .submit_factory_message(
                &room, "node-b", "bob", 2, "work", "fix", "job", "org/repo", "ocean", now,
            )
            .unwrap();
        for row in owner.transcript(&room, None).unwrap() {
            replica
                .ingest_replicated_room_message(&room, "node-a", &row)
                .unwrap();
        }
        assert!(replica
            .confirm_replica_work(&room, &item, message.seq, &job)
            .unwrap());
        drop(replica);
        let mut replica = SqliteRoomStore::open(&path).unwrap();
        replica.enqueue_replica_work(&room, &item).unwrap();
        assert_eq!(
            replica
                .replica_receipt(&room, "work", "node-b", "bob", 2)
                .unwrap(),
            Some((message, Some(job)))
        );
        assert!(replica
            .replica_receipt(&room, "work", "node-b", "bob", 3)
            .unwrap()
            .is_none());
        let mut changed = item;
        changed.body = "other".into();
        assert!(replica.enqueue_replica_work(&room, &changed).is_err());
    }

    #[test]
    fn replica_batch_fences_hidden_and_beyond_page_rebindings() {
        for work in [false, true] {
            let room = RoomKey::new("shared");
            let roster: Vec<_> = ["bob", "alice"]
                .into_iter()
                .map(|id| RoomParticipant {
                    id: id.into(),
                    kind: RoomParticipantKind::Human,
                    display_name: id.into(),
                })
                .collect();
            let mut s = SqliteRoomStore::open_in_memory().unwrap();
            s.provision_room_replica(&room, "Shared", "node-a", &roster, Utc::now())
                .unwrap();
            for i in 0..129 {
                let author = if i == 128 { "alice" } else { "bob" };
                let event = format!("event-{i}");
                if work {
                    s.enqueue_replica_work(
                        &room,
                        &ReplicationWorkPending {
                            event_id: event,
                            source_node: "node-b".into(),
                            author_id: author.into(),
                            user_id: 2,
                            body: "work".into(),
                            job_id: format!("job-{i}"),
                            repo: "owner/repo".into(),
                            harness: "ocean".into(),
                        },
                    )
                    .unwrap();
                } else {
                    s.enqueue_replica_message(&room, "node-b", author, 2, &event, "work")
                        .unwrap();
                }
            }
            // Alice's conflicting row is beyond the 128-item delivery page.
            assert!(s.pending_replica_batch(&room, "node-b", "bob", 2).is_err());
            let table = if work {
                "room_replication_work_outbox"
            } else {
                "room_replication_outbox"
            };
            s.conn
                .execute(
                    &format!("DELETE FROM {table} WHERE room_id=?1 AND author_id='alice'"),
                    [room.as_str()],
                )
                .unwrap();
            s.apply_replica_roster(&room, "node-a", &[roster[1].clone()])
                .unwrap();
            // The cached roster hides Bob's queue, but it cannot hide a node
            // or member mismatch. The matching binding remains held, not sent.
            assert!(s
                .pending_replica_batch(&room, "node-b", "alice", 2)
                .is_err());
            assert!(s
                .pending_replica_batch(&room, "node-other", "bob", 2)
                .is_err());
            let (w, m) = s.pending_replica_batch(&room, "node-b", "bob", 2).unwrap();
            assert!(w.is_empty() && m.is_empty());
            s.apply_replica_roster(&room, "node-a", &roster).unwrap();
            let (w, m) = s.pending_replica_batch(&room, "node-b", "bob", 2).unwrap();
            assert_eq!(w.len() + m.len(), 128);
            assert!(s.pending_replica_batch(&room, "node-b", "bob", 3).is_err());
            s.conn.execute("DELETE FROM room_replication_principals WHERE room_id=?1 AND event_id='event-0' AND scope='replica'",[room.as_str()]).unwrap();
            assert!(s.pending_replica_batch(&room, "node-b", "bob", 2).is_err());
        }
    }

    #[test]
    fn replica_work_outbox_reopens_and_rejects_replay_or_message_type_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replica.db");
        let room = RoomKey::new("shared");
        let roster = [RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        }];
        let item = ReplicationWorkPending {
            event_id: "event".into(),
            source_node: "node-b".into(),
            author_id: "bob".into(),
            user_id: 2,
            body: "fix it".into(),
            job_id: "job".into(),
            repo: "owner/repo".into(),
            harness: "ocean".into(),
        };
        let mut store = SqliteRoomStore::open(&path).unwrap();
        store
            .provision_room_replica(&room, "Shared", "node-a", &roster, Utc::now())
            .unwrap();
        store.enqueue_replica_work(&room, &item).unwrap();
        store.enqueue_replica_work(&room, &item).unwrap();
        let mut conflict = item.clone();
        conflict.repo = "owner/other".into();
        assert!(store.enqueue_replica_work(&room, &conflict).is_err());
        assert!(store
            .enqueue_replica_message(&room, "node-b", "bob", 2, "event", "fix it")
            .is_err());
        let receipt = FactoryJob {
            id: item.job_id.clone(),
            room_id: room.as_str().into(),
            message_seq: 1,
            requested_by: item.author_id.clone(),
            prompt: item.body.clone(),
            repo: item.repo.clone(),
            harness: item.harness.clone(),
            state: "queued".into(),
            assigned_node: None,
            result: None,
            merge: None,
        };
        assert!(store
            .confirm_replica_work(&room, &item, 1, &receipt)
            .is_err());
        drop(store);
        let mut store = SqliteRoomStore::open(&path).unwrap();
        assert_eq!(store.pending_replica_work(&room).unwrap(), vec![item]);
        store
            .enqueue_replica_message(&room, "node-b", "bob", 2, "other", "hi")
            .unwrap();
        let ordered = store
            .pending_replica_ordered(&room, "node-b", "bob", 2)
            .unwrap();
        assert!(matches!(
            &ordered[..],
            [
                ReplicationQueueItem::Work(_),
                ReplicationQueueItem::Message(_)
            ]
        ));
        // Pre-upgrade mixed rows without cross-type order remain held.
        store
            .conn
            .execute(
                "DELETE FROM room_replication_queue_order WHERE room_id=?1",
                [room.as_str()],
            )
            .unwrap();
        drop(store);
        let mut store = SqliteRoomStore::open(&path).unwrap();
        assert!(store
            .pending_replica_ordered(&room, "node-b", "bob", 2)
            .is_err());
        let mut conflict = conflict;
        conflict.event_id = "other".into();
        assert!(store.enqueue_replica_work(&room, &conflict).is_err());
    }

    #[test]
    fn submissions_are_roster_checked_idempotent_and_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let mut store = SqliteRoomStore::open(&path).unwrap();
        store.create(room.clone(), "Shared", None, now).unwrap();
        store
            .add_participant(
                &room,
                RoomParticipant {
                    id: "alice".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Alice".into(),
                },
                now,
            )
            .unwrap();
        store
            .configure_room_replication(&room, "node-owner", true)
            .unwrap();
        assert!(store
            .submit_replicated_human_message(&room, "node-b", "mallory", 2, "e1", "hello", now)
            .is_err());
        let first = store
            .submit_replicated_human_message(&room, "node-b", "alice", 2, "e1", "hello", now)
            .unwrap();
        drop(store);
        let mut store = SqliteRoomStore::open(&path).unwrap();
        let replay = store
            .submit_replicated_human_message(&room, "node-b", "alice", 2, "e1", "hello", Utc::now())
            .unwrap();
        assert_eq!(first, replay);
        assert!(store
            .submit_replicated_human_message(&room, "node-b", "alice", 2, "e1", "different", now)
            .is_err());
        assert!(store
            .submit_replicated_human_message(&room, "node-other", "alice", 2, "e1", "hello", now)
            .is_err());
        let next = store
            .submit_replicated_human_message(&room, "node-b", "alice", 2, "e2", "second", now)
            .unwrap();
        assert_eq!(next.seq, first.seq + 1);
        assert!(store
            .configure_room_replication(&room, "another-node", true)
            .is_err());
    }

    #[test]
    fn original_submission_type_cannot_be_inferred_from_later_job_or_legacy_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("owner.db");
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let mut s = SqliteRoomStore::open(&path).unwrap();
        s.create(room.clone(), "Shared", None, now).unwrap();
        s.add_participant(
            &room,
            RoomParticipant {
                id: "bob".into(),
                kind: RoomParticipantKind::Human,
                display_name: "Bob".into(),
            },
            now,
        )
        .unwrap();
        s.configure_room_replication(&room, "node-a", true).unwrap();
        let msg = s
            .submit_replicated_human_message(&room, "node-b", "bob", 2, "event", "fix it", now)
            .unwrap();
        s.create_factory_job(&crate::NewFactoryJob {
            id: "job".into(),
            room_id: "shared".into(),
            message_seq: msg.seq as i64,
            repo: "owner/repo".into(),
            harness: "ocean".into(),
        })
        .unwrap();
        assert!(s
            .submit_replicated_human_message(&room, "node-b", "bob", 2, "event", "fix it", now)
            .is_ok());
        assert!(s
            .submit_replicated_human_message(&room, "node-b", "bob", 3, "event", "fix it", now)
            .is_err());
        assert!(s
            .submit_factory_message(
                &room,
                "node-b",
                "bob",
                2,
                "event",
                "fix it",
                "job",
                "owner/repo",
                "ocean",
                now
            )
            .is_err());
        s.conn.execute("DELETE FROM room_replication_principals WHERE room_id='shared' AND event_id='event' AND scope='ordering'",[]).unwrap();
        assert!(s
            .submit_replicated_human_message(&room, "node-b", "bob", 2, "event", "fix it", now)
            .is_err());
        s.conn.execute("DELETE FROM room_replication_submission_types WHERE room_id='shared' AND event_id='event'",[]).unwrap();
        drop(s);
        let mut s = SqliteRoomStore::open(&path).unwrap();
        assert!(s
            .submit_replicated_human_message(&room, "node-b", "bob", 2, "event", "fix it", now)
            .is_err());
        assert!(s
            .submit_factory_message(
                &room,
                "node-b",
                "bob",
                2,
                "event",
                "fix it",
                "job",
                "owner/repo",
                "ocean",
                now
            )
            .is_err());
    }

    #[test]
    fn snapshot_checks_current_membership_and_replica_roster_replaces_revoked_humans() {
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let mut owner = SqliteRoomStore::open_in_memory().unwrap();
        let mut replica = SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        let roster: Vec<_> = ["alice", "bob"]
            .into_iter()
            .map(|id| RoomParticipant {
                id: id.into(),
                kind: RoomParticipantKind::Human,
                display_name: id.into(),
            })
            .collect();
        for p in &roster {
            owner.add_participant(&room, p.clone(), now).unwrap();
        }
        owner
            .configure_room_replication(&room, "owner", true)
            .unwrap();
        replica
            .provision_room_replica(&room, "Shared", "owner", &roster, now)
            .unwrap();
        owner.remove_participant(&room, "bob", now).unwrap();
        assert!(owner
            .authorized_replication_snapshot(&room, "bob", None)
            .is_err());
        let (_, fresh, _) = owner
            .authorized_replication_snapshot(&room, "alice", None)
            .unwrap();
        assert!(replica
            .apply_replica_roster(&room, "wrong", &fresh)
            .is_err());
        replica
            .apply_replica_roster(&room, "owner", &fresh)
            .unwrap();
        assert_eq!(
            replica.room_participants(&room).unwrap(),
            vec![roster[0].clone()]
        );
        assert!(replica
            .enqueue_replica_message(&room, "node-b", "bob", 2, "event", "work")
            .is_err());
    }

    #[test]
    fn replica_rejects_gaps_conflicts_and_wrong_orderer() {
        let room = RoomKey::new("shared");
        let now = Utc::now();
        let mut owner = SqliteRoomStore::open_in_memory().unwrap();
        let mut replica = SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        let roster = [RoomParticipant {
            id: "alice".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Alice".into(),
        }];
        replica
            .provision_room_replica(&room, "Shared", "node-owner", &roster, now)
            .unwrap();
        replica
            .provision_room_replica(&room, "Shared", "node-owner", &roster, now)
            .unwrap();
        assert!(replica
            .provision_room_replica(&room, "Other", "node-owner", &roster, now)
            .is_err());
        owner
            .add_participant(
                &room,
                RoomParticipant {
                    id: "alice".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Alice".into(),
                },
                now,
            )
            .unwrap();
        owner
            .configure_room_replication(&room, "node-owner", true)
            .unwrap();
        replica
            .configure_room_replication(&room, "node-owner", false)
            .unwrap();
        assert!(replica
            .append_message(
                &room,
                "alice",
                RoomParticipantKind::Human,
                RoomMessageKind::Message,
                "must not fork",
                now
            )
            .is_err());
        assert!(replica
            .add_participant(
                &room,
                RoomParticipant {
                    id: "bob".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Bob".into()
                },
                now
            )
            .is_err());
        assert_eq!(replica.room_participants(&room).unwrap(), roster);

        let row = owner
            .submit_replicated_human_message(&room, "node-a", "alice", 2, "e1", "hello", now)
            .unwrap();
        let marker = owner.transcript(&room, None).unwrap().remove(0);
        assert!(replica
            .ingest_replicated_room_message(&room, "node-owner", &row)
            .is_err());
        assert!(replica
            .ingest_replicated_room_message(&room, "wrong", &marker)
            .is_err());
        assert!(replica
            .ingest_replicated_room_message(&room, "node-owner", &marker)
            .unwrap());
        assert!(!replica
            .ingest_replicated_room_message(&room, "node-owner", &marker)
            .unwrap());
        assert!(replica
            .ingest_replicated_room_message(&room, "node-owner", &row)
            .unwrap());
        let mut conflict = row.clone();
        conflict.body = "other".into();
        assert!(replica
            .ingest_replicated_room_message(&room, "node-owner", &conflict)
            .is_err());
        assert_eq!(
            replica.transcript(&room, None).unwrap(),
            owner.transcript(&room, None).unwrap()
        );
    }
}

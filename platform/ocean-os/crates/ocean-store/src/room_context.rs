//! What a room agent is told about its room besides the newest messages: the end
//! of a thread, and the summary of everything older.
//!
//! The summary is one artifact. `covers_seq` is the number of the newest message
//! it covers, so the next summary is written from this one and the messages after
//! it. The number moves in the transaction that writes the words.

use chrono::{DateTime, Utc};
use ocean_core::{RoomArtifact, RoomArtifactKind, RoomKey, RoomMessage, RoomMessageKind};
use rusqlite::{params, OptionalExtension, TransactionBehavior};

use super::{
    encode_message_kind, marker_prose, ArtifactChange, RawMessageRow, Result, RoomStoreError,
    SqliteRoomStore, MESSAGE_ROW_COLUMNS,
};

/// The one artifact that holds the summary of a room.
pub const ROOM_SUMMARY_ID: &str = "room-summary";
const ROOM_SUMMARY_TITLE: &str = "Room summary";

/// A summary to save.
#[derive(Debug, Clone, Copy)]
pub struct SummaryWrite<'a> {
    /// The version it was written from; None when there was no summary.
    pub previous: Option<u64>,
    /// The new words, or None when the old ones still hold.
    pub body: Option<&'a str>,
    /// The newest message that the words cover.
    pub covers_seq: u64,
    /// The member who asked for it, or None when Ocean writes it on its own.
    pub author: Option<&'a str>,
}

impl SqliteRoomStore {
    /// Adds what an older Ocean did not keep of an artifact. It reads and writes
    /// the rows as before.
    pub(super) fn add_artifact_columns(&mut self) -> Result<()> {
        // Serialize inspection and ALTER across concurrent store openers.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let columns = tx
            .prepare("PRAGMA table_info(room_artifacts)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (name, declaration) in [
            ("pinned", "INTEGER NOT NULL DEFAULT 0"),
            ("covers_seq", "INTEGER"),
        ] {
            if !columns.iter().any(|column| column == name) {
                tx.execute_batch(&format!(
                    "ALTER TABLE room_artifacts ADD COLUMN {name} {declaration};"
                ))?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The first message of a thread and its newest `limit` replies, oldest first.
    pub fn thread_tail(
        &self,
        key: &RoomKey,
        root_seq: u64,
        limit: usize,
    ) -> Result<Vec<RoomMessage>> {
        let Ok(root) = i64::try_from(root_seq) else {
            return Ok(Vec::new());
        };
        let mut rows = self.rows(
            "room_id = ?1 AND thread_parent_seq = ?2 ORDER BY seq DESC",
            key,
            root,
            limit,
        )?;
        rows.extend(Self::message_row_on(&self.conn, key, root)?);
        rows.reverse();
        Ok(rows)
    }

    /// What a summary is written from, oldest first: the oldest `limit` messages
    /// after the one that the last summary reaches, or the newest when there is none.
    /// Lines that Ocean wrote itself are left out, however many there are.
    pub fn messages_to_summarize(
        &self,
        key: &RoomKey,
        reach: Option<u64>,
        limit: usize,
    ) -> Result<Vec<RoomMessage>> {
        let after = reach
            .map_or(Ok(-1), i64::try_from)
            .map_err(|_| RoomStoreError::Encode("message number out of range".into()))?;
        let order = if reach.is_some() { "ASC" } else { "DESC" };
        let mut rows = self.rows(
            &format!(
                "room_id = ?1 AND seq > ?2 AND kind = '{}' ORDER BY seq {order}",
                encode_message_kind(RoomMessageKind::Message)
            ),
            key,
            after,
            limit,
        )?;
        if reach.is_none() {
            rows.reverse();
        }
        Ok(rows)
    }

    fn rows(&self, which: &str, key: &RoomKey, seq: i64, limit: usize) -> Result<Vec<RoomMessage>> {
        let limit = i64::try_from(limit)
            .map_err(|_| RoomStoreError::Encode("limit out of range".into()))?;
        self.conn
            .prepare(&format!(
                "SELECT {MESSAGE_ROW_COLUMNS} FROM messages WHERE {which} LIMIT ?3"
            ))?
            .query_map(params![key.as_str(), seq, limit], RawMessageRow::read)?
            .map(|row| row?.decode())
            .collect()
    }

    /// Whether `after` new messages wait for a summary that an agent will read. A
    /// summary that somebody set to done or dropped is left alone.
    pub fn summary_is_due(&self, key: &RoomKey, after: u32) -> Result<bool> {
        let read: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_agent_bindings b JOIN rooms r ON r.id = b.room_id
              WHERE b.room_id = ?1 AND b.status = 'active' AND b.context_policy = 'room_history'
                AND r.closed_at IS NULL)",
            params![key.as_str()],
            |row| row.get(0),
        )?;
        if !read {
            return Ok(false);
        }
        let summary: Option<(String, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT state, covers_seq FROM room_artifacts
                  WHERE room_id = ?1 AND artifact_id = ?2",
                params![key.as_str(), ROOM_SUMMARY_ID],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if summary.as_ref().is_some_and(|(state, _)| state != "open") {
            return Ok(false);
        }
        let covered = summary.and_then(|(_, covers)| covers).unwrap_or(-1);
        let new: u32 = self.conn.query_row(
            "SELECT COUNT(*) FROM (SELECT 1 FROM messages
              WHERE room_id = ?1 AND seq > ?2 AND kind = ?3 LIMIT ?4)",
            params![
                key.as_str(),
                covered,
                encode_message_kind(RoomMessageKind::Message),
                after
            ],
            |row| row.get(0),
        )?;
        Ok(new >= after)
    }

    /// Saves the words and how far they reach, both or neither. No line in the room
    /// when only the reach moves.
    pub fn write_room_summary(
        &mut self,
        key: &RoomKey,
        write: SummaryWrite<'_>,
        now: DateTime<Utc>,
    ) -> Result<(RoomArtifact, Option<RoomMessage>)> {
        let covers = i64::try_from(write.covers_seq)
            .map_err(|_| RoomStoreError::Encode("message number out of range".into()))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::room_is_open_on(&tx, key)? {
            return Err(RoomStoreError::UnknownRoom(key.clone()));
        }
        let who = match write.author {
            Some(author) => {
                Self::require_roster_author_on(&tx, key, author)?;
                marker_prose(author)
            }
            None => "Ocean".into(),
        };
        let author = write.author.unwrap_or("system");
        let message = match (write.previous, write.body) {
            (None, body) => Some(Self::create_artifact_on(
                &tx,
                key,
                ROOM_SUMMARY_ID,
                RoomArtifactKind::Note,
                ROOM_SUMMARY_TITLE,
                body.unwrap_or_default(),
                author,
                &who,
                now,
            )?),
            (Some(version), Some(body)) => Some(Self::amend_artifact_on(
                &tx,
                key,
                ROOM_SUMMARY_ID,
                version,
                ArtifactChange {
                    body: Some(body),
                    ..ArtifactChange::default()
                },
                author,
                &who,
                now,
            )?),
            (Some(_), None) => None,
        };
        if message.is_none() {
            // The old words hold only while nobody changed them.
            let actual: u64 = tx.query_row(
                "SELECT version FROM room_artifacts WHERE room_id = ?1 AND artifact_id = ?2",
                params![key.as_str(), ROOM_SUMMARY_ID],
                |row| row.get(0),
            )?;
            let expected = write.previous.unwrap_or_default();
            if actual != expected {
                return Err(RoomStoreError::ArtifactVersionConflict {
                    room: key.clone(),
                    artifact: ROOM_SUMMARY_ID.into(),
                    expected,
                    actual,
                });
            }
        }
        tx.execute(
            "UPDATE room_artifacts SET covers_seq = ?3
              WHERE room_id = ?1 AND artifact_id = ?2",
            params![key.as_str(), ROOM_SUMMARY_ID, covers],
        )?;
        tx.commit()?;
        let artifact = self.artifact(key, ROOM_SUMMARY_ID)?.ok_or_else(|| {
            RoomStoreError::UnknownArtifact {
                room: key.clone(),
                artifact: ROOM_SUMMARY_ID.into(),
            }
        })?;
        Ok((artifact, message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActivationPolicy, AuthorizeAgentInput, ContextPolicy, MemoryScope, RoomStore};
    use ocean_core::{RoomArtifactState, RoomParticipant, RoomParticipantKind};

    fn room() -> (SqliteRoomStore, RoomKey) {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let key = RoomKey::new("r");
        store.create(key.clone(), "R", None, Utc::now()).unwrap();
        let ann = RoomParticipant {
            id: "ann".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Ann".into(),
        };
        store.add_participant(&key, ann, Utc::now()).unwrap();
        (store, key)
    }

    fn say(store: &mut SqliteRoomStore, key: &RoomKey, body: &str) -> u64 {
        let (human, message) = (RoomParticipantKind::Human, RoomMessageKind::Message);
        store
            .append_message(key, "ann", human, message, body, Utc::now())
            .unwrap()
            .seq
    }

    fn approve(store: &mut SqliteRoomStore, key: &RoomKey, context_policy: ContextPolicy) {
        let decision = format!("decision-{context_policy:?}");
        store
            .authorize_room_agent(
                key,
                AuthorizeAgentInput {
                    agent_member_id: "helper".into(),
                    agent_package_id: "helper".into(),
                    agent_definition_digest: "digest".into(),
                    agent_definition_revision: None,
                    display_name: "Helper".into(),
                    owner_member_id: "ann".into(),
                    authorized_by: "operator".into(),
                    activation_policy: ActivationPolicy::Mention,
                    context_policy,
                    memory_scope: MemoryScope::None,
                    requested_capabilities: vec![],
                    room_capability_grants: vec![],
                    decision_id: decision.clone(),
                    request_digest: decision,
                },
                Utc::now(),
            )
            .unwrap();
    }

    fn summary<'a>(
        previous: Option<u64>,
        body: Option<&'a str>,
        covers_seq: u64,
    ) -> SummaryWrite<'a> {
        SummaryWrite {
            previous,
            body,
            covers_seq,
            author: None,
        }
    }

    #[test]
    fn a_summary_is_due_for_an_agent_that_reads_it_and_counts_from_the_last_one() {
        let (mut store, key) = room();
        let last = (0..3)
            .map(|i| say(&mut store, &key, &format!("m{i}")))
            .last();
        assert!(!store.summary_is_due(&key, 3).unwrap(), "no agent");
        approve(&mut store, &key, ContextPolicy::RoomRecent);
        assert!(!store.summary_is_due(&key, 3).unwrap(), "nobody reads it");
        approve(&mut store, &key, ContextPolicy::RoomHistory);
        assert!(store.summary_is_due(&key, 3).unwrap());
        assert!(!store.summary_is_due(&key, 4).unwrap());

        let (first, line) = store
            .write_room_summary(
                &key,
                summary(None, Some("words"), last.unwrap()),
                Utc::now(),
            )
            .unwrap();
        assert_eq!(line.unwrap().body, "Ocean created note 'Room summary'");
        assert_eq!((first.covers_seq, first.version), (last, 1));
        assert!(!store.summary_is_due(&key, 1).unwrap());

        let next = say(&mut store, &key, "m3");
        assert!(store.summary_is_due(&key, 1).unwrap());
        let (same, line) = store
            .write_room_summary(&key, summary(Some(1), None, next), Utc::now())
            .unwrap();
        assert!(
            line.is_none(),
            "nothing changed that the room should hear of"
        );
        assert_eq!(
            (same.body.as_str(), same.covers_seq, same.version),
            ("words", Some(next), 1)
        );

        say(&mut store, &key, "m4");
        let done = ArtifactChange {
            state: Some(RoomArtifactState::Done),
            ..Default::default()
        };
        store
            .amend_artifact(&key, ROOM_SUMMARY_ID, 1, done, "ann", Utc::now())
            .unwrap();
        assert!(!store.summary_is_due(&key, 1).unwrap());
    }

    #[test]
    fn a_summary_from_an_old_version_saves_nothing() {
        let (mut store, key) = room();
        let seq = say(&mut store, &key, "m");
        store
            .write_room_summary(&key, summary(None, Some("words"), seq), Utc::now())
            .unwrap();
        let mine = ArtifactChange {
            body: Some("my words"),
            ..Default::default()
        };
        store
            .amend_artifact(&key, ROOM_SUMMARY_ID, 1, mine, "ann", Utc::now())
            .unwrap();
        let next = say(&mut store, &key, "n");
        assert!(store
            .write_room_summary(&key, summary(Some(1), Some("late"), next), Utc::now())
            .is_err());
        assert!(store
            .write_room_summary(&key, summary(Some(1), None, next), Utc::now())
            .is_err());
        let kept = store.artifact(&key, ROOM_SUMMARY_ID).unwrap().unwrap();
        assert_eq!(
            (kept.body.as_str(), kept.covers_seq),
            ("my words", Some(seq))
        );
    }

    #[test]
    fn pinning_is_a_change_of_its_own_and_the_room_hears_of_it() {
        let (mut store, key) = room();
        store
            .create_artifact(
                &key,
                "n",
                RoomArtifactKind::Note,
                "House rules",
                "Be kind",
                "ann",
                Utc::now(),
            )
            .unwrap();
        for (version, pinned, line) in [
            (1, true, "ann pinned 'House rules' (v2)"),
            (2, false, "ann unpinned 'House rules' (v3)"),
        ] {
            let change = ArtifactChange {
                pinned: Some(pinned),
                ..Default::default()
            };
            let (note, message) = store
                .amend_artifact(&key, "n", version, change, "ann", Utc::now())
                .unwrap();
            assert_eq!((note.pinned, message.body.as_str()), (pinned, line));
            assert!(matches!(
                store.amend_artifact(&key, "n", version + 1, change, "ann", Utc::now()),
                Err(RoomStoreError::ArtifactUnchanged { .. })
            ));
        }
    }

    #[test]
    fn a_long_thread_gives_its_first_message_and_its_newest_replies() {
        let (mut store, key) = room();
        let root = say(&mut store, &key, "root");
        say(&mut store, &key, "elsewhere");
        for i in 0..5 {
            store
                .append_message_threaded(
                    &key,
                    "ann",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    &format!("r{i}"),
                    Utc::now(),
                    Some(root),
                    None,
                )
                .unwrap();
        }
        let bodies = |limit| -> Vec<String> {
            let rows = store.thread_tail(&key, root, limit).unwrap();
            rows.into_iter().map(|row| row.body).collect()
        };
        assert_eq!(bodies(2), ["root", "r3", "r4"]);
        assert_eq!(bodies(9).len(), 6);
    }

    /// A database of an Ocean from before this one opens, and that Ocean's own
    /// statement still inserts a row.
    #[test]
    fn the_new_columns_are_added_to_an_old_table() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("rooms.db");
        drop(SqliteRoomStore::open(&path).unwrap());
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "ALTER TABLE room_artifacts DROP COLUMN pinned;
             ALTER TABLE room_artifacts DROP COLUMN covers_seq;",
        )
        .unwrap();
        let mut store = SqliteRoomStore::open(&path).unwrap();
        let key = RoomKey::new("r");
        store.create(key.clone(), "R", None, Utc::now()).unwrap();
        conn.execute(
            "INSERT INTO room_artifacts
                (room_id, artifact_id, kind, title, body, state,
                 created_by, created_at, updated_by, updated_at, on_behalf_of, version)
             VALUES ('r', 'n', 'note', 't', 'b', 'open', 'ann', 'x', 'ann', 'x', NULL, 1)",
            [],
        )
        .unwrap();
        let note = store.artifact(&key, "n").unwrap().unwrap();
        assert_eq!((note.pinned, note.covers_seq), (false, None));
    }
}

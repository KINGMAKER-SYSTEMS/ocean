//! One row per agent turn that its caller sent with an id of its own.
//!
//! The row is what lets the daemon answer a repeated request with the first
//! answer. It holds a hash of the request and the turn's state, never the
//! request text or the caller's decision token. The daemon decides what a
//! repeat means; this store only keeps the rows.

use std::path::Path;

use ocean_core::{RequestId, SessionId};
use rusqlite::{params, Connection, OptionalExtension, Row};

use super::{apply_durability_pragmas, enforce_owner_only_db_mode, Result, RoomStoreError};

const SESSION_MESSAGES_DDL: &str = "
    CREATE TABLE IF NOT EXISTS session_messages (
        id          TEXT PRIMARY KEY,
        body_hash   TEXT NOT NULL,
        from_label  TEXT NOT NULL,
        to_session  TEXT,
        state       TEXT NOT NULL,
        reason      TEXT,
        turn_id     TEXT NOT NULL,
        attempt     INTEGER NOT NULL DEFAULT 1,
        created_ms  INTEGER NOT NULL,
        started_ms  INTEGER,
        finished_ms INTEGER
    );
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMessageState {
    Running,
    Done,
    Failed,
    Cancelled,
    /// The daemon stopped before the turn's outcome was known.
    Interrupted,
}

impl SessionMessageState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "interrupted" => Self::Interrupted,
            other => {
                return Err(RoomStoreError::Encode(format!(
                    "unknown session message state: {other}"
                )))
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMessage {
    pub id: RequestId,
    pub body_hash: String,
    /// The client type the caller named; a label, not an identity.
    pub from_label: String,
    pub to_session: Option<SessionId>,
    pub state: SessionMessageState,
    /// Short code for a turn that did not end as [`SessionMessageState::Done`].
    pub reason: Option<String>,
    pub turn_id: RequestId,
    pub attempt: u32,
    pub created_ms: i64,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
}

/// Takes the connection, so a caller can insert inside its own transaction.
fn insert_on(conn: &Connection, message: &SessionMessage) -> Result<()> {
    conn.execute(
        "INSERT INTO session_messages (
             id, body_hash, from_label, to_session, state, reason,
             turn_id, attempt, created_ms, started_ms, finished_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            message.id.to_string(),
            message.body_hash,
            message.from_label,
            message.to_session.map(|id| id.to_string()),
            message.state.as_str(),
            message.reason,
            message.turn_id.to_string(),
            message.attempt,
            message.created_ms,
            message.started_ms,
            message.finished_ms,
        ],
    )?;
    Ok(())
}

fn parse_id(value: &str) -> Result<RequestId> {
    value
        .parse()
        .map_err(|_| RoomStoreError::Encode("invalid session message id".into()))
}

fn read_row(row: &Row<'_>) -> Result<SessionMessage> {
    Ok(SessionMessage {
        id: parse_id(&row.get::<_, String>("id")?)?,
        body_hash: row.get("body_hash")?,
        from_label: row.get("from_label")?,
        to_session: row
            .get::<_, Option<String>>("to_session")?
            .map(|id| parse_id(&id))
            .transpose()?,
        state: SessionMessageState::parse(&row.get::<_, String>("state")?)?,
        reason: row.get("reason")?,
        turn_id: parse_id(&row.get::<_, String>("turn_id")?)?,
        attempt: row.get("attempt")?,
        created_ms: row.get("created_ms")?,
        started_ms: row.get("started_ms")?,
        finished_ms: row.get("finished_ms")?,
    })
}

/// The `session_messages` table in `rooms.db`, on a connection of its own.
///
/// `synchronous=FULL` here, unlike the Room connection: a caller that was told
/// its turn started must find the row again after a power cut.
pub struct SessionMessageStore {
    conn: Connection,
}

impl SessionMessageStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        enforce_owner_only_db_mode(path.as_ref())?;
        let conn = Connection::open(path.as_ref())?;
        apply_durability_pragmas(&conn)?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(SESSION_MESSAGES_DDL)?;
        enforce_owner_only_db_mode(path.as_ref())?;
        Ok(Self { conn })
    }

    /// Open an in-memory store (for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SESSION_MESSAGES_DDL)?;
        Ok(Self { conn })
    }

    /// Fails if a row with this id exists.
    pub fn insert(&self, message: &SessionMessage) -> Result<()> {
        insert_on(&self.conn, message)
    }

    pub fn get(&self, id: RequestId) -> Result<Option<SessionMessage>> {
        self.conn
            .prepare("SELECT * FROM session_messages WHERE id = ?1")?
            .query_row([id.to_string()], |row| Ok(read_row(row)))
            .optional()?
            .transpose()
    }

    /// Rows whose turn has not ended, oldest first.
    pub fn running(&self) -> Result<Vec<SessionMessage>> {
        let mut statement = self.conn.prepare(
            "SELECT * FROM session_messages WHERE state = 'running' ORDER BY created_ms, id",
        )?;
        let rows = statement.query_map([], |row| Ok(read_row(row)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .collect()
    }

    /// Set the final state of a running row. The first outcome stays: a row
    /// that already ended is left alone.
    pub fn finish(
        &self,
        id: RequestId,
        state: SessionMessageState,
        reason: Option<&str>,
        finished_ms: i64,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE session_messages SET state = ?2, reason = ?3, finished_ms = ?4
             WHERE id = ?1 AND state = 'running'",
            params![id.to_string(), state.as_str(), reason, finished_ms],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: RequestId) -> Result<()> {
        self.conn.execute(
            "DELETE FROM session_messages WHERE id = ?1",
            [id.to_string()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteRoomStore;

    fn message(id: u128, state: SessionMessageState) -> SessionMessage {
        SessionMessage {
            id: RequestId::from_u128(id),
            body_hash: "hash".into(),
            from_label: "test".into(),
            to_session: Some(SessionId::from_u128(9)),
            state,
            reason: None,
            turn_id: RequestId::from_u128(id),
            attempt: 1,
            created_ms: 1_000,
            started_ms: Some(1_000),
            finished_ms: None,
        }
    }

    #[test]
    fn rows_survive_reopen_beside_the_room_store_with_full_sync() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let rooms = SqliteRoomStore::open(&path).unwrap();
        let store = SessionMessageStore::open(&path).unwrap();
        let pragma = |conn: &Connection, name: &str| -> String {
            conn.query_row(&format!("PRAGMA {name}"), [], |row| {
                Ok(match row.get_ref(0)? {
                    rusqlite::types::ValueRef::Integer(value) => value.to_string(),
                    other => other.as_str()?.to_owned(),
                })
            })
            .unwrap()
        };
        assert_eq!(pragma(&store.conn, "journal_mode"), "wal");
        assert_eq!(pragma(&store.conn, "busy_timeout"), "5000");
        assert_eq!(pragma(&store.conn, "synchronous"), "2");
        // The Room connection keeps its own level.
        assert_eq!(pragma(&rooms.conn, "synchronous"), "1");

        let mut row = message(1, SessionMessageState::Running);
        store.insert(&row).unwrap();
        row.to_session = None;
        row.id = RequestId::from_u128(2);
        row.reason = Some("code".into());
        store.insert(&row).unwrap();
        drop((store, rooms));

        let store = SessionMessageStore::open(&path).unwrap();
        assert_eq!(
            store.get(RequestId::from_u128(1)).unwrap(),
            Some(message(1, SessionMessageState::Running))
        );
        assert_eq!(store.get(row.id).unwrap(), Some(row));
        assert_eq!(store.get(RequestId::from_u128(3)).unwrap(), None);
    }

    #[test]
    fn an_id_is_inserted_once_and_a_deleted_id_works_again() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let row = message(1, SessionMessageState::Running);
        store.insert(&row).unwrap();
        assert!(store.insert(&row).is_err());
        store.delete(row.id).unwrap();
        assert_eq!(store.get(row.id).unwrap(), None);
        store.insert(&row).unwrap();
    }

    #[test]
    fn the_first_outcome_stays_and_leaves_the_running_list() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        for id in 1..=3 {
            store
                .insert(&message(id, SessionMessageState::Running))
                .unwrap();
        }
        let (done, failed) = (RequestId::from_u128(1), RequestId::from_u128(2));
        store
            .finish(done, SessionMessageState::Done, None, 5)
            .unwrap();
        store
            .finish(failed, SessionMessageState::Failed, Some("max_tokens"), 6)
            .unwrap();
        store
            .finish(done, SessionMessageState::Interrupted, Some("late"), 7)
            .unwrap();

        let row = store.get(done).unwrap().unwrap();
        assert_eq!(row.state, SessionMessageState::Done);
        assert_eq!((row.reason, row.finished_ms), (None, Some(5)));
        let row = store.get(failed).unwrap().unwrap();
        assert_eq!(row.state, SessionMessageState::Failed);
        assert_eq!(row.reason.as_deref(), Some("max_tokens"));
        let running: Vec<_> = store.running().unwrap().iter().map(|r| r.id).collect();
        assert_eq!(running, [RequestId::from_u128(3)]);
    }

    #[test]
    fn every_state_reads_back_as_written() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        for (id, state) in [
            SessionMessageState::Running,
            SessionMessageState::Done,
            SessionMessageState::Failed,
            SessionMessageState::Cancelled,
            SessionMessageState::Interrupted,
        ]
        .into_iter()
        .enumerate()
        {
            let row = message(id as u128, state);
            store.insert(&row).unwrap();
            assert_eq!(store.get(row.id).unwrap().unwrap().state, state);
        }
    }
}

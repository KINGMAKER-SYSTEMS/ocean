//! One row per agent turn that its caller sent with an id of its own.
//!
//! The row is what lets the daemon answer a repeated request with the first
//! answer, tell the caller how the turn ended, and continue it once after a
//! restart. It holds a hash of the request, the turn's state and its result,
//! and the request itself only as long as a restart may still run it. The
//! daemon decides what a repeat means and what a request and a result hold;
//! this store only keeps the rows.

use std::path::Path;

use ocean_core::{RequestId, SessionId};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};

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
        finished_ms INTEGER,
        result      TEXT,
        body        TEXT,
        cancel_ms   INTEGER
    );
    CREATE INDEX IF NOT EXISTS session_messages_running
        ON session_messages (turn_id) WHERE state = 'running';
    CREATE INDEX IF NOT EXISTS session_messages_created
        ON session_messages (created_ms);
";

/// The columns that the first version of the table did not have.
const ADDED_COLUMNS: [(&str, &str); 3] = [
    ("result", "TEXT"),
    ("body", "TEXT"),
    ("cancel_ms", "INTEGER"),
];

/// The newest rows, without their requests and results.
const LIST: &str = "
    SELECT id, body_hash, from_label, to_session, state, reason, turn_id,
           attempt, created_ms, started_ms, finished_ms, NULL AS result,
           NULL AS body, cancel_ms
    FROM session_messages
    WHERE (?1 IS NULL OR to_session = ?1) AND (?2 IS NULL OR state = ?2)
    ORDER BY created_ms DESC, rowid DESC LIMIT ?3
";

/// Create the table, or add what an earlier version of it did not have.
fn migrate(conn: &mut Connection) -> Result<()> {
    // Serialize inspection and ALTER across concurrent store openers.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SESSION_MESSAGES_DDL)?;
    let columns = tx
        .prepare("PRAGMA table_info(session_messages)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (name, kind) in ADDED_COLUMNS {
        if !columns.iter().any(|column| column == name) {
            tx.execute(
                &format!("ALTER TABLE session_messages ADD COLUMN {name} {kind}"),
                [],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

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

    pub fn parse(value: &str) -> Result<Self> {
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
    /// JSON the daemon saved with the final state, until it is cleaned up.
    pub result: Option<String>,
    /// JSON with the request, as long as a restart may still run it: until it
    /// was resumed or ended, and never for a turn that must not be resumed.
    pub body: Option<String>,
    /// When a caller first asked to cancel the turn.
    pub cancel_ms: Option<i64>,
}

/// Takes the connection, so a caller can insert inside its own transaction.
fn insert_on(conn: &Connection, message: &SessionMessage) -> Result<()> {
    conn.execute(
        "INSERT INTO session_messages (
             id, body_hash, from_label, to_session, state, reason,
             turn_id, attempt, created_ms, started_ms, finished_ms, result,
             body, cancel_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
            message.result,
            message.body,
            message.cancel_ms,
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
        result: row.get("result")?,
        body: row.get("body")?,
        cancel_ms: row.get("cancel_ms")?,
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
        let mut conn = Connection::open(path.as_ref())?;
        apply_durability_pragmas(&conn)?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        migrate(&mut conn)?;
        enforce_owner_only_db_mode(path.as_ref())?;
        Ok(Self { conn })
    }

    /// Open an in-memory store (for tests).
    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory()?;
        migrate(&mut conn)?;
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

    /// The newest rows, optionally of one session or state, without the
    /// requests and results.
    pub fn list(
        &self,
        session: Option<SessionId>,
        state: Option<SessionMessageState>,
        limit: u32,
    ) -> Result<Vec<SessionMessage>> {
        let mut statement = self.conn.prepare(LIST)?;
        let session = session.map(|id| id.to_string());
        let state = state.map(SessionMessageState::as_str);
        let rows = statement.query_map(params![session, state, limit], |row| Ok(read_row(row)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .collect()
    }

    /// Save that a caller wants the turn of an unfinished row cancelled. The
    /// time of the first cancel stays.
    pub fn cancel(&self, id: RequestId, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE session_messages SET cancel_ms = coalesce(cancel_ms, ?2)
             WHERE id = ?1 AND state = 'running'",
            params![id.to_string(), now],
        )?;
        Ok(())
    }

    /// Give an unfinished row another turn, for the request it holds. That uses
    /// the request up, so a row is resumed once. False when it holds none or
    /// when the turn was cancelled.
    pub fn resume(&self, id: RequestId, turn_id: RequestId, now: i64) -> Result<bool> {
        let resumed = self.conn.execute(
            "UPDATE session_messages
             SET turn_id = ?2, attempt = attempt + 1, started_ms = ?3, body = NULL
             WHERE id = ?1 AND state = 'running' AND body IS NOT NULL AND cancel_ms IS NULL",
            params![id.to_string(), turn_id.to_string(), now],
        )?;
        Ok(resumed == 1)
    }

    /// Set the final state and the result of a running row in one update, and
    /// forget its request. The first outcome stays: a row that already ended is
    /// left alone.
    pub fn finish(
        &self,
        id: RequestId,
        state: SessionMessageState,
        reason: Option<&str>,
        result: Option<&str>,
        finished_ms: i64,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE session_messages
             SET state = ?2, reason = ?3, result = ?4, finished_ms = ?5, body = NULL
             WHERE id = ?1 AND state = 'running'",
            params![id.to_string(), state.as_str(), reason, result, finished_ms],
        )?;
        Ok(())
    }

    /// Clear results that finished before `results_from`, and remove rows that
    /// finished before `rows_from`. A turn that has not ended keeps its row.
    /// Clears the request too, which an older daemon leaves on a row it ends.
    pub fn clean_up(&self, results_from: i64, rows_from: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM session_messages WHERE finished_ms < ?1",
            [rows_from],
        )?;
        self.conn.execute(
            "UPDATE session_messages SET result = NULL, body = NULL
             WHERE coalesce(result, body) IS NOT NULL AND finished_ms < ?1",
            [results_from],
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
            result: None,
            body: None,
            cancel_ms: None,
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
        (row.body, row.cancel_ms) = (Some("{}".into()), Some(2_000));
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
            .finish(done, SessionMessageState::Done, None, Some("{}"), 5)
            .unwrap();
        store
            .finish(
                failed,
                SessionMessageState::Failed,
                Some("max_tokens"),
                None,
                6,
            )
            .unwrap();
        store
            .finish(
                done,
                SessionMessageState::Interrupted,
                Some("late"),
                Some("late"),
                7,
            )
            .unwrap();

        let row = store.get(done).unwrap().unwrap();
        assert_eq!(row.state, SessionMessageState::Done);
        assert_eq!((row.reason, row.finished_ms), (None, Some(5)));
        assert_eq!(row.result.as_deref(), Some("{}"));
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

    /// The statements of the first version, which had no `result` column.
    const FIRST_DDL: &str = "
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

    fn first_insert(conn: &Connection, id: u128) {
        let id = RequestId::from_u128(id).to_string();
        conn.execute(
            "INSERT INTO session_messages (
                 id, body_hash, from_label, to_session, state, reason,
                 turn_id, attempt, created_ms, started_ms, finished_ms
             ) VALUES (?1, 'hash', 'test', ?2, 'running', NULL, ?1, 1, 1000, 1000, NULL)",
            params![id, SessionId::from_u128(9).to_string()],
        )
        .unwrap();
    }

    #[test]
    fn an_older_store_opens_unchanged_and_still_works_for_that_version() {
        older_store_keeps_working(FIRST_DDL);
        // The second version had the result.
        older_store_keeps_working(
            &FIRST_DDL.replace("finished_ms INTEGER", "finished_ms INTEGER, result TEXT"),
        );
    }

    fn older_store_keeps_working(ddl: &str) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let old = Connection::open(&path).unwrap();
        // Every version keeps the file in WAL. Openers that all had to change it
        // to that would not wait for each other.
        apply_durability_pragmas(&old).unwrap();
        old.execute_batch(ddl).unwrap();
        for id in 1..=2 {
            first_insert(&old, id);
        }

        // Several openers at once add each column once.
        let openers: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || SessionMessageStore::open(path).map(drop))
            })
            .collect();
        for opener in openers {
            opener.join().unwrap().unwrap();
        }
        let store = SessionMessageStore::open(&path).unwrap();
        for id in 1..=2 {
            let row = message(id, SessionMessageState::Running);
            assert_eq!(store.get(row.id).unwrap(), Some(row));
        }
        let first = RequestId::from_u128(1);
        store
            .finish(first, SessionMessageState::Done, None, Some("{}"), 5)
            .unwrap();

        // The older version opens the new store, reads by name, adds a row and
        // ends one. Nothing is lost for this version.
        old.execute_batch(ddl).unwrap();
        let state: String = old
            .query_row(
                "SELECT * FROM session_messages WHERE id = ?1",
                [first.to_string()],
                |row| row.get("state"),
            )
            .unwrap();
        assert_eq!(state, "done");
        first_insert(&old, 3);
        old.execute(
            "UPDATE session_messages SET state = ?2, reason = ?3, finished_ms = ?4
             WHERE id = ?1 AND state = 'running'",
            params![
                RequestId::from_u128(2).to_string(),
                "failed",
                "interrupted",
                6
            ],
        )
        .unwrap();
        drop((old, store));

        let store = SessionMessageStore::open(&path).unwrap();
        let mut done = message(1, SessionMessageState::Done);
        (done.finished_ms, done.result) = (Some(5), Some("{}".into()));
        let mut failed = message(2, SessionMessageState::Failed);
        (failed.finished_ms, failed.reason) = (Some(6), Some("interrupted".into()));
        for row in [done, failed, message(3, SessionMessageState::Running)] {
            assert_eq!(store.get(row.id).unwrap(), Some(row));
        }
    }

    #[test]
    fn a_cancel_is_noted_once_and_only_for_an_unfinished_turn() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let rows = [
            message(1, SessionMessageState::Running),
            message(2, SessionMessageState::Running),
            message(3, SessionMessageState::Done),
        ];
        for row in &rows {
            store.insert(row).unwrap();
        }
        let [mut asked, other, done] = rows;
        for now in [5, 6] {
            store.cancel(asked.id, now).unwrap();
            store.cancel(done.id, now).unwrap();
        }
        asked.cancel_ms = Some(5);
        for row in [asked, other, done] {
            assert_eq!(store.get(row.id).unwrap(), Some(row));
        }
    }

    #[test]
    fn a_row_is_resumed_once_and_only_with_its_request() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let insert = |id, body: Option<&str>| {
            let mut row = message(id, SessionMessageState::Running);
            row.body = body.map(Into::into);
            store.insert(&row).unwrap();
            row
        };
        let turn = RequestId::from_u128;
        let mut row = insert(1, Some("{}"));
        assert!(store.resume(row.id, turn(11), 2_000).unwrap());
        (row.turn_id, row.attempt) = (turn(11), 2);
        (row.started_ms, row.body) = (Some(2_000), None);
        assert_eq!(store.get(row.id).unwrap(), Some(row.clone()));
        assert!(!store.resume(row.id, turn(12), 3_000).unwrap());
        assert_eq!(store.get(row.id).unwrap(), Some(row));

        let without = insert(2, None);
        let ended = insert(3, Some("{}"));
        let state = SessionMessageState::Failed;
        store.finish(ended.id, state, None, None, 5).unwrap();
        let cancelled = insert(4, Some("{}"));
        store.cancel(cancelled.id, 5).unwrap();
        for id in [without.id, ended.id, cancelled.id, turn(5)] {
            assert!(!store.resume(id, turn(12), 3_000).unwrap());
        }
        assert_eq!(store.get(without.id).unwrap(), Some(without));
        assert_eq!(store.get(cancelled.id).unwrap().unwrap().attempt, 1);
    }

    #[test]
    fn a_result_is_saved_with_the_state_or_not_at_all() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let mut row = message(1, SessionMessageState::Running);
        row.body = Some("{}".into());
        store.insert(&row).unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER block BEFORE UPDATE OF result ON session_messages
                 BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
            )
            .unwrap();
        let finish = || store.finish(row.id, SessionMessageState::Done, None, Some("{}"), 5);
        assert!(finish().is_err());
        assert_eq!(store.get(row.id).unwrap(), Some(row.clone()));
        store.conn.execute_batch("DROP TRIGGER block").unwrap();
        finish().unwrap();
        let saved = store.get(row.id).unwrap().unwrap();
        assert_eq!(saved.state, SessionMessageState::Done);
        assert_eq!((saved.result.as_deref(), saved.body), (Some("{}"), None));
    }

    #[test]
    fn the_list_is_newest_first_bounded_and_without_requests_and_results() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        for (id, created_ms, session) in [(1, 10, 9), (2, 30, 9), (3, 20, 8), (4, 30, 8)] {
            let mut row = message(id, SessionMessageState::Running);
            row.created_ms = created_ms;
            row.to_session = Some(SessionId::from_u128(session));
            row.body = Some("{}".into());
            store.insert(&row).unwrap();
        }
        let first = RequestId::from_u128(1);
        store
            .finish(first, SessionMessageState::Done, None, Some("{}"), 40)
            .unwrap();
        let list = |session: Option<u128>, state, limit| -> Vec<u128> {
            let rows = store.list(session.map(SessionId::from_u128), state, limit);
            let rows = rows.unwrap();
            assert!(rows
                .iter()
                .all(|row| (&row.result, &row.body) == (&None, &None)));
            rows.iter().map(|row| row.id.as_u128()).collect()
        };
        use SessionMessageState::{Done, Failed, Running};
        // Of two rows of the same moment, the one added later is the newer.
        assert_eq!(list(None, None, 10), [4, 2, 3, 1]);
        assert_eq!(list(None, None, 3), [4, 2, 3]);
        assert_eq!(list(None, None, 0), []);
        assert_eq!(list(Some(9), None, 10), [2, 1]);
        assert_eq!(list(None, Some(Running), 10), [4, 2, 3]);
        assert_eq!(list(Some(9), Some(Done), 10), [1]);
        assert_eq!(list(Some(8), Some(Failed), 10), []);
        assert_eq!(list(Some(7), None, 10), []);
    }

    #[test]
    fn the_list_does_not_sort_the_table() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let mut explain = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {LIST}"))
            .unwrap();
        let none = None::<&str>;
        let plan = explain.query_map(params![none, none, 200], |step| step.get("detail"));
        let plan: Vec<String> = plan.unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(
            plan,
            ["SCAN session_messages USING INDEX session_messages_created"]
        );
    }

    #[test]
    fn clean_up_clears_old_texts_removes_old_rows_and_keeps_unfinished_ones() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        for (id, finished_ms) in [(1, 99), (2, 100), (3, 199), (4, 200)] {
            let row = message(id, SessionMessageState::Running);
            store.insert(&row).unwrap();
            store
                .finish(
                    row.id,
                    SessionMessageState::Done,
                    None,
                    Some("{}"),
                    finished_ms,
                )
                .unwrap();
        }
        // Not finished, however old it is.
        let mut running = message(5, SessionMessageState::Running);
        (running.body, running.created_ms) = (Some("{}".into()), 1);
        store.insert(&running).unwrap();
        // Ended by an older daemon, which does not know the request.
        let mut older = message(6, SessionMessageState::Failed);
        (older.body, older.finished_ms) = (Some("{}".into()), Some(150));
        store.insert(&older).unwrap();

        for _ in 0..2 {
            store.clean_up(200, 100).unwrap();
            let left = [1, 2, 3, 4].map(|id| {
                let row = store.get(RequestId::from_u128(id)).unwrap()?;
                assert_eq!(row.state, SessionMessageState::Done);
                Some(row.result)
            });
            assert_eq!(
                left,
                [None, Some(None), Some(None), Some(Some("{}".into()))]
            );
            assert_eq!(store.get(running.id).unwrap(), Some(running.clone()));
            assert_eq!(store.get(older.id).unwrap().unwrap().body, None);
        }
    }
}

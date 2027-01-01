//! One row per message: work that a session does for a program or for another
//! session, in the state it has reached.
//!
//! The row is what lets the daemon answer a repeated request with the first
//! answer, tell the caller how the turn ended, continue it once after a restart,
//! and keep work until its session is free. It holds a hash of the request, the
//! turn's state and its result, and the request itself only as long as the
//! daemon may still run it. A message can be sent while its sender works on one
//! of its own, its parent. Such messages form a tree, and a stop reaches
//! everything beneath. The daemon decides what a repeat means, what a request and
//! a result hold and when a turn starts; this store keeps the rows.

mod notes;
pub(super) mod provider_waits;

pub use notes::NOTE_DAYS;

use std::path::Path;

use ocean_core::{RequestId, SessionId};
use rusqlite::{
    params, Connection, OptionalExtension, Row, ToSql, Transaction, TransactionBehavior,
};

use super::{
    apply_durability_pragmas, enforce_owner_only_db_mode, helpers, questions, wakes, Result,
    RoomStoreError,
};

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
        cancel_ms   INTEGER,
        kind          TEXT NOT NULL DEFAULT 'task',
        from_session  TEXT,
        from_turn     TEXT,
        parent_id     TEXT,
        origin        TEXT,
        depth         INTEGER NOT NULL DEFAULT 0,
        deadline_ms   INTEGER,
        not_before_ms INTEGER,
        reply         TEXT,
        reply_turn     TEXT,
        reply_tries    INTEGER NOT NULL DEFAULT 0,
        reply_after_ms INTEGER,
        settings       TEXT,
        woken          INTEGER NOT NULL DEFAULT 0,
        about          TEXT
    );
    CREATE INDEX IF NOT EXISTS session_messages_running
        ON session_messages (turn_id) WHERE state = 'running';
    CREATE INDEX IF NOT EXISTS session_messages_created
        ON session_messages (created_ms);
";

/// The columns that the first version of the table did not have.
const ADDED_COLUMNS: [(&str, &str); 18] = [
    ("result", "TEXT"),
    ("body", "TEXT"),
    ("cancel_ms", "INTEGER"),
    ("kind", "TEXT NOT NULL DEFAULT 'task'"),
    ("from_session", "TEXT"),
    ("from_turn", "TEXT"),
    ("parent_id", "TEXT"),
    ("origin", "TEXT"),
    ("depth", "INTEGER NOT NULL DEFAULT 0"),
    ("deadline_ms", "INTEGER"),
    ("not_before_ms", "INTEGER"),
    ("reply", "TEXT"),
    ("reply_turn", "TEXT"),
    ("reply_tries", "INTEGER NOT NULL DEFAULT 0"),
    ("reply_after_ms", "INTEGER"),
    ("settings", "TEXT"),
    ("woken", "INTEGER NOT NULL DEFAULT 0"),
    ("about", "TEXT"),
];

/// Run once the table has every column. A row of an older version, which knows
/// no chains, is the first of its own.
const COMPLETE: &str = "
    CREATE INDEX IF NOT EXISTS session_messages_unfinished
        ON session_messages (to_session) WHERE finished_ms IS NULL;
    CREATE INDEX IF NOT EXISTS session_messages_children
        ON session_messages (parent_id) WHERE parent_id IS NOT NULL;
    CREATE INDEX IF NOT EXISTS session_messages_owed
        ON session_messages (from_session) WHERE reply = 'owed';
    CREATE INDEX IF NOT EXISTS session_messages_told
        ON session_messages (reply_turn) WHERE reply_turn IS NOT NULL;
    CREATE INDEX IF NOT EXISTS session_messages_sent
        ON session_messages (from_session, created_ms)
        WHERE from_session IS NOT NULL AND kind <> 'job';
    CREATE INDEX IF NOT EXISTS session_messages_chain
        ON session_messages (origin) WHERE from_session IS NOT NULL AND kind <> 'job';
    CREATE INDEX IF NOT EXISTS session_messages_unsent_failed
        ON session_messages (finished_ms) WHERE from_session IS NULL AND state = 'failed';
    UPDATE session_messages SET origin = id WHERE origin IS NULL;
";

/// The newest rows, without their requests and results. Jobs have a list of their own,
/// and what tells a session of a question is no message to it.
const LIST: &str = "
    SELECT id, body_hash, from_label, to_session, state, reason, turn_id,
           attempt, created_ms, started_ms, finished_ms, NULL AS result,
           NULL AS body, cancel_ms, kind, from_session, from_turn, parent_id,
           origin, depth, deadline_ms, not_before_ms, reply, NULL AS settings, woken, about
    FROM session_messages
    WHERE kind NOT IN ('job', 'asked', 'note') AND (?1 IS NULL OR to_session = ?1) AND (?2 IS NULL OR state = ?2)
      AND (?4 IS NULL OR origin = ?4)
    ORDER BY created_ms DESC, rowid DESC LIMIT ?3
";

/// The oldest queued row of each session that has no turn or open task. Left
/// alone, SQLite walks the whole table in the order of time.
const NEXT_OF_EACH_SESSION: &str = "
    SELECT id, to_session, not_before_ms FROM session_messages AS next
    INDEXED BY session_messages_unfinished
    WHERE finished_ms IS NULL AND state = 'queued' AND NOT EXISTS (
        SELECT 1 FROM session_messages AS other
        WHERE other.finished_ms IS NULL AND other.to_session = next.to_session
          AND (other.state <> 'queued'
               OR (other.created_ms, other.rowid) < (next.created_ms, next.rowid))
    )
    ORDER BY created_ms, rowid
";

/// The newest rows that no session sent and that ended badly, without their texts.
/// A session is told of its own; these have nobody but a person.
const UNSENT_FAILED: &str = "
    SELECT * FROM session_messages
    WHERE from_session IS NULL AND kind NOT IN ('job', 'asked') AND state = 'failed'
      AND finished_ms >= ?1
    ORDER BY finished_ms DESC, rowid DESC LIMIT ?2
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
    tx.execute_batch(COMPLETE)?;
    super::jobs::migrate(&tx)?;
    tx.execute_batch(wakes::DDL)?;
    tx.commit()?;
    // If this fails, nothing of it stays, the store opens all the same, and the
    // next one that opens it tries again.
    let _ = catch_up(conn);
    Ok(())
}

/// An older Ocean ends a message without looking at those around it. Stop what it left
/// open beneath one that was stopped or cut off; jobs go on there. And tell the senders
/// that still wait how their tasks ended meanwhile.
fn catch_up(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let left_open = "?1 AND kind <> 'job' AND parent_id IN (
        SELECT id FROM session_messages
        WHERE state IN ('cancelled', 'interrupted') OR (state = 'failed' AND reason = 'deadline')
    )";
    let now = chrono::Utc::now().timestamp_millis();
    stop_on(&tx, left_open, WITHOUT_JOBS, true, now)?;
    questions::forget_closed_on(&tx)?;
    helpers::owe_all_on(&tx, now)?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMessageState {
    /// Saved, and its turn has not started.
    Queued,
    Running,
    /// Its turn has ended, but not what it has sent (`helpers.rs`).
    Waiting,
    Done,
    Failed,
    Cancelled,
    /// The daemon stopped before the turn's outcome was known.
    Interrupted,
}

impl SessionMessageState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "waiting" => Self::Waiting,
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

    /// Whether a message in this state has not ended.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Waiting)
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
    /// JSON with the request, as long as the daemon may still run it: until it
    /// was resumed or ended, and for a turn that must not be resumed only until it
    /// starts.
    pub body: Option<String>,
    /// When the message was first asked to stop, by somebody or by its deadline.
    pub cancel_ms: Option<i64>,
    /// What it is: a `task`, a `job`, which is a command that goes on after its call and
    /// has no turn, or a `question` (`questions.rs`).
    pub kind: String,
    /// The session and the turn that sent it, and the message that this turn
    /// worked on.
    pub from_session: Option<SessionId>,
    pub from_turn: Option<RequestId>,
    pub parent_id: Option<RequestId>,
    /// The first message of the chain, and how many are above this one.
    pub origin: RequestId,
    pub depth: u32,
    /// When it has to be finished.
    pub deadline_ms: Option<i64>,
    /// When its turn may start.
    pub not_before_ms: Option<i64>,
    /// Whether its result has reached the session that sent it: [`Self::OWED`] or
    /// [`Self::SEEN`]. `None` while there is no result, and when nobody waits for it.
    pub reply: Option<String>,
    /// JSON with what each later turn of a task from another session runs with. It is
    /// kept with the row, because the next task for the same helper takes it over.
    pub settings: Option<String>,
    /// Whether its newest turn is a wake. That is followed by another one after a
    /// restart, never continued.
    pub woken: bool,
    /// The question of which this row of the kind [`Self::ASKED`] tells a session.
    pub about: Option<RequestId>,
}

impl SessionMessage {
    /// The reason of a message that somebody stopped.
    pub const CANCELLED: &str = "cancelled";
    /// The reason of a message whose time ran out.
    pub const DEADLINE: &str = "deadline";
    /// Ocean stopped during the turn, and no other one went on with it.
    pub const DAEMON_RESTARTED: &str = "daemon_restarted";
    /// The reason of a task whose session could not be woken for what it waited for.
    pub const WAKE_FAILED: &str = "wake_failed";
    /// The kind of a message that is work for a session.
    pub const TASK: &str = "task";
    /// The kind of a message that is a command.
    pub const JOB: &str = "job";
    /// The kind of a message that a task asks whoever gave it, and the reason of the task
    /// while it waits for the answer.
    pub const QUESTION: &str = "question";
    /// The kind of a row that tells a session of a question.
    pub const ASKED: &str = "asked";
    /// The kind of a row that tells a session something and expects nothing back
    /// (`session_messages/notes.rs`).
    pub const NOTE: &str = "note";
    pub const OWED: &str = "owed";
    pub const SEEN: &str = "seen";

    /// A queued task that is the first of its chain. The caller fills in the rest.
    pub fn new(id: RequestId, to_session: Option<SessionId>, created_ms: i64) -> Self {
        Self {
            id,
            body_hash: String::new(),
            from_label: String::new(),
            to_session,
            state: SessionMessageState::Queued,
            reason: None,
            turn_id: id,
            attempt: 1,
            created_ms,
            started_ms: None,
            finished_ms: None,
            result: None,
            body: None,
            cancel_ms: None,
            kind: Self::TASK.into(),
            from_session: None,
            from_turn: None,
            parent_id: None,
            origin: id,
            depth: 0,
            deadline_ms: None,
            not_before_ms: None,
            reply: None,
            settings: None,
            woken: false,
            about: None,
        }
    }

    /// How the message ends once it has been asked to stop.
    pub fn stopped(&self) -> Option<(SessionMessageState, &'static str)> {
        let asked = self.cancel_ms?;
        Some(match self.deadline_ms {
            Some(deadline) if deadline <= asked => (SessionMessageState::Failed, Self::DEADLINE),
            _ => (SessionMessageState::Cancelled, Self::CANCELLED),
        })
    }
}

/// Which messages are to stop, each with everything beneath it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopMessages {
    Message(RequestId),
    /// The turns and open tasks of a session. The jobs that it has in the background
    /// go on.
    Session(SessionId),
    /// The same for the session of this message.
    SessionOf(RequestId),
    /// All that a session has running or waiting, with its jobs.
    SessionWithJobs(SessionId),
}

/// What became of a message that was to be queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enqueued {
    Saved,
    /// As many messages as allowed already wait for its session.
    ReceiverFull,
    /// Its parent has ended or is to stop, or there is none.
    ParentEnded,
    /// The three limits of [`super::TaskLimits`] on what a turn sends.
    TooDeep,
    SenderFull,
    ChainFull,
    /// The task has a question that nobody has answered yet.
    AlreadyAsked,
}

/// What there is to do now, and when to look again.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DueMessages {
    /// The messages that were past their deadline, and those beneath them.
    pub stopped: Vec<SessionMessage>,
    /// Whether messages ended because they wait for nothing any more.
    pub ended: bool,
    /// The next message of each session that has nothing else to do.
    pub ready: Vec<(RequestId, SessionId)>,
    /// The sessions that wait for a result which has come.
    pub wakes: Vec<SessionId>,
    /// The nearest deadline, start or wake.
    pub next_ms: Option<i64>,
}

/// Takes the connection, so a caller can insert inside its own transaction.
pub(super) fn insert_on(conn: &Connection, message: &SessionMessage) -> Result<()> {
    conn.execute(
        "INSERT INTO session_messages (
             id, body_hash, from_label, to_session, state, reason,
             turn_id, attempt, created_ms, started_ms, finished_ms, result,
             body, cancel_ms, kind, from_session, from_turn, parent_id, origin,
             depth, deadline_ms, not_before_ms, reply, settings, woken, about
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                   ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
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
            message.kind,
            message.from_session.map(|id| id.to_string()),
            message.from_turn.map(|id| id.to_string()),
            message.parent_id.map(|id| id.to_string()),
            message.origin.to_string(),
            message.depth,
            message.deadline_ms,
            message.not_before_ms,
            message.reply,
            message.settings,
            message.woken,
            message.about.map(|id| id.to_string()),
        ],
    )?;
    Ok(())
}

pub(super) fn get_on(conn: &Connection, id: RequestId) -> Result<Option<SessionMessage>> {
    conn.prepare("SELECT * FROM session_messages WHERE id = ?1")?
        .query_row([id.to_string()], |row| Ok(read_row(row)))
        .optional()?
        .transpose()
}

/// Queue a message, in its place below its parent.
pub(super) fn enqueue_on(
    conn: &Connection,
    message: &SessionMessage,
    limit: u32,
) -> Result<Enqueued> {
    let mut message = message.clone();
    if let Some(parent) = message.parent_id {
        let parent = get_on(conn, parent)?;
        let open = |parent: &SessionMessage| parent.state.is_open() && parent.cancel_ms.is_none();
        let Some(parent) = parent.filter(open) else {
            return Ok(Enqueued::ParentEnded);
        };
        (message.origin, message.depth) = (parent.origin, parent.depth + 1);
    }
    let queued: u32 = conn.query_row(
        "SELECT count(*) FROM session_messages
         WHERE finished_ms IS NULL AND to_session = ?1 AND state = 'queued'",
        [message.to_session.map(|id| id.to_string())],
        |row| row.get(0),
    )?;
    if queued >= limit {
        return Ok(Enqueued::ReceiverFull);
    }
    insert_on(conn, &message)?;
    Ok(Enqueued::Saved)
}

/// Which rows beneath a message stop with it.
const ALL: &str = "TRUE";
/// Jobs go on when the turn that started them is stopped or cut off.
const WITHOUT_JOBS: &str = "below.kind <> 'job'";

/// Ask the messages that match, and all `beneath` them, to stop. One without a turn
/// ends at once. Returns those that had not been asked before, as they are now.
fn stop_on(
    conn: &Connection,
    top: &str,
    beneath: &str,
    value: impl ToSql,
    now: i64,
) -> Result<Vec<SessionMessage>> {
    let mut statement = conn.prepare(&format!(
        "WITH RECURSIVE tree (id) AS (
             SELECT id FROM session_messages WHERE {top}
             UNION
             SELECT below.id FROM session_messages AS below
             JOIN tree ON below.parent_id = tree.id AND {beneath}
         )
         SELECT * FROM session_messages
         WHERE id IN tree AND finished_ms IS NULL AND cancel_ms IS NULL
         ORDER BY created_ms, rowid"
    ))?;
    let rows = statement.query_map([value], |row| Ok(read_row(row)))?;
    let mut stopped: Vec<_> = rows
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .collect::<Result<_>>()?;
    questions::close_all_on(conn, &mut stopped, now)?;
    for message in &mut stopped {
        message.cancel_ms = Some(now);
        if message.state != SessionMessageState::Running {
            let (state, reason) = message
                .stopped()
                .unwrap_or((message.state, SessionMessage::CANCELLED));
            (message.state, message.reason) = (state, Some(reason.into()));
            (message.finished_ms, message.body) = (Some(now), None);
        }
        conn.execute(
            "UPDATE session_messages
             SET cancel_ms = ?2, state = ?3, reason = ?4, finished_ms = ?5, body = ?6
             WHERE id = ?1",
            params![
                message.id.to_string(),
                message.cancel_ms,
                message.state.as_str(),
                message.reason,
                message.finished_ms,
                message.body,
            ],
        )?;
    }
    // Only now is it known which of their senders stop as well.
    for message in stopped.iter().filter(|message| !message.state.is_open()) {
        helpers::owe_on(conn, message.id, now)?;
    }
    Ok(stopped)
}

/// End an open row, for good, and forget its request. Whoever sent it is owed the
/// result. What is still open beneath it stops, except for jobs, and is returned as by
/// [`SessionMessageStore::stop`].
pub(super) fn end_on(
    conn: &Connection,
    id: RequestId,
    state: SessionMessageState,
    reason: Option<&str>,
    result: Option<&str>,
    finished_ms: i64,
) -> Result<Vec<SessionMessage>> {
    let ended = conn.execute(
        "UPDATE session_messages
         SET state = ?2, reason = ?3, result = ?4, finished_ms = ?5, body = NULL
         WHERE id = ?1 AND finished_ms IS NULL",
        params![id.to_string(), state.as_str(), reason, result, finished_ms],
    )?;
    if ended == 0 {
        return Ok(Vec::new());
    }
    helpers::owe_on(conn, id, finished_ms)?;
    let top = "parent_id = ?1 AND kind <> 'job'";
    stop_on(conn, top, WITHOUT_JOBS, id.to_string(), finished_ms)
}

pub(super) fn parse_id(value: &str) -> Result<RequestId> {
    value
        .parse()
        .map_err(|_| RoomStoreError::Encode("invalid session message id".into()))
}

/// A row as the list of what needs a person shows it: no request, result or
/// settings.
fn no_text(mut message: SessionMessage) -> SessionMessage {
    message.result = None;
    message.body = None;
    message.settings = None;
    message
}

pub(super) fn read_row(row: &Row<'_>) -> Result<SessionMessage> {
    let id = |name: &str| {
        let id = row.get::<_, Option<String>>(name)?;
        id.map(|id| parse_id(&id)).transpose()
    };
    Ok(SessionMessage {
        id: parse_id(&row.get::<_, String>("id")?)?,
        body_hash: row.get("body_hash")?,
        from_label: row.get("from_label")?,
        to_session: id("to_session")?,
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
        kind: row.get("kind")?,
        from_session: id("from_session")?,
        from_turn: id("from_turn")?,
        parent_id: id("parent_id")?,
        origin: parse_id(&row.get::<_, String>("origin")?)?,
        depth: row.get("depth")?,
        deadline_ms: row.get("deadline_ms")?,
        not_before_ms: row.get("not_before_ms")?,
        reply: row.get("reply")?,
        settings: row.get("settings")?,
        woken: row.get("woken")?,
        about: id("about")?,
    })
}

/// The `session_messages` table in `rooms.db`, on a connection of its own.
///
/// `synchronous=FULL` here, unlike the Room connection: a caller that was told
/// its turn started must find the row again after a power cut.
pub struct SessionMessageStore {
    pub(super) conn: Connection,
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
        get_on(&self.conn, id)
    }

    pub(super) fn write(&self) -> Result<Transaction<'_>> {
        let behavior = TransactionBehavior::Immediate;
        Ok(Transaction::new_unchecked(&self.conn, behavior)?)
    }

    /// Queue a message, unless `limit` others already wait for its session. Its
    /// place in the chain follows from its parent. Fails if its id is taken.
    pub fn enqueue(&self, message: &SessionMessage, limit: u32) -> Result<Enqueued> {
        let tx = self.write()?;
        let enqueued = enqueue_on(&tx, message, limit)?;
        tx.commit()?;
        Ok(enqueued)
    }

    /// Stop what is past its deadline, end what waits for nothing any more, and tell what
    /// may start.
    pub fn due(&self, now: i64) -> Result<DueMessages> {
        let has_deadline = format!(
            "finished_ms IS NULL AND cancel_ms IS NULL AND NOT {}",
            questions::PAUSED
        );
        let deadline = || -> Result<Option<i64>> {
            let sql = format!("SELECT min(deadline_ms) FROM session_messages WHERE {has_deadline}");
            Ok(self.conn.query_row(&sql, [], |row| row.get(0))?)
        };
        let mut due = DueMessages {
            next_ms: deadline()?,
            ..DueMessages::default()
        };
        if due.next_ms.is_some_and(|deadline| deadline <= now) {
            let tx = self.write()?;
            let overdue = format!("{has_deadline} AND deadline_ms <= ?1");
            due.stopped = provider_waits::end_overdue_on(&tx, &overdue, now)?;
            due.stopped.extend(stop_on(&tx, &overdue, ALL, now, now)?);
            tx.commit()?;
            due.next_ms = deadline()?;
        }
        let waits = format!(
            "SELECT EXISTS (SELECT 1 FROM session_messages WHERE {})",
            helpers::WAITS_BENEATH
        );
        if self.conn.query_row(&waits, [], |row| row.get(0))? {
            let tx = self.write()?;
            due.ended = helpers::end_waiting_on(&tx, now)?;
            tx.commit()?;
        }
        let mut later = |at: i64| due.next_ms = Some(due.next_ms.map_or(at, |next| next.min(at)));
        for (session, at) in wakes::due_on(&self.conn)? {
            match at > now {
                true => later(at),
                false => due.wakes.push(session),
            }
        }
        let mut statement = self.conn.prepare(NEXT_OF_EACH_SESSION)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let not_before: Option<i64> = row.get("not_before_ms")?;
            match not_before.filter(|start| *start > now) {
                Some(start) => later(start),
                None => due.ready.push((
                    parse_id(&row.get::<_, String>("id")?)?,
                    parse_id(&row.get::<_, String>("to_session")?)?,
                )),
            }
        }
        Ok(due)
    }

    /// Rows whose turn has not ended, oldest first.
    pub fn running(&self) -> Result<Vec<SessionMessage>> {
        let mut statement = self.conn.prepare(
            "SELECT * FROM session_messages WHERE state = 'running' AND kind <> 'job'
             ORDER BY created_ms, id",
        )?;
        let rows = statement.query_map([], |row| Ok(read_row(row)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .collect()
    }

    /// The newest rows, optionally of one session, state or chain, without the
    /// requests and results. A chain is every row whose `origin` is that message,
    /// the first one included.
    pub fn list(
        &self,
        session: Option<SessionId>,
        state: Option<SessionMessageState>,
        limit: u32,
        origin: Option<RequestId>,
    ) -> Result<Vec<SessionMessage>> {
        let mut statement = self.conn.prepare(LIST)?;
        let session = session.map(|id| id.to_string());
        let state = state.map(SessionMessageState::as_str);
        let origin = origin.map(|id| id.to_string());
        let rows = statement.query_map(params![session, state, limit, origin], |row| {
            Ok(read_row(row))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .collect()
    }

    /// The newest rows that no session sent and that failed since `oldest_ms`.
    /// Without the requests and results, so a list may show them to anybody.
    pub fn unsent_failed(&self, oldest_ms: i64, limit: u32) -> Result<Vec<SessionMessage>> {
        let mut statement = self.conn.prepare(UNSENT_FAILED)?;
        let rows = statement.query_map(params![oldest_ms, limit], |row| Ok(read_row(row)))?;
        let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter().map(|row| row.map(no_text)).collect()
    }

    /// Ask messages to stop, and all beneath them. One without a turn ends at
    /// once. Returns those that had not been asked before, as they are now: the
    /// turns of the `running` ones are still to be told.
    pub fn stop(&self, which: StopMessages, now: i64) -> Result<Vec<SessionMessage>> {
        let (top, beneath, id) = match which {
            StopMessages::Message(id) => ("id = ?1 AND finished_ms IS NULL", ALL, id),
            StopMessages::Session(id) => (
                "to_session = ?1 AND finished_ms IS NULL AND state <> 'queued'",
                WITHOUT_JOBS,
                id,
            ),
            StopMessages::SessionOf(id) => (
                "to_session = (SELECT to_session FROM session_messages WHERE id = ?1)
                 AND finished_ms IS NULL AND state <> 'queued'",
                WITHOUT_JOBS,
                id,
            ),
            StopMessages::SessionWithJobs(id) => (
                "finished_ms IS NULL AND state <> 'queued'
                 AND (to_session = ?1 OR (kind = 'job' AND from_session = ?1))",
                ALL,
                id,
            ),
        };
        let tx = self.write()?;
        let stopped = stop_on(&tx, top, beneath, id.to_string(), now)?;
        wakes::stopped_on(&tx, which, now)?;
        tx.commit()?;
        Ok(stopped)
    }

    /// Start the turn of a queued row. It keeps its request only if a restart may
    /// `resume` it. False when it no longer waits.
    pub fn start(&self, id: RequestId, resume: bool, now: i64) -> Result<bool> {
        let started = self.conn.execute(
            "UPDATE session_messages
             SET state = 'running', started_ms = ?3, body = CASE WHEN ?2 THEN body END
             WHERE id = ?1 AND state = 'queued'",
            params![id.to_string(), resume, now],
        )?;
        Ok(started == 1)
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

    /// The turn of a row has ended like this. The row ends with it, as by
    /// [`Self::finish`], unless something beneath it is open: then it waits, also when
    /// the turn failed. One that was stopped or cut off waits for nothing.
    pub fn end_turn(
        &self,
        id: RequestId,
        state: SessionMessageState,
        reason: Option<&str>,
        result: Option<&str>,
        finished_ms: i64,
    ) -> Result<Vec<SessionMessage>> {
        use SessionMessageState::{Done, Failed};
        let tx = self.write()?;
        let may_wait = matches!(state, Done | Failed) && reason != Some(SessionMessage::DEADLINE);
        let waits = may_wait && helpers::wait_on(&tx, id, reason, result)?;
        let stopped = if waits {
            Vec::new()
        } else {
            let (state, reason) = match may_wait && helpers::has_unread_on(&tx, id)? {
                true => (Failed, Some(SessionMessage::WAKE_FAILED)),
                false => (state, reason),
            };
            end_on(&tx, id, state, reason, result, finished_ms)?
        };
        tx.commit()?;
        Ok(stopped)
    }

    /// Set the final state and the result of an open row in one update, and forget
    /// its request. The first outcome stays: a row that already ended is left
    /// alone. What is open beneath it stops, except for jobs, and is returned as by
    /// [`Self::stop`]. But one that waited for a provider and cannot go on now waits for
    /// what is open beneath it first.
    pub fn finish(
        &self,
        id: RequestId,
        state: SessionMessageState,
        reason: Option<&str>,
        result: Option<&str>,
        finished_ms: i64,
    ) -> Result<Vec<SessionMessage>> {
        let tx = self.write()?;
        let waited = get_on(&tx, id)?.is_some_and(|row| row.waits_for_provider());
        let stopped = match waited && helpers::wait_on(&tx, id, reason, result)? {
            true => Vec::new(),
            false => end_on(&tx, id, state, reason, result, finished_ms)?,
        };
        tx.commit()?;
        Ok(stopped)
    }

    /// Clear results that finished before `results_from`, unless a session still
    /// waits for them, and remove rows that finished before `rows_from`. A turn that
    /// has not ended keeps its row.
    /// Clears the request too, which an older daemon leaves on a row it ends.
    pub fn clean_up(&self, results_from: i64, rows_from: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM session_messages WHERE finished_ms < ?1",
            [rows_from],
        )?;
        self.conn
            .execute("DELETE FROM stopped_chats WHERE at_ms < ?1", [rows_from])?;
        self.conn.execute(
            "UPDATE session_messages SET result = NULL, body = NULL
             WHERE coalesce(result, body) IS NOT NULL AND finished_ms < ?1
               AND reply IS NOT 'owed'",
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

    pub(super) fn message(id: u128, state: SessionMessageState) -> SessionMessage {
        let session = SessionId::from_u128(9);
        SessionMessage {
            body_hash: "hash".into(),
            from_label: "test".into(),
            state,
            started_ms: Some(1_000),
            ..SessionMessage::new(RequestId::from_u128(id), Some(session), 1_000)
        }
    }

    /// A queued message for one of the sessions, sent at this time.
    pub(super) fn queued(id: u128, session: u128, created_ms: i64) -> SessionMessage {
        let (id, session) = (RequestId::from_u128(id), SessionId::from_u128(session));
        SessionMessage {
            body: Some("{}".into()),
            ..SessionMessage::new(id, Some(session), created_ms)
        }
    }

    pub(super) fn enqueue(store: &SessionMessageStore, row: &SessionMessage) {
        assert_eq!(store.enqueue(row, 16).unwrap(), Enqueued::Saved);
    }

    pub(super) fn row(store: &SessionMessageStore, id: u128) -> SessionMessage {
        store.get(RequestId::from_u128(id)).unwrap().unwrap()
    }

    fn state(store: &SessionMessageStore, id: u128) -> (SessionMessageState, Option<String>) {
        let row = row(store, id);
        (row.state, row.reason)
    }

    fn ids(rows: &[SessionMessage]) -> Vec<u128> {
        rows.iter().map(|row| row.id.as_u128()).collect()
    }

    fn ready(due: &DueMessages) -> Vec<u128> {
        due.ready.iter().map(|(id, _)| id.as_u128()).collect()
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
        let other = RequestId::from_u128(7);
        (row.from_session, row.from_turn) = (Some(other), Some(other));
        (row.parent_id, row.origin, row.depth) = (Some(other), other, 1);
        (row.deadline_ms, row.not_before_ms) = (Some(3_000), Some(4_000));
        (row.kind, row.reply) = ("note".into(), Some(SessionMessage::OWED.into()));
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
            SessionMessageState::Queued,
            SessionMessageState::Running,
            SessionMessageState::Waiting,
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
        // The third knew the request and the cancel, but no chains.
        older_store_keeps_working(&FIRST_DDL.replace(
            "finished_ms INTEGER",
            "finished_ms INTEGER, result TEXT, body TEXT, cancel_ms INTEGER",
        ));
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
    fn a_stop_is_noted_once_and_only_for_an_unfinished_turn() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let rows = [
            message(1, SessionMessageState::Running),
            message(2, SessionMessageState::Running),
            message(3, SessionMessageState::Running),
        ];
        for row in &rows {
            store.insert(row).unwrap();
        }
        let [mut asked, other, done] = rows;
        store
            .finish(done.id, SessionMessageState::Done, None, None, 4)
            .unwrap();
        let done = store.get(done.id).unwrap().unwrap();
        for (now, told) in [(5, vec![1]), (6, vec![])] {
            assert_eq!(
                ids(&store.stop(StopMessages::Message(asked.id), now).unwrap()),
                told
            );
            assert_eq!(store.stop(StopMessages::Message(done.id), now).unwrap(), []);
        }
        asked.cancel_ms = Some(5);
        for row in [asked, other, done] {
            assert_eq!(store.get(row.id).unwrap(), Some(row));
        }
    }

    #[test]
    fn a_message_takes_its_place_below_its_parent() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        store
            .insert(&message(1, SessionMessageState::Running))
            .unwrap();
        let below = |id, parent| SessionMessage {
            parent_id: Some(RequestId::from_u128(parent)),
            ..queued(id, id, 2_000)
        };
        enqueue(&store, &below(2, 1));
        enqueue(&store, &below(3, 2));
        let place = |id| {
            let row = row(&store, id);
            (row.origin.as_u128(), row.depth)
        };
        assert_eq!([place(1), place(2), place(3)], [(1, 0), (1, 1), (1, 2)]);
        assert!(store.enqueue(&below(3, 2), 16).is_err(), "the id is taken");

        // Nothing new appears below a message that is over or about to be.
        store
            .stop(StopMessages::Message(row(&store, 1).id), 5)
            .unwrap();
        for parent in [1, 2, 9] {
            let enqueued = store.enqueue(&below(4, parent), 16).unwrap();
            assert_eq!(enqueued, Enqueued::ParentEnded);
        }
        assert_eq!(store.get(RequestId::from_u128(4)).unwrap(), None);
    }

    #[test]
    fn only_so_many_messages_wait_for_one_session() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        for id in 1..=2 {
            assert_eq!(
                store.enqueue(&queued(id, 9, 1), 2).unwrap(),
                Enqueued::Saved
            );
        }
        let full = store.enqueue(&queued(3, 9, 1), 2).unwrap();
        assert_eq!(full, Enqueued::ReceiverFull);
        assert_eq!(store.get(RequestId::from_u128(3)).unwrap(), None);
        let other = store.enqueue(&queued(4, 8, 1), 2).unwrap();
        assert_eq!(other, Enqueued::Saved);
        // One that runs no longer waits.
        assert!(store.start(RequestId::from_u128(1), false, 5).unwrap());
        assert_eq!(store.enqueue(&queued(3, 9, 1), 2).unwrap(), Enqueued::Saved);
    }

    #[test]
    fn each_session_gets_its_oldest_message_when_it_has_nothing_else_to_do() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        // Of two rows of the same moment, the one added first is the older.
        for (id, session, created_ms) in [(1, 9, 20), (2, 9, 10), (3, 9, 10), (4, 8, 30)] {
            enqueue(&store, &queued(id, session, created_ms));
        }
        let due = || store.due(100).unwrap();
        assert_eq!(ready(&due()), [2, 4]);
        assert_eq!((due().stopped, due().next_ms), (Vec::new(), None));

        let id = RequestId::from_u128;
        assert!(store.start(id(2), false, 100).unwrap());
        assert_eq!(ready(&due()), [4], "the turn of 2 has the session");
        let beneath = SessionMessage {
            parent_id: Some(id(2)),
            to_session: Some(SessionId::from_u128(7)),
            ..message(5, SessionMessageState::Running)
        };
        store.insert(&beneath).unwrap();
        store
            .conn
            .execute_batch("UPDATE session_messages SET state = 'waiting' WHERE started_ms = 100")
            .unwrap();
        assert_eq!(ready(&due()), [4], "2 is still open");
        store
            .finish(id(2), SessionMessageState::Done, None, None, 101)
            .unwrap();
        assert_eq!(ready(&due()), [3, 4]);
    }

    #[test]
    fn a_message_starts_at_its_time_and_keeps_its_place_until_then() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let later = SessionMessage {
            not_before_ms: Some(500),
            ..queued(1, 9, 10)
        };
        enqueue(&store, &later);
        enqueue(&store, &queued(2, 9, 20));
        let due = store.due(499).unwrap();
        assert_eq!((ready(&due), due.next_ms), (vec![], Some(500)));
        let due = store.due(500).unwrap();
        assert_eq!((ready(&due), due.next_ms), (vec![1], None));
        // The nearest of all times counts.
        let sooner = SessionMessage {
            deadline_ms: Some(300),
            ..queued(3, 8, 10)
        };
        enqueue(&store, &sooner);
        assert_eq!(store.due(100).unwrap().next_ms, Some(300));
    }

    #[test]
    fn a_started_message_keeps_its_request_only_for_a_restart() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        for (id, resume, body) in [(1, true, Some("{}")), (2, false, None)] {
            let sent = queued(id, id, 10);
            enqueue(&store, &sent);
            assert!(store.start(sent.id, resume, 50).unwrap());
            assert!(!store.start(sent.id, resume, 60).unwrap(), "it has started");
            let started = SessionMessage {
                state: SessionMessageState::Running,
                started_ms: Some(50),
                body: body.map(Into::into),
                ..sent
            };
            assert_eq!(row(&store, id), started);
        }
    }

    #[test]
    fn a_deadline_ends_what_waits_and_stops_what_runs() {
        use SessionMessageState::{Failed, Queued, Running, Waiting};
        let store = SessionMessageStore::open_in_memory().unwrap();
        for (id, state, deadline_ms) in [
            (1, Queued, 100),
            (2, Running, 100),
            (3, Waiting, 100),
            (4, Queued, 101),
        ] {
            let mut row = queued(id, id, 10);
            (row.state, row.deadline_ms) = (state, Some(deadline_ms));
            store.insert(&row).unwrap();
        }
        // 3 waits for this one.
        let beneath = SessionMessage {
            parent_id: Some(RequestId::from_u128(3)),
            ..message(5, Running)
        };
        store.insert(&beneath).unwrap();
        let due = store.due(99).unwrap();
        assert_eq!((due.stopped, due.next_ms), (Vec::new(), Some(100)));
        let due = store.due(100).unwrap();
        assert_eq!(ids(&due.stopped), [1, 2, 3, 5]);
        assert_eq!((ready(&due), due.next_ms), (vec![4], Some(101)));
        let late = (Failed, Some(SessionMessage::DEADLINE.to_owned()));
        assert_eq!([state(&store, 1), state(&store, 3)], [late.clone(), late]);
        assert_eq!(row(&store, 1).finished_ms, Some(100));
        // The turn of this one is still to be told, and is not told twice.
        let running = row(&store, 2);
        assert_eq!((running.state, running.cancel_ms), (Running, Some(100)));
        assert_eq!(running.stopped(), Some((Failed, SessionMessage::DEADLINE)));
        assert_eq!(store.due(100).unwrap().stopped, []);
    }

    /// The version before knows nothing of what is beneath a message.
    #[test]
    fn opening_the_store_stops_what_an_older_ocean_left_beneath_an_ended_message() {
        use SessionMessageState::{Cancelled, Queued, Running};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let store = SessionMessageStore::open(&path).unwrap();
        let ends = [
            ("interrupted", "unknown_outcome", Cancelled),
            ("cancelled", "cancelled", Cancelled),
            ("failed", "deadline", Cancelled),
            ("failed", "error", Queued),
            ("done", "completed", Queued),
        ];
        for (parent, (state, reason, _)) in (1..).zip(ends) {
            store.insert(&queued(parent, parent, 10)).unwrap();
            // The daemon decides about a running one when it starts.
            let (child, grandchild, running) = (parent + 10, parent + 20, parent + 30);
            for (id, above, state) in [
                (child, parent, Queued),
                (grandchild, child, Queued),
                (running, child, Running),
            ] {
                let mut row = queued(id, id, 20);
                (row.state, row.parent_id) = (state, Some(RequestId::from_u128(above)));
                store.insert(&row).unwrap();
            }
            let parent = RequestId::from_u128(parent).to_string();
            let end = "UPDATE session_messages SET state = ?2, reason = ?3, finished_ms = 30 WHERE id = ?1";
            store
                .conn
                .execute(end, params![parent, state, reason])
                .unwrap();
        }
        drop(store);

        let store = SessionMessageStore::open(&path).unwrap();
        for (parent, (ending, reason, expected)) in (1..).zip(ends) {
            for id in [parent + 10, parent + 20] {
                assert_eq!(state(&store, id).0, expected, "{ending}, {reason}");
            }
            let running = row(&store, parent + 30);
            assert_eq!(running.state, Running, "{ending}, {reason}");
            assert_eq!(running.cancel_ms.is_some(), expected == Cancelled);
        }
    }

    #[test]
    fn a_stop_reaches_everything_beneath_and_nothing_else() {
        use SessionMessageState::{Cancelled, Done, Failed, Interrupted, Queued, Running, Waiting};
        // 1 has 2 and 3 below it, 3 has 4, and 4 has 5. 6 waits for the session
        // of 1, and 7 has nothing to do with any of them.
        let tree = || {
            let store = SessionMessageStore::open_in_memory().unwrap();
            for (id, session, parent, state) in [
                (1, 1, None, Waiting),
                (2, 2, Some(1), Queued),
                (3, 3, Some(1), Running),
                (4, 4, Some(3), Waiting),
                (5, 5, Some(4), Running),
                (6, 1, None, Queued),
                (7, 7, None, Running),
            ] {
                let mut row = queued(id, session, 10);
                (row.state, row.parent_id) = (state, parent.map(RequestId::from_u128));
                store.insert(&row).unwrap();
            }
            store
        };
        let id = RequestId::from_u128;
        let after = |store: &SessionMessageStore| {
            (1..=7)
                .map(|id| {
                    let row = row(store, id);
                    (row.state, row.cancel_ms.is_some())
                })
                .collect::<Vec<_>>()
        };
        let whole_tree = [
            (Cancelled, true),
            (Cancelled, true),
            (Running, true),
            (Cancelled, true),
            (Running, true),
            (Queued, false),
            (Running, false),
        ];
        for which in [
            StopMessages::Message(id(1)),
            StopMessages::Session(id(1)),
            StopMessages::SessionOf(id(6)),
        ] {
            let store = tree();
            assert_eq!(ids(&store.stop(which, 50).unwrap()), [1, 2, 3, 4, 5]);
            assert_eq!(after(&store), whole_tree, "{which:?}");
            assert_eq!(row(&store, 1).body, None);
            let before = after(&store);
            assert_eq!(store.stop(which, 60).unwrap(), []);
            assert_eq!(after(&store), before);
        }

        // Nothing goes on beneath a message that has ended.
        for (state, reason) in [
            (Cancelled, Some(SessionMessage::CANCELLED)),
            (Interrupted, None),
            (Failed, Some("error")),
            (Done, None),
        ] {
            let store = tree();
            let stopped = store.finish(id(3), state, reason, None, 50).unwrap();
            assert_eq!(ids(&stopped), [4, 5], "{state:?} {reason:?}");
            let again = store.finish(id(3), Cancelled, None, None, 60).unwrap();
            assert_eq!(again, [], "it has ended");
        }
    }

    #[test]
    fn what_there_is_to_do_is_found_without_reading_the_table() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let mut explain = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {NEXT_OF_EACH_SESSION}"))
            .unwrap();
        let plan = explain.query_map([], |step| step.get::<_, String>("detail"));
        let plan: Vec<String> = plan.unwrap().collect::<rusqlite::Result<_>>().unwrap();
        for step in plan
            .iter()
            .filter(|step| step.contains(" next") || step.contains(" other"))
        {
            assert!(step.contains("session_messages_unfinished"), "{plan:?}");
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
        store.stop(StopMessages::Message(cancelled.id), 5).unwrap();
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
        let chain = |session: Option<u128>, state, limit, origin: Option<u128>| -> Vec<u128> {
            let rows = store.list(
                session.map(SessionId::from_u128),
                state,
                limit,
                origin.map(RequestId::from_u128),
            );
            let rows = rows.unwrap();
            assert!(rows
                .iter()
                .all(|row| (&row.result, &row.body) == (&None, &None)));
            rows.iter().map(|row| row.id.as_u128()).collect()
        };
        use SessionMessageState::{Done, Failed, Running};
        let list = |session, state, limit| chain(session, state, limit, None);
        // Of two rows of the same moment, the one added later is the newer.
        assert_eq!(list(None, None, 10), [4, 2, 3, 1]);
        assert_eq!(list(None, None, 3), [4, 2, 3]);
        assert_eq!(list(None, None, 0), []);
        assert_eq!(list(Some(9), None, 10), [2, 1]);
        assert_eq!(list(None, Some(Running), 10), [4, 2, 3]);
        assert_eq!(list(Some(9), Some(Done), 10), [1]);
        assert_eq!(list(Some(8), Some(Failed), 10), []);
        assert_eq!(list(Some(7), None, 10), []);
        // A chain is its first message and all beneath it, newest first, and
        // combines with the other filters and the limit.
        let mut beneath = message(5, SessionMessageState::Running);
        beneath.to_session = Some(SessionId::from_u128(8));
        beneath.origin = RequestId::from_u128(1);
        beneath.depth = 1;
        store.insert(&beneath).unwrap();
        let mut other = message(6, SessionMessageState::Failed);
        other.to_session = Some(SessionId::from_u128(8));
        other.origin = RequestId::from_u128(9);
        other.depth = 1;
        store.insert(&other).unwrap();
        assert_eq!(chain(None, None, 10, Some(1)), [5, 1]);
        assert_eq!(chain(None, None, 10, Some(9)), [6]);
        assert_eq!(chain(None, None, 1, Some(1)), [5]);
        assert_eq!(chain(None, Some(Running), 10, Some(1)), [5]);
        assert_eq!(chain(Some(8), None, 10, Some(1)), [5]);
        assert_eq!(chain(Some(9), None, 10, Some(1)), [1]);
        assert_eq!(chain(None, None, 10, Some(7)), []);
    }

    #[test]
    fn the_list_does_not_sort_the_table() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let mut explain = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {LIST}"))
            .unwrap();
        let none = None::<&str>;
        let plan = explain.query_map(params![none, none, 200, none], |step| step.get("detail"));
        let plan: Vec<String> = plan.unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(
            plan,
            ["SCAN session_messages USING INDEX session_messages_created"]
        );
    }

    #[test]
    fn what_no_session_sent_and_failed_is_found_without_reading_the_table() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let mut explain = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {UNSENT_FAILED}"))
            .unwrap();
        let plan = explain.query_map(params![0_i64, 200_u32], |step| {
            step.get::<_, String>("detail")
        });
        let plan: Vec<String> = plan.unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(
            plan,
            ["SEARCH session_messages USING INDEX session_messages_unsent_failed (finished_ms>?)"]
        );
    }

    #[test]
    fn the_unsent_that_failed_are_listed_newest_first_without_their_texts() {
        use SessionMessageState::{Cancelled, Done, Failed};
        let store = SessionMessageStore::open_in_memory().unwrap();
        // 1: sent by a session, 2: ended well, 3: cancelled, 4: a job.
        let sent = SessionMessage {
            from_session: Some(SessionId::from_u128(9)),
            ..message(1, Failed)
        };
        store.insert(&sent).unwrap();
        store
            .finish(sent.id, Failed, Some("deadline"), Some("{}"), 1_001)
            .unwrap();
        for (id, state) in [
            (2, Done),
            (3, Cancelled),
            (4, Failed),
            (6, Failed),
            (7, Failed),
        ] {
            let mut row = message(id, state);
            row.to_session = None;
            row.from_label = "grokbot".into();
            if id == 4 {
                row.kind = SessionMessage::JOB.into();
            }
            row.settings = Some("{}".into());
            store.insert(&row).unwrap();
            store
                .finish(
                    row.id,
                    state,
                    Some("deadline"),
                    Some("{}"),
                    1_000 + id as i64,
                )
                .unwrap();
        }
        let listed = |oldest_ms: i64, limit: u32| {
            store
                .unsent_failed(oldest_ms, limit)
                .unwrap()
                .into_iter()
                .map(|row| (row.id.as_u128(), row.reason.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            listed(0, 10),
            [(7, Some("deadline".into())), (6, Some("deadline".into()))]
        );
        // Row 6 ended at 1006, which is older than this.
        assert_eq!(listed(1_007, 10), [(7, Some("deadline".into()))]);
        assert_eq!(listed(0, 1), [(7, Some("deadline".into()))]);
        assert_eq!(listed(2_000, 10), []);
        let row = store.unsent_failed(0, 10).unwrap().remove(0);
        assert_eq!(
            (&row.result, &row.body, &row.settings),
            (&None, &None, &None)
        );
        assert_eq!(row.from_label, "grokbot");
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

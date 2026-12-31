//! One row per command that a turn runs as a job. A job that goes on after its call
//! has a row in `session_messages` too, with the same id: there it is something that
//! its chat waits for. What a chat waits for without a command is a job from the start.

use ocean_core::{RequestId, SessionId};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};

use super::{
    session_messages::{get_on, insert_on, parse_id},
    wakes, Result, RoomStoreError, SessionMessage, SessionMessageState, SessionMessageStore,
};

const DDL: &str = "
    CREATE TABLE IF NOT EXISTS jobs (
        number      INTEGER PRIMARY KEY AUTOINCREMENT,
        id          TEXT NOT NULL UNIQUE,
        session     TEXT NOT NULL,
        turn        TEXT NOT NULL,
        call        TEXT NOT NULL,
        message     TEXT,
        device      TEXT,
        command     TEXT NOT NULL,
        folder      TEXT NOT NULL,
        state       TEXT NOT NULL,
        exit        INTEGER,
        started_ms  INTEGER NOT NULL,
        finished_ms INTEGER,
        told        INTEGER NOT NULL DEFAULT 0, -- the chat knows that it goes on
        wait        TEXT
    );
    CREATE INDEX IF NOT EXISTS jobs_session ON jobs (session);
    CREATE INDEX IF NOT EXISTS jobs_running ON jobs (session) WHERE state = 'running';
";

/// Create the table, or add what an earlier version of it did not have.
pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(DDL)?;
    let has_waits: bool = tx.query_row(
        "SELECT count(*) FROM pragma_table_info('jobs') WHERE name = 'wait'",
        [],
        |row| row.get(0),
    )?;
    if !has_waits {
        tx.execute("ALTER TABLE jobs ADD COLUMN wait TEXT", [])?;
    }
    Ok(())
}

/// Every job with whether it has gone to the background.
const JOBS: &str = "
    SELECT jobs.*, EXISTS (
        SELECT 1 FROM session_messages WHERE session_messages.id = jobs.id
    ) AS background FROM jobs
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Running,
    Ended,
    Stopped,
    /// Its runner is gone and left no word.
    Lost,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Ended => "ended",
            Self::Stopped => "stopped",
            Self::Lost => "lost",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        let states = [Self::Running, Self::Ended, Self::Stopped, Self::Lost];
        let state = states.into_iter().find(|state| state.as_str() == value);
        state.ok_or_else(|| RoomStoreError::Encode(format!("unknown job state: {value}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// What people and models call it. Never given out twice.
    pub number: i64,
    pub id: RequestId,
    pub session: SessionId,
    pub turn: RequestId,
    /// The tool call that started it.
    pub call: String,
    /// The message that the turn worked on.
    pub message: Option<RequestId>,
    /// The connected device that the turn came from.
    pub device: Option<String>,
    pub command: String,
    /// Where the command runs.
    pub folder: String,
    pub state: JobState,
    /// The exit code of its shell.
    pub exit: Option<i32>,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    /// Whether its call is over and it goes on, or went on, without it.
    pub background: bool,
    /// Set when it is no command. Then the chat waits for something, and this is JSON of
    /// the daemon that says for what. An older Ocean, which finds nothing that runs, tells
    /// the chat that the job is lost.
    pub wait: Option<String>,
}

/// How a job ended.
pub struct JobEnd {
    pub state: JobState,
    pub exit: Option<i32>,
    pub finished_ms: i64,
    /// The same for its message.
    pub message_state: SessionMessageState,
    pub reason: Option<&'static str>,
    pub result: String,
}

/// What a chat has not been told yet.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct JobNews {
    /// The jobs that ended, oldest first, with how they did and their results.
    pub ended: Vec<SessionMessage>,
    /// The jobs that still run and whose call never said so, because a restart cut it
    /// off.
    pub cut_off: Vec<Job>,
}

fn read(row: &Row<'_>) -> Result<Job> {
    let id = |name: &str| parse_id(&row.get::<_, String>(name)?);
    let message: Option<String> = row.get("message")?;
    Ok(Job {
        number: row.get("number")?,
        id: id("id")?,
        session: id("session")?,
        turn: id("turn")?,
        call: row.get("call")?,
        message: message.map(|id| parse_id(&id)).transpose()?,
        device: row.get("device")?,
        command: row.get("command")?,
        folder: row.get("folder")?,
        state: JobState::parse(&row.get::<_, String>("state")?)?,
        exit: row.get("exit")?,
        started_ms: row.get("started_ms")?,
        finished_ms: row.get("finished_ms")?,
        background: row.get("background")?,
        wait: row.get("wait")?,
    })
}

/// Give a job its message. Returns whether the job is to stop at once, because the
/// message that its turn worked on was stopped.
fn detach(tx: &Transaction<'_>, job: &Job) -> Result<bool> {
    let parent = match job.message {
        Some(id) => get_on(tx, id)?,
        None => None,
    };
    let cancel_ms = parent.as_ref().and_then(|parent| parent.cancel_ms);
    let mut message = SessionMessage {
        kind: SessionMessage::JOB.into(),
        from_label: SessionMessage::JOB.into(),
        state: SessionMessageState::Running,
        started_ms: Some(job.started_ms),
        from_session: Some(job.session),
        from_turn: Some(job.turn),
        cancel_ms,
        ..SessionMessage::new(job.id, None, job.started_ms)
    };
    if let Some(parent) = parent {
        message.parent_id = Some(parent.id);
        (message.origin, message.depth) = (parent.origin, parent.depth + 1);
    }
    insert_on(tx, &message)?;
    Ok(cancel_ms.is_some())
}

fn job_on(conn: &Connection, by: &str, value: impl rusqlite::ToSql) -> Result<Option<Job>> {
    conn.prepare(&format!("{JOBS} WHERE jobs.{by} = ?1"))?
        .query_row([value], |row| Ok(read(row)))
        .optional()?
        .transpose()
}

impl SessionMessageStore {
    /// Save a job before it starts, and give it its number. `None` when `limit` jobs
    /// of its chat run in the background.
    pub fn create_job(&self, job: &Job, limit: u32) -> Result<Option<i64>> {
        let session = job.session.to_string();
        let tx = self.write()?;
        let running: u32 = tx.query_row(
            "SELECT count(*) FROM jobs JOIN session_messages USING (id)
             WHERE session = ?1 AND jobs.state = 'running'",
            [&session],
            |row| row.get(0),
        )?;
        if running >= limit {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO jobs
             (id, session, turn, call, message, device, command, folder, state, started_ms, wait)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                job.id.to_string(),
                session,
                job.turn.to_string(),
                job.call,
                job.message.map(|id| id.to_string()),
                job.device,
                job.command,
                job.folder,
                job.state.as_str(),
                job.started_ms,
                job.wait,
            ],
        )?;
        let number = tx.last_insert_rowid();
        tx.commit()?;
        Ok(Some(number))
    }

    pub fn job(&self, number: i64) -> Result<Option<Job>> {
        job_on(&self.conn, "number", number)
    }

    /// The newest jobs, of one chat if asked.
    pub fn jobs(&self, session: Option<SessionId>, limit: u32) -> Result<Vec<Job>> {
        self.select_jobs(
            "WHERE (?1 IS NULL OR session = ?1) ORDER BY number DESC LIMIT ?2",
            params![session.map(|id| id.to_string()), limit],
        )
    }

    /// The jobs that no Ocean has seen end, oldest first.
    pub fn running_jobs(&self) -> Result<Vec<Job>> {
        self.select_jobs("WHERE state = 'running' ORDER BY number", [])
    }

    fn select_jobs(&self, which: &str, values: impl rusqlite::Params) -> Result<Vec<Job>> {
        let mut statement = self.conn.prepare(&format!("{JOBS} {which}"))?;
        let rows = statement.query_map(values, |row| Ok(read(row)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .collect()
    }

    /// The call of a job is over, and the job goes on: from now on its result is
    /// owed to its chat. Returns whether the job is to stop at once.
    pub fn detach_job(&self, id: RequestId) -> Result<bool> {
        let tx = self.write()?;
        let Some(job) = job_on(&tx, "id", id.to_string())? else {
            return Err(RoomStoreError::Encode(format!("no job {id}")));
        };
        let stop = detach(&tx, &job)?;
        tx.commit()?;
        Ok(stop)
    }

    /// Make good what an older Ocean did on this file, each once. One that knows no jobs
    /// takes the message of a running job for a turn that was cut off, and ends it with any
    /// stop of the message above: open those again. One that knows no wakes saves the end of
    /// a job and leaves its chat idle: plan the wake, unless that was [long
    /// ago](wakes::WAKES_FOR_MS) or somebody has stopped the chat there.
    pub fn catch_up_jobs(&self, now: i64) -> Result<()> {
        let tx = self.write()?;
        tx.execute(
            "UPDATE session_messages
             SET state = 'running', reason = NULL, finished_ms = NULL, cancel_ms = NULL
             WHERE finished_ms IS NOT NULL
               AND id IN (SELECT id FROM jobs WHERE state = 'running')",
            [],
        )?;
        let ended = tx
            .prepare(
                "SELECT id FROM jobs WHERE told = 1 AND state <> 'running' AND finished_ms > ?1
                 AND (SELECT state FROM session_messages WHERE to_session = jobs.session AND kind <> 'note'
                      ORDER BY created_ms DESC, rowid DESC LIMIT 1) IS NOT 'cancelled'",
            )?
            .query_map([now - wakes::WAKES_FOR_MS], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        for id in ended {
            wakes::plan_on(&tx, parse_id(&id)?, now)?;
        }
        tx.execute("UPDATE jobs SET told = 0 WHERE state <> 'running'", [])?;
        tx.commit()?;
        Ok(())
    }

    /// Save how a job in the background ended, and that its chat is owed the result. A
    /// chat that knows of the job is woken for it.
    pub fn finish_job(&self, job: RequestId, end: &JobEnd, now: i64) -> Result<()> {
        let id = job.to_string();
        let tx = self.write()?;
        tx.execute(
            "UPDATE jobs SET state = ?2, exit = ?3, finished_ms = ?4
             WHERE id = ?1 AND state = 'running'",
            params![id, end.state.as_str(), end.exit, end.finished_ms],
        )?;
        tx.execute(
            "UPDATE session_messages
             SET state = ?2, reason = ?3, result = ?4, finished_ms = ?5, reply = 'owed'
             WHERE id = ?1 AND kind = 'job' AND reply IS NULL",
            params![
                id,
                end.message_state.as_str(),
                end.reason,
                end.result,
                end.finished_ms
            ],
        )?;
        // Only an Ocean that plans no wakes leaves it on a job that has ended.
        let told = "UPDATE jobs SET told = 0 WHERE id = ?1 AND told = 1";
        if tx.execute(told, [&id])? == 1 {
            wakes::plan_on(&tx, job, now)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Forget a job. Its folder is gone.
    pub fn delete_job(&self, id: RequestId) -> Result<()> {
        self.conn
            .execute("DELETE FROM jobs WHERE id = ?1", [id.to_string()])?;
        Ok(())
    }

    /// Forget a job of which its chat has nothing to hear.
    pub fn forget_job(&self, id: RequestId) -> Result<()> {
        let tx = self.write()?;
        for table in ["jobs", "session_messages"] {
            let sql = format!("DELETE FROM {table} WHERE id = ?1");
            tx.execute(&sql, [id.to_string()])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn job_news(&self, session: SessionId) -> Result<JobNews> {
        let mut owed = self.conn.prepare(
            "SELECT id FROM session_messages
             WHERE from_session = ?1 AND reply = 'owed' AND reply_turn IS NULL
               AND kind = 'job'
             ORDER BY finished_ms, rowid",
        )?;
        let owed = owed.query_map([session.to_string()], |row| row.get::<_, String>(0))?;
        let owed = owed.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut ended = Vec::new();
        for id in owed {
            ended.extend(get_on(&self.conn, parse_id(&id)?)?);
        }
        let cut_off = self.select_jobs(
            "WHERE session = ?1 AND state = 'running' AND told = 0 AND background
             ORDER BY number",
            [session.to_string()],
        )?;
        Ok(JobNews { ended, cut_off })
    }

    /// The session file has the results of some jobs, from this turn, and says that
    /// others run. One of those can have ended meanwhile, and then its result is still
    /// owed. A result is owed until a model has read it ([`Self::answered`]).
    pub fn told_about_jobs(
        &self,
        turn: RequestId,
        results: &[RequestId],
        running: &[RequestId],
        now: i64,
    ) -> Result<()> {
        let tx = self.write()?;
        for id in results {
            wakes::carried_on(&tx, *id, turn, now)?;
        }
        for id in running {
            let told = "UPDATE jobs SET told = (state = 'running') WHERE id = ?1";
            tx.execute(told, [id.to_string()])?;
            wakes::plan_on(&tx, *id, now)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The jobs that ended before this moment.
    pub fn old_jobs(&self, before_ms: i64) -> Result<Vec<Job>> {
        self.select_jobs("WHERE finished_ms < ?1", [before_ms])
    }

    /// Those of [`old_jobs`](Self::old_jobs) whose results their chats have read.
    pub fn read_jobs(&self, before_ms: i64) -> Result<Vec<Job>> {
        self.select_jobs(
            "WHERE finished_ms < ?1
             AND id NOT IN (SELECT id FROM session_messages WHERE reply = 'owed')",
            [before_ms],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StopMessages, WakeTurn};

    const CHAT: SessionId = SessionId::from_u128(9);
    const TURN: RequestId = RequestId::from_u128(7);

    fn new(id: u128, message: Option<u128>) -> Job {
        Job {
            number: 0,
            id: RequestId::from_u128(id),
            session: CHAT,
            turn: RequestId::from_u128(7),
            call: format!("call-{id}"),
            message: message.map(RequestId::from_u128),
            device: None,
            command: "make".into(),
            folder: "/project".into(),
            state: JobState::Running,
            exit: None,
            started_ms: 1_000,
            finished_ms: None,
            background: false,
            wait: None,
        }
    }

    fn create(store: &SessionMessageStore, id: u128, message: Option<u128>) -> Job {
        let mut job = new(id, message);
        job.number = store.create_job(&job, 64).unwrap().unwrap();
        job
    }

    fn end(state: JobState) -> JobEnd {
        JobEnd {
            state,
            exit: Some(3),
            finished_ms: 2_000,
            message_state: SessionMessageState::Done,
            reason: None,
            result: r#"{"text":"built"}"#.into(),
        }
    }

    fn ended(news: &JobNews) -> Vec<u128> {
        news.ended.iter().map(|row| row.id.as_u128()).collect()
    }

    #[test]
    fn a_job_is_owed_to_its_chat_once_it_goes_on_and_until_that_is_told() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let store = SessionMessageStore::open(&path).unwrap();
        let mut job = create(&store, 1, None);
        assert_eq!(store.job(job.number).unwrap(), Some(job.clone()));
        assert_eq!(store.job_news(CHAT).unwrap(), JobNews::default());
        assert_eq!(store.get(job.id).unwrap(), None);

        assert!(!store.detach_job(job.id).unwrap());
        job.background = true;
        assert_eq!(store.running_jobs().unwrap(), [job.clone()]);
        // A turn that waits for its session is not held up, and a restart does not
        // take the job for a turn.
        assert_eq!(store.running().unwrap(), []);
        assert_eq!(store.list(None, None, 10, None).unwrap(), []);
        store
            .finish_job(job.id, &end(JobState::Ended), 3_000)
            .unwrap();
        store
            .finish_job(job.id, &end(JobState::Lost), 3_000)
            .unwrap();
        drop(store);

        let store = SessionMessageStore::open(&path).unwrap();
        let saved = store.job(job.number).unwrap().unwrap();
        assert_eq!((saved.state, saved.exit), (JobState::Ended, Some(3)));
        assert_eq!(store.jobs(Some(CHAT), 10).unwrap(), [saved]);
        let news = store.job_news(CHAT).unwrap();
        assert_eq!(ended(&news), [1]);
        assert_eq!(store.old_jobs(3_000).unwrap().len(), 1);
        assert_eq!(store.read_jobs(3_000).unwrap(), []);
        assert_eq!(news.ended[0].result.as_deref(), Some(r#"{"text":"built"}"#));
        assert_eq!(
            store.job_news(SessionId::from_u128(8)).unwrap(),
            JobNews::default()
        );
        // A result that nobody has read is not cleaned up.
        store.clean_up(3_000, 0).unwrap();
        assert_eq!(store.job_news(CHAT).unwrap(), news);
        store.told_about_jobs(TURN, &[job.id], &[], 3_000).unwrap();
        assert_eq!(store.job_news(CHAT).unwrap(), JobNews::default());
        store.clean_up(3_000, 0).unwrap();
        let row = store.get(job.id).unwrap().unwrap();
        assert!(row.result.is_some(), "no model has answered yet");
        store.answered(CHAT, TURN).unwrap();
        store.clean_up(3_000, 0).unwrap();
        assert_eq!(store.get(job.id).unwrap().unwrap().result, None);

        assert_eq!(store.old_jobs(2_000).unwrap(), []);
        assert_eq!(store.old_jobs(2_001).unwrap().len(), 1);
        assert_eq!(store.read_jobs(2_000).unwrap(), []);
        assert_eq!(store.read_jobs(2_001).unwrap().len(), 1);
        store.delete_job(job.id).unwrap();
        assert!(
            create(&store, 2, None).number > job.number,
            "a number is given out once"
        );
    }

    #[test]
    fn a_table_from_before_waits_keeps_its_jobs_and_takes_waits() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let store = SessionMessageStore::open(&path).unwrap();
        let job = create(&store, 1, None);
        let older = "ALTER TABLE jobs DROP COLUMN wait";
        store.conn.execute(older, []).unwrap();
        drop(store);

        let store = SessionMessageStore::open(&path).unwrap();
        assert_eq!(store.job(job.number).unwrap(), Some(job));
        let mut wait = Job {
            wait: Some("{}".into()),
            ..new(2, None)
        };
        wait.number = store.create_job(&wait, 64).unwrap().unwrap();
        assert_eq!(store.job(wait.number).unwrap(), Some(wait));
    }

    /// An update was taken back while a job ran, and came again. The chat is woken for the
    /// job all the same, and only once.
    #[test]
    fn a_job_that_an_older_ocean_took_for_a_turn_is_open_again() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let jobs = [1, 2].map(|id| create(&store, id, None));
        for job in &jobs {
            store.detach_job(job.id).unwrap();
            store.told_about_jobs(TURN, &[], &[job.id], 1_100).unwrap();
        }
        let [job, stopped] = jobs;
        store
            .finish_job(stopped.id, &end(JobState::Stopped), 1_200)
            .unwrap();
        store
            .told_about_jobs(TURN, &[stopped.id], &[], 1_200)
            .unwrap();
        store.answered(CHAT, TURN).unwrap();
        let ended = store.get(stopped.id).unwrap();

        let cut_off = SessionMessageState::Interrupted;
        store.finish(job.id, cut_off, None, None, 1_500).unwrap();
        store.catch_up_jobs(1_600).unwrap();
        assert_eq!(store.get(stopped.id).unwrap(), ended);
        assert_eq!(store.running().unwrap(), [], "it is no turn");
        assert!(store.due(i64::MAX).unwrap().wakes.is_empty());
        store
            .finish_job(job.id, &end(JobState::Ended), 3_000)
            .unwrap();
        let news = store.job_news(CHAT).unwrap();
        assert_eq!(self::ended(&news), [1]);
        assert_eq!(news.ended[0].state, SessionMessageState::Done);
        assert_eq!(news.ended[0].result.as_deref(), Some(r#"{"text":"built"}"#));

        let wake = WakeTurn {
            id: RequestId::from_u128(8),
            task: None,
            hears_jobs: true,
        };
        assert!(store.begin_wake(CHAT, wake, 6_000).unwrap().is_some());
        store
            .told_about_jobs(wake.id, &[job.id], &[], 6_000)
            .unwrap();
        store.answered(CHAT, wake.id).unwrap();
        // The next start finds nothing to open again.
        store.catch_up_jobs(6_500).unwrap();
        assert_eq!(store.due(i64::MAX).unwrap(), Default::default());
    }

    /// It knows jobs and no wakes: the result is owed, and nobody goes on with it.
    #[test]
    fn a_job_that_ended_under_an_older_ocean_wakes_its_chat_once() {
        let older = |store: &SessionMessageStore, job: &Job| {
            let id = job.id.to_string();
            for update in [
                "UPDATE jobs SET state = 'ended', exit = 0, finished_ms = 2000 WHERE id = ?1",
                "UPDATE session_messages SET state = 'done', result = '{}', finished_ms = 2000,
                 reply = 'owed' WHERE id = ?1 AND kind = 'job' AND reply IS NULL",
            ] {
                assert_eq!(store.conn.execute(update, [&id]).unwrap(), 1);
            }
        };
        let turn = |id, state| SessionMessage {
            state,
            finished_ms: Some(1_500),
            ..SessionMessage::new(RequestId::from_u128(id), Some(CHAT), id as i64)
        };
        use SessionMessageState::{Cancelled, Done};
        let late = 2_000 + wakes::WAKES_FOR_MS;
        for (knows, turns, now, wakes) in [
            (true, [Cancelled, Done], 3_000, 1),
            (true, [Done, Cancelled], 3_000, 0),
            (true, [Done, Done], late, 0),
            // Its session file does not say yet that the job goes on.
            (false, [Done, Done], 3_000, 0),
        ] {
            let store = SessionMessageStore::open_in_memory().unwrap();
            for (id, state) in (5..).zip(turns) {
                store.insert(&turn(id, state)).unwrap();
            }
            let job = create(&store, 1, None);
            store.detach_job(job.id).unwrap();
            if knows {
                store.told_about_jobs(TURN, &[], &[job.id], 1_100).unwrap();
            }
            older(&store, &job);
            store.catch_up_jobs(now).unwrap();
            assert_eq!(store.due(i64::MAX).unwrap().wakes.len(), wakes);
            assert_eq!(ended(&store.job_news(CHAT).unwrap()), [1]);
            // What the chat is not woken for now stays for its next turn.
            store.let_rest(CHAT).unwrap();
            store.catch_up_jobs(now).unwrap();
            assert!(store.due(i64::MAX).unwrap().wakes.is_empty());
        }

        // This one ended here, and its chat rests.
        let store = SessionMessageStore::open_in_memory().unwrap();
        let job = create(&store, 1, None);
        store.detach_job(job.id).unwrap();
        for _ in 0..2 {
            store.told_about_jobs(TURN, &[], &[job.id], 1_100).unwrap();
            store
                .finish_job(job.id, &end(JobState::Ended), 3_000)
                .unwrap();
        }
        store.let_rest(CHAT).unwrap();
        store.catch_up_jobs(4_000).unwrap();
        assert!(store.due(i64::MAX).unwrap().wakes.is_empty());
    }

    /// Whoever stops the chat then finds the job.
    #[test]
    fn a_job_that_is_open_again_can_be_stopped() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let job = create(&store, 1, None);
        store.detach_job(job.id).unwrap();
        let cut_off = SessionMessageState::Interrupted;
        store.finish(job.id, cut_off, None, None, 1_500).unwrap();
        store.catch_up_jobs(1_600).unwrap();
        let which = StopMessages::SessionWithJobs(CHAT);
        assert_eq!(store.stop(which, 1_700).unwrap().len(), 1);
    }

    #[test]
    fn a_chat_is_told_about_a_job_that_a_restart_cut_off() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let job = create(&store, 1, None);
        store.detach_job(job.id).unwrap();
        let news = store.job_news(CHAT).unwrap();
        assert_eq!((news.ended.len(), news.cut_off.len()), (0, 1));
        store.told_about_jobs(TURN, &[], &[job.id], 3_000).unwrap();
        assert_eq!(store.job_news(CHAT).unwrap(), JobNews::default());

        // This one ends before the chat has read that it runs.
        let job = create(&store, 2, None);
        store.detach_job(job.id).unwrap();
        store
            .finish_job(job.id, &end(JobState::Lost), 3_000)
            .unwrap();
        store.told_about_jobs(TURN, &[], &[job.id], 3_000).unwrap();
        assert_eq!(ended(&store.job_news(CHAT).unwrap()), [2]);
    }

    #[test]
    fn a_chat_has_a_limited_number_of_jobs() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        for id in [1, 2] {
            let job = create(&store, id, None);
            store.detach_job(job.id).unwrap();
        }
        assert_eq!(store.create_job(&new(3, None), 2).unwrap(), None);
        let first = RequestId::from_u128(1);
        store
            .finish_job(first, &end(JobState::Ended), 3_000)
            .unwrap();
        assert!(store.create_job(&new(3, None), 2).unwrap().is_some());
    }

    /// Whoever stops a turn does not mean the server that an earlier turn started.
    #[test]
    fn a_job_stops_with_its_message_and_its_chat_but_not_with_a_turn() {
        let stops = |which: StopMessages| {
            let store = SessionMessageStore::open_in_memory().unwrap();
            let message = SessionMessage {
                state: SessionMessageState::Running,
                ..SessionMessage::new(RequestId::from_u128(5), Some(CHAT), 1_000)
            };
            store.insert(&message).unwrap();
            for (id, message) in [(1, Some(5)), (2, None)] {
                let job = create(&store, id, message);
                store.detach_job(job.id).unwrap();
            }
            let row = store.get(RequestId::from_u128(1)).unwrap().unwrap();
            assert_eq!((row.parent_id, row.origin), (Some(message.id), message.id));
            assert_eq!((row.from_session, row.to_session), (Some(CHAT), None));
            let stopped = store.stop(which, 3_000).unwrap();
            // A cut-off turn takes its tasks along, and no job.
            let cut_off = SessionMessageState::Interrupted;
            let beneath = store.finish(message.id, cut_off, None, None, 4_000);
            assert_eq!(beneath.unwrap(), []);
            let ids = stopped.iter().map(|row| row.id.as_u128());
            ids.collect::<Vec<_>>()
        };
        assert_eq!(stops(StopMessages::Session(CHAT)), [5]);
        assert_eq!(stops(StopMessages::SessionOf(RequestId::from_u128(5))), [5]);
        assert_eq!(
            stops(StopMessages::Message(RequestId::from_u128(5))),
            [5, 1]
        );
        assert_eq!(stops(StopMessages::SessionWithJobs(CHAT)), [5, 1, 2]);
    }

    /// Opening the table stops what an older Ocean left beneath an ended message.
    #[test]
    fn a_restart_leaves_the_jobs_of_a_turn_that_it_cut_off() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let store = SessionMessageStore::open(&path).unwrap();
        let message = SessionMessage {
            state: SessionMessageState::Interrupted,
            finished_ms: Some(1_500),
            ..SessionMessage::new(RequestId::from_u128(5), Some(CHAT), 1_000)
        };
        store.insert(&message).unwrap();
        let job = create(&store, 1, Some(5));
        store.detach_job(job.id).unwrap();
        drop(store);
        let store = SessionMessageStore::open(&path).unwrap();
        assert_eq!(store.get(job.id).unwrap().unwrap().cancel_ms, None);
    }

    #[test]
    fn a_job_of_a_message_that_is_to_stop_stops_at_once() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let message = SessionMessage {
            state: SessionMessageState::Running,
            ..SessionMessage::new(RequestId::from_u128(5), Some(CHAT), 1_000)
        };
        store.insert(&message).unwrap();
        let job = create(&store, 1, Some(5));
        store
            .stop(StopMessages::Message(message.id), 2_000)
            .unwrap();
        assert!(store.detach_job(job.id).unwrap());
    }
}

//! Which chats Ocean wakes, because a result is owed to them, and when.
//!
//! `reply_after_ms` of a row says when its chat is to be woken for it. A row without
//! one waits for the next turn of its chat. Each try sets the time of the next one
//! before it begins, so a crash can neither lose a result nor try without an end.
//!
//! A chat that has a turn is not woken, and neither is one that waits for a provider
//! ([`has_turn`]): no try is used up, and the turn that goes on has the results.

use ocean_core::{RequestId, SessionId};
use rusqlite::{params, Connection, OptionalExtension};

use super::{
    helpers::{open_tasks_on, GOES_ON},
    session_messages::{get_on, parse_id},
    Result, SessionMessage, SessionMessageStore, StopMessages,
};

/// Results that come within this time of each other share one wake.
pub const WAKE_GATHERS_MS: i64 = 3_000;
/// How old a result may be when an Ocean that knows wakes follows one that woke nobody.
pub(super) const WAKES_FOR_MS: i64 = 24 * 60 * 60 * 1000;
/// When a wake is tried again whose turn got no answer from its model.
pub const WAKE_AGAIN_AFTER_MINUTES: [i64; 3] = [1, 5, 15];

pub(super) const DDL: &str = "
    CREATE TABLE IF NOT EXISTS stopped_chats (
        session TEXT PRIMARY KEY,
        at_ms   INTEGER NOT NULL
    ) WITHOUT ROWID;
";

/// The turn that is to be a wake.
#[derive(Debug, Clone, Copy)]
pub struct WakeTurn {
    pub id: RequestId,
    /// The message with settings of its own that it goes on with, if the session has
    /// one that can go on. Without it, the turn is one of the chat itself.
    pub task: Option<RequestId>,
    /// Whether it may hear of jobs. If not, their results wait for another turn.
    pub hears_jobs: bool,
}

/// A wake that is about to begin.
#[derive(Debug, PartialEq, Eq)]
pub struct Wake {
    /// The message that its turn goes on with: one that waits for these results, or
    /// `None` when only jobs have ended.
    pub message: Option<RequestId>,
    /// What it is for, oldest first.
    pub results: Vec<SessionMessage>,
    /// Whether there was one for the same before.
    pub again: bool,
    /// How many jobs still run in the background and how many tasks have not ended.
    pub open: u32,
}

/// Whether the session `chat.id` has a message that runs, that a restart is to resume or
/// that waits for a provider. The last is no reason to hold up a task: only the turns on
/// that get its results, and its time goes on. The wake takes the place of the wait.
fn has_turn() -> String {
    format!(
        "EXISTS (
             SELECT 1 FROM session_messages AS busy
             WHERE busy.finished_ms IS NULL AND busy.to_session = chat.id
               AND (busy.state = 'running'
                    OR (busy.state = 'waiting' AND busy.not_before_ms IS NOT NULL
                        AND NOT EXISTS (SELECT 1 FROM session_messages
                                        WHERE to_session = chat.id AND {GOES_ON})))
         )"
    )
}

/// The chats that are owed a wake, each with the time for it. One that [`has_turn`] gets
/// its results in that turn, and is looked at again when that has ended.
pub(super) fn due_on(conn: &Connection) -> Result<Vec<(SessionId, i64)>> {
    let mut statement = conn.prepare(&format!(
        "SELECT id, due_ms FROM (
             SELECT from_session AS id, min(reply_after_ms) AS due_ms FROM session_messages
             WHERE reply = 'owed' AND reply_after_ms IS NOT NULL GROUP BY from_session
         ) AS chat WHERE NOT {} ORDER BY due_ms",
        has_turn()
    ))?;
    let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))?;
    rows.map(|row| {
        let (session, at) = row?;
        Ok((parse_id(&session)?, at))
    })
    .collect()
}

/// Plan the wake for a result that has just come, unless somebody stopped the work.
/// Call it once the chat knows that the work went on.
pub(super) fn plan_on(conn: &Connection, id: RequestId, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE session_messages SET reply_after_ms = ?2
         WHERE id = ?1 AND reply = 'owed' AND reply_after_ms IS NULL AND reply_tries = 0
           AND state <> 'cancelled' AND cancel_ms IS NULL",
        params![id.to_string(), now + WAKE_GATHERS_MS],
    )?;
    Ok(())
}

/// The session file has a result, from this turn. A wake for it is not due before the
/// model had time to answer.
pub(super) fn carried_on(
    conn: &Connection,
    id: RequestId,
    turn: RequestId,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE session_messages
         SET reply_turn = ?2, reply_after_ms = max(reply_after_ms, ?3)
         WHERE id = ?1 AND reply = 'owed'",
        params![
            id.to_string(),
            turn.to_string(),
            now + WAKE_AGAIN_AFTER_MINUTES[0] * 60_000
        ],
    )?;
    Ok(())
}

/// Remember that somebody stopped a chat.
pub(super) fn stopped_on(conn: &Connection, which: StopMessages, now: i64) -> Result<()> {
    let session = match which {
        StopMessages::Message(_) => return Ok(()),
        StopMessages::Session(id) | StopMessages::SessionWithJobs(id) => Some(id),
        StopMessages::SessionOf(id) => get_on(conn, id)?.and_then(|row| row.to_session),
    };
    session.map_or(Ok(()), |session| stop_chat_on(conn, session, now))
}

fn stop_chat_on(conn: &Connection, session: SessionId, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO stopped_chats (session, at_ms) VALUES (?1, ?2)
         ON CONFLICT (session) DO UPDATE SET at_ms = excluded.at_ms",
        params![session.to_string(), now],
    )?;
    Ok(())
}

/// See [`SessionMessageStore::let_rest`]. A task that the session works on goes on with
/// its results: it has no next turn that could get them.
pub(super) fn let_rest_on(conn: &Connection, session: SessionId) -> Result<()> {
    conn.execute(
        "UPDATE session_messages SET reply_after_ms = NULL
         WHERE from_session = ?1 AND reply = 'owed' AND NOT EXISTS (
             SELECT 1 FROM session_messages AS task
             WHERE task.id = session_messages.parent_id AND task.finished_ms IS NULL
               AND task.settings IS NOT NULL
         )",
        [session.to_string()],
    )?;
    Ok(())
}

/// See [`SessionMessageStore::rest`].
pub(super) fn rest_on(conn: &Connection, session: SessionId, now: i64) -> Result<()> {
    stop_chat_on(conn, session, now)?;
    let_rest_on(conn, session)
}

impl SessionMessageStore {
    /// When somebody last stopped this chat.
    pub fn stopped_at(&self, session: SessionId) -> Result<Option<i64>> {
        let sql = "SELECT at_ms FROM stopped_chats WHERE session = ?1";
        let mut statement = self.conn.prepare(sql)?;
        Ok(statement
            .query_row([session.to_string()], |row| row.get(0))
            .optional()?)
    }

    /// Count a try to wake a chat, and plan the next one in case that nobody answers
    /// this one. A message that waits gets the turn at once, so nothing else can end it
    /// before that has begun: see [`Self::put_back`]. `None` when the chat is owed no
    /// wake any more, or [has a turn](has_turn) that gets the results.
    pub fn begin_wake(&self, session: SessionId, turn: WakeTurn, now: i64) -> Result<Option<Wake>> {
        const PLANNED: &str = "from_session = ?1 AND reply = 'owed' AND reply_after_ms IS NOT NULL";
        let sender = session;
        let session = session.to_string();
        let tx = self.write()?;
        let has_turn = format!("SELECT {} FROM (SELECT ?1 AS id) AS chat", has_turn());
        if tx.query_row(&has_turn, [&session], |row| row.get(0))? {
            return Ok(None);
        }
        if !turn.hears_jobs {
            tx.execute(
                &format!(
                    "UPDATE session_messages SET reply_after_ms = NULL
                     WHERE {PLANNED} AND kind = 'job'"
                ),
                [&session],
            )?;
        }
        let due: Option<i64> = tx.query_row(
            &format!("SELECT min(reply_after_ms) FROM session_messages WHERE {PLANNED}"),
            [&session],
            |row| row.get(0),
        )?;
        if due.is_none_or(|due| due > now) {
            tx.commit()?;
            return Ok(None);
        }
        let planned = tx
            .prepare(&format!(
                "SELECT id, reply_tries FROM session_messages WHERE {PLANNED}
                 ORDER BY finished_ms, rowid"
            ))?
            .query_map([&session], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, usize)>>>()?;
        let jobs: u32 = match turn.hears_jobs {
            true => tx.query_row(
                "SELECT count(*) FROM jobs JOIN session_messages USING (id)
                 WHERE session = ?1 AND jobs.state = 'running'",
                [&session],
                |row| row.get(0),
            )?,
            false => 0,
        };
        let waiting: Option<String> = match turn.task {
            Some(task) => Some(task.to_string()),
            None => tx
                .query_row(
                    "SELECT id FROM session_messages
                     WHERE finished_ms IS NULL AND to_session = ?1 AND state = 'waiting'
                       AND settings IS NULL
                     ORDER BY created_ms DESC, rowid DESC LIMIT 1",
                    [&session],
                    |row| row.get(0),
                )
                .optional()?,
        };
        let mut wake = Wake {
            message: None,
            results: Vec::new(),
            again: false,
            open: jobs + open_tasks_on(&tx, sender)?,
        };
        if let Some(message) = waiting {
            tx.execute(
                "UPDATE session_messages
                 SET state = 'running', turn_id = ?2, started_ms = ?3, woken = 1
                 WHERE id = ?1",
                params![message, turn.id.to_string(), now],
            )?;
            wake.message = Some(parse_id(&message)?);
        }
        for (id, tries) in planned {
            let next = WAKE_AGAIN_AFTER_MINUTES.get(tries);
            tx.execute(
                "UPDATE session_messages SET reply_tries = ?2, reply_after_ms = ?3 WHERE id = ?1",
                params![id, tries + 1, next.map(|minutes| now + minutes * 60_000)],
            )?;
            wake.again |= tries > 0;
            wake.results.extend(get_on(&tx, parse_id(&id)?)?);
        }
        tx.commit()?;
        Ok(Some(wake))
    }

    /// Wake this chat for nothing that it is owed now. The results come with its next
    /// turn.
    pub fn let_rest(&self, session: SessionId) -> Result<()> {
        let_rest_on(&self.conn, session)
    }

    /// Wake this chat for nothing before somebody writes to it, also not for what is
    /// still to come: a person has given up its last turn.
    pub fn rest(&self, session: SessionId, now: i64) -> Result<()> {
        let tx = self.write()?;
        rest_on(&tx, session, now)?;
        tx.commit()?;
        Ok(())
    }

    /// Wakes that had begun when an earlier Ocean ended, and whose turns never got the
    /// results, are due at once.
    pub fn cut_off_wakes(&self, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE session_messages SET reply_after_ms = ?1
             WHERE reply = 'owed' AND reply_turn IS NULL AND reply_tries > 0
               AND reply_after_ms > ?1",
            [now],
        )?;
        Ok(())
    }

    /// Ocean stopped during this turn, which was a wake. Another one is to go on with
    /// its results, unless there were too many already.
    pub fn wake_again(&self, session: SessionId, turn: RequestId, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE session_messages
             SET reply = 'owed', reply_after_ms = CASE WHEN reply_tries <= ?4 THEN ?3 END
             WHERE from_session = ?1 AND reply_turn = ?2",
            params![
                session.to_string(),
                turn.to_string(),
                now,
                WAKE_AGAIN_AFTER_MINUTES.len()
            ],
        )?;
        Ok(())
    }

    /// A model has answered in this turn, so it has read every result that the session
    /// file has.
    pub fn answered(&self, session: SessionId, turn: RequestId) -> Result<()> {
        self.conn.execute(
            "UPDATE session_messages
             SET reply = 'seen', reply_turn = ?2, reply_after_ms = NULL
             WHERE from_session = ?1 AND reply = 'owed' AND reply_turn IS NOT NULL",
            params![session.to_string(), turn.to_string()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Job, JobEnd, JobState, SessionMessageState};

    const CHAT: SessionId = SessionId::from_u128(9);
    const MINUTE: i64 = 60_000;
    const BY_ITSELF: WakeTurn = WakeTurn {
        id: RequestId::from_u128(80),
        task: None,
        hears_jobs: true,
    };

    fn id(id: u128) -> RequestId {
        RequestId::from_u128(id)
    }

    /// A job in the background of the chat, of which the chat knows.
    fn job(store: &SessionMessageStore, number: u128) {
        job_of(store, CHAT, number);
        store
            .told_about_jobs(id(70), &[], &[id(number)], 0)
            .unwrap();
    }

    fn job_of(store: &SessionMessageStore, session: SessionId, number: u128) {
        let job = Job {
            number: 0,
            id: id(number),
            session,
            turn: id(70),
            call: "call".into(),
            message: None,
            device: None,
            command: "make".into(),
            folder: "/project".into(),
            state: JobState::Running,
            exit: None,
            started_ms: 0,
            finished_ms: None,
            background: false,
            wait: None,
        };
        store.create_job(&job, 64).unwrap().unwrap();
        store.detach_job(job.id).unwrap();
    }

    fn end_as(store: &SessionMessageStore, job: u128, state: SessionMessageState, now: i64) {
        let end = JobEnd {
            state: JobState::Ended,
            exit: Some(0),
            finished_ms: now,
            message_state: state,
            reason: None,
            result: "{}".into(),
        };
        store.finish_job(id(job), &end, now).unwrap();
    }

    fn end(store: &SessionMessageStore, job: u128, now: i64) {
        end_as(store, job, SessionMessageState::Done, now);
    }

    fn due(store: &SessionMessageStore, now: i64) -> (usize, Option<i64>) {
        let due = store.due(now).unwrap();
        (due.wakes.len(), due.next_ms)
    }

    fn begin(store: &SessionMessageStore, now: i64) -> Option<(Vec<u128>, bool, u32)> {
        let wake = store.begin_wake(CHAT, BY_ITSELF, now).unwrap()?;
        let results = wake.results.iter().map(|row| row.id.as_u128()).collect();
        Some((results, wake.again, wake.open))
    }

    fn reply(store: &SessionMessageStore, job: u128) -> String {
        store.get(id(job)).unwrap().unwrap().reply.unwrap()
    }

    #[test]
    fn results_that_come_close_together_share_a_wake() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        (1..=4).for_each(|number| job(&store, number));
        assert_eq!(due(&store, 0), (0, None));
        end(&store, 1, 1_000);
        end(&store, 2, 3_500);
        assert_eq!(due(&store, 3_999), (0, Some(4_000)));
        assert_eq!(begin(&store, 3_999), None);
        assert_eq!(store.due(4_000).unwrap().wakes, [CHAT]);
        assert_eq!(begin(&store, 4_000), Some((vec![1, 2], false, 2)));

        // The turn takes the results, and its model answers.
        assert_eq!(store.job_news(CHAT).unwrap().ended.len(), 2);
        store
            .told_about_jobs(id(71), &[id(1), id(2)], &[], 4_100)
            .unwrap();
        end(&store, 3, 5_000);
        store.answered(CHAT, id(71)).unwrap();
        assert_eq!([reply(&store, 1), reply(&store, 2)], ["seen", "seen"]);
        assert_eq!(due(&store, 5_000), (0, Some(8_000)));
        assert_eq!(begin(&store, 8_000), Some((vec![3], false, 1)));
    }

    #[test]
    fn a_wake_that_nobody_answers_is_tried_again_three_times() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let mut store = SessionMessageStore::open(&path).unwrap();
        job(&store, 1);
        end(&store, 1, 0);
        let mut now = 3_000;
        for (tries, minutes) in WAKE_AGAIN_AFTER_MINUTES.into_iter().enumerate() {
            assert_eq!(begin(&store, now), Some((vec![1], tries > 0, 0)));
            // A crash loses no try, and the next one waits.
            store = SessionMessageStore::open(&path).unwrap();
            store.told_about_jobs(id(71), &[id(1)], &[], now).unwrap();
            assert_eq!(due(&store, now), (0, Some(now + minutes * MINUTE)));
            now += minutes * MINUTE;
        }
        assert_eq!(begin(&store, now), Some((vec![1], true, 0)));
        assert_eq!(due(&store, i64::MAX), (0, None));
        assert_eq!(reply(&store, 1), "owed", "the next turn still reads it");
        store.answered(CHAT, id(72)).unwrap();
        assert_eq!(reply(&store, 1), "seen");
    }

    /// The wake met the limit of its provider. It is not tried again beside the turn that
    /// goes on, and that one has the result in its history.
    #[test]
    fn a_chat_that_waits_for_its_provider_is_not_woken() {
        let waits = |turn: u128| SessionMessage {
            state: SessionMessageState::Waiting,
            not_before_ms: Some(1_000 * MINUTE),
            ..SessionMessage::new(id(turn), Some(CHAT), 3_000)
        };
        let store = SessionMessageStore::open_in_memory().unwrap();
        job(&store, 1);
        end(&store, 1, 0);
        assert!(begin(&store, 3_000).is_some());
        store.told_about_jobs(id(80), &[id(1)], &[], 3_000).unwrap();
        assert!(store.wait_for_provider(&waits(80)).unwrap());
        job(&store, 2);
        end(&store, 2, 4_000);
        for now in [10 * MINUTE, i64::MAX] {
            assert_eq!(due(&store, now), (0, None));
            assert_eq!(begin(&store, now), None);
        }
        assert!(store.go_on(id(80), id(81), false, None, 5_000).unwrap());
        assert_eq!(due(&store, i64::MAX), (0, None));
        // If Ocean stops now, the next wake has the result at once.
        store.wake_again(CHAT, id(81), 5_000).unwrap();
        let owed = store.get(id(1)).unwrap().unwrap();
        assert_eq!(owed.reply.as_deref(), Some("owed"));
        let planned = "SELECT reply_after_ms FROM session_messages WHERE id = ?1";
        let planned = store
            .conn
            .query_row(planned, [id(1).to_string()], |row| row.get(0));
        assert_eq!(planned, Ok(5_000));
        store.answered(CHAT, id(81)).unwrap();
        assert_eq!([reply(&store, 1), reply(&store, 2)], ["seen", "owed"]);
        let read = store.get(id(1)).unwrap().unwrap();
        assert_eq!(read.reply.as_deref(), Some("seen"));
        store
            .end_turn(id(80), SessionMessageState::Done, None, None, 6_000)
            .unwrap();
        assert_eq!(begin(&store, 7_000), Some((vec![2], false, 0)));

        // The person has given up the wait. What the chat is owed waits for the person.
        assert!(store.wait_for_provider(&waits(82)).unwrap());
        store
            .end_wait(id(82), SessionMessage::CANCELLED, 8_000)
            .unwrap();
        assert_eq!(due(&store, i64::MAX), (0, None));
        assert_eq!(store.stopped_at(CHAT).unwrap(), Some(8_000));
        assert_eq!(store.job_news(CHAT).unwrap().ended.len(), 1);
    }

    /// Its first round read the result and called a tool, and the second one met the limit.
    /// Ocean stops while a later turn goes on with it.
    #[test]
    fn a_wake_that_had_read_its_results_is_followed_by_another_one_after_a_wait() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        job(&store, 1);
        end(&store, 1, 0);
        assert!(begin(&store, 3_000).is_some());
        store.told_about_jobs(id(80), &[id(1)], &[], 3_000).unwrap();
        store.answered(CHAT, id(80)).unwrap();
        for (last, next) in [(80, 81), (81, 82)] {
            let waits = SessionMessage {
                state: SessionMessageState::Waiting,
                not_before_ms: Some(4_000),
                turn_id: id(last),
                ..SessionMessage::new(id(80), Some(CHAT), 3_000)
            };
            assert!(store.wait_for_provider(&waits).unwrap());
            assert!(store.go_on(id(80), id(next), false, None, 5_000).unwrap());
            assert_eq!(reply(&store, 1), "seen");
        }
        store.wake_again(CHAT, id(82), 6_000).unwrap();
        store
            .finish(id(80), SessionMessageState::Interrupted, None, None, 6_000)
            .unwrap();
        assert_eq!(begin(&store, 6_000), Some((vec![1], true, 0)));
    }

    #[test]
    fn a_wake_that_never_began_is_due_at_the_next_start() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        job(&store, 1);
        end(&store, 1, 0);
        assert!(begin(&store, 3_000).is_some());
        assert_eq!(due(&store, 4_000), (0, Some(3_000 + MINUTE)));
        store.cut_off_wakes(4_000).unwrap();
        assert_eq!(begin(&store, 4_000), Some((vec![1], true, 0)));
        // This one got as far as its model, which did not answer.
        store.told_about_jobs(id(71), &[id(1)], &[], 4_000).unwrap();
        store.cut_off_wakes(5_000).unwrap();
        assert_eq!(due(&store, 5_000), (0, Some(4_000 + 5 * MINUTE)));
    }

    /// The person wrote into the session of a helper, whose task waits for something else.
    #[test]
    fn a_wake_of_the_chat_leaves_a_task_of_its_session_alone() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let waits = |number, settings: Option<&str>| SessionMessage {
            state: SessionMessageState::Waiting,
            settings: settings.map(Into::into),
            ..SessionMessage::new(id(number), Some(CHAT), number as i64)
        };
        store.insert(&waits(11, Some("{}"))).unwrap();
        for (job_id, message) in [(1, None), (2, Some(id(10)))] {
            if message.is_some() {
                store.insert(&waits(10, None)).unwrap();
            }
            job(&store, job_id);
            end(&store, job_id, 0);
            let wake = store.begin_wake(CHAT, BY_ITSELF, MINUTE).unwrap().unwrap();
            assert_eq!(wake.message, message);
            let task = store.get(id(11)).unwrap().unwrap();
            assert_eq!(task.state, SessionMessageState::Waiting);
        }
    }

    /// Nothing is planned for a chat that has not read that its job goes on, nor for
    /// work that somebody stopped.
    #[test]
    fn only_a_chat_that_waits_is_woken() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        job_of(&store, CHAT, 1);
        end(&store, 1, 1_000);
        assert_eq!(due(&store, 1_000), (0, None));
        // It ended before the session file could say that it runs.
        store.told_about_jobs(id(70), &[], &[id(1)], 2_000).unwrap();
        assert_eq!(due(&store, 2_000), (0, Some(5_000)));
        store.let_rest(CHAT).unwrap();
        assert_eq!(due(&store, 5_000), (0, None));
        assert_eq!(store.job_news(CHAT).unwrap().ended.len(), 1);

        job(&store, 2);
        end_as(&store, 2, SessionMessageState::Cancelled, 3_000);
        job(&store, 3);
        store.stop(StopMessages::Message(id(3)), 3_000).unwrap();
        // It was faster than the stop.
        end(&store, 3, 3_000);
        assert_eq!(due(&store, 3_000), (0, None));
        assert_eq!(store.job_news(CHAT).unwrap().ended.len(), 3);
    }

    #[test]
    fn a_wake_that_ocean_cut_off_goes_on_but_not_for_ever() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        job(&store, 1);
        end(&store, 1, 0);
        for tries in 1..=4 {
            let turn = id(70 + tries);
            assert!(begin(&store, i64::from(u32::MAX)).is_some(), "{tries}");
            store.told_about_jobs(turn, &[id(1)], &[], 0).unwrap();
            store.answered(CHAT, turn).unwrap();
            store.wake_again(CHAT, id(1), 0).unwrap();
            assert_eq!(reply(&store, 1), "seen", "that was another turn");
            store.wake_again(CHAT, turn, 0).unwrap();
        }
        assert_eq!(due(&store, i64::MAX), (0, None));
    }

    #[test]
    fn a_stop_of_the_chat_is_remembered() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let message = SessionMessage::new(id(5), Some(CHAT), 0);
        store.insert(&message).unwrap();
        assert_eq!(store.stopped_at(CHAT).unwrap(), None);
        store.stop(StopMessages::Message(id(5)), 1_000).unwrap();
        assert_eq!(store.stopped_at(CHAT).unwrap(), None);
        for (now, which) in [
            (2_000, StopMessages::SessionOf(id(5))),
            (3_000, StopMessages::Session(CHAT)),
            (4_000, StopMessages::SessionWithJobs(CHAT)),
        ] {
            store.stop(which, now).unwrap();
            assert_eq!(store.stopped_at(CHAT).unwrap(), Some(now));
        }
        store.clean_up(0, 4_001).unwrap();
        assert_eq!(store.stopped_at(CHAT).unwrap(), None);
    }

    /// What this Ocean writes, the one before it reads: a result that is on its way is
    /// still `owed` to it.
    #[test]
    fn the_version_before_finds_the_results() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        job(&store, 1);
        end(&store, 1, 0);
        begin(&store, 3_000).unwrap();
        store.told_about_jobs(id(71), &[id(1)], &[], 3_000).unwrap();
        let owed: u32 = store
            .conn
            .query_row(
                "SELECT count(*) FROM session_messages WHERE from_session = ?1 AND reply = 'owed'",
                [CHAT.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(owed, 1);
    }
}

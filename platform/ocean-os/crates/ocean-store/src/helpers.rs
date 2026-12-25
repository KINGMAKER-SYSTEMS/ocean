//! Tasks that one session gives to another one, its helper: how many there may be, what
//! the sender is owed when one has ended, and when a message that sent some is over.
//!
//! A message whose turn has ended while something beneath it is open is `waiting`. Open
//! is a task that has not ended, and a result for which its session is to be woken
//! (`wakes.rs`). [`SessionMessageStore::due`] ends a message that waits for nothing any
//! more. What the session asks about its task is open too, until it has the answer
//! (`questions.rs`). A message can wait for a provider besides, and then that comes first
//! (`session_messages/provider_waits.rs`).

use ocean_core::{RequestId, SessionId};
use rusqlite::{params, Connection, OptionalExtension};

use super::{
    questions,
    session_messages::{
        end_on, enqueue_on, get_on, insert_on, provider_waits::OWN_DEADLINE, read_row,
    },
    wakes::WAKE_GATHERS_MS,
    Enqueued, Result, SessionMessage, SessionMessageState, SessionMessageStore,
};

/// The most that sessions may give each other to do.
#[derive(Debug, Clone, Copy)]
pub struct TaskLimits {
    /// The messages that wait for one session.
    pub queued: u32,
    /// The messages above one.
    pub depth: u32,
    /// The tasks of one sender that have not ended.
    pub open: u32,
    /// All tasks and questions that ever followed from one message.
    pub chain: u32,
}

/// What a session reads about its helpers.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TaskNews {
    /// What it has not been told, oldest first: the results of its tasks, what they ask,
    /// and the answers to what its own task asked.
    pub ended: Vec<SessionMessage>,
    /// How many have not ended.
    pub open: u32,
}

/// A row beneath the message `?1` keeps it open.
const OPEN_BENEATH: &str = "
    SELECT EXISTS (
        SELECT 1 FROM session_messages
        WHERE parent_id = ?1 AND kind <> 'job'
          AND (finished_ms IS NULL OR (reply = 'owed' AND reply_after_ms IS NOT NULL))
    )
";

pub(super) fn is_open_on(conn: &Connection, id: RequestId) -> Result<bool> {
    Ok(conn.query_row(OPEN_BENEATH, [id.to_string()], |row| row.get(0))?)
}

/// The turn of this message has ended, or no provider served its next one. If something
/// beneath it is open, the message waits for that now, and ends like this afterwards.
/// Returns whether it waits.
pub(super) fn wait_on(
    conn: &Connection,
    id: RequestId,
    reason: Option<&str>,
    result: Option<&str>,
) -> Result<bool> {
    if !is_open_on(conn, id)? {
        return Ok(false);
    }
    let waits = conn.execute(
        &format!(
            "UPDATE session_messages
             SET state = 'waiting', result = ?3, body = NULL, not_before_ms = NULL,
                 deadline_ms = {OWN_DEADLINE},
                 reason = CASE WHEN ?2 IS NULL AND {} THEN 'question' ELSE ?2 END
             WHERE id = ?1 AND state IN ('running', 'waiting') AND cancel_ms IS NULL",
            questions::PAUSED
        ),
        params![id.to_string(), reason, result],
    )?;
    Ok(waits == 1)
}

/// Whether this is a task with settings of its own that waits for nothing any more and
/// never read one of the results. A chat reads it with its next message.
pub(super) fn has_unread_on(conn: &Connection, id: RequestId) -> Result<bool> {
    let sql = "SELECT EXISTS (
        SELECT 1 FROM session_messages AS task
        JOIN session_messages AS beneath ON beneath.parent_id = task.id
        WHERE task.id = ?1 AND task.settings IS NOT NULL AND beneath.reply = 'owed'
          AND beneath.kind <> 'job'
    )";
    Ok(conn.query_row(sql, [id.to_string()], |row| row.get(0))?)
}

/// A task that has ended and whose sender has not been told. But not if the sender itself
/// is over or has been told to stop.
const UNTOLD: &str = "kind <> 'job' AND finished_ms IS NOT NULL AND reply IS NULL
    AND from_session IS NOT NULL AND EXISTS (
        SELECT 1 FROM session_messages AS sender
        WHERE sender.id = session_messages.parent_id
          AND sender.finished_ms IS NULL AND sender.cancel_ms IS NULL
    )";

/// The sender of a task that has ended is owed how it ended, and is woken for it, if it
/// still [waits for that](UNTOLD).
pub(super) fn owe_on(conn: &Connection, id: RequestId, now: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE session_messages SET reply = 'owed', reply_after_ms = ?2
             WHERE id = ?1 AND {UNTOLD}"
        ),
        params![id.to_string(), now + WAKE_GATHERS_MS],
    )?;
    Ok(())
}

/// The same for all tasks that an older Ocean has ended without a word.
pub(super) fn owe_all_on(conn: &Connection, now: i64) -> Result<()> {
    conn.execute(
        &format!("UPDATE session_messages SET reply = 'owed', reply_after_ms = ?1 WHERE {UNTOLD}"),
        [now + WAKE_GATHERS_MS],
    )?;
    Ok(())
}

/// The messages that wait for nothing but what is beneath them.
pub(super) const WAITS_BENEATH: &str = "finished_ms IS NULL AND state = 'waiting'
     AND not_before_ms IS NULL AND kind <> 'question'";

/// End the messages that wait for nothing any more, as their last turn ended or as the
/// wait for its provider did. A task that never read a result, although its session was
/// woken for it, has failed. Returns whether there were any.
pub(super) fn end_waiting_on(conn: &Connection, now: i64) -> Result<bool> {
    let waiting = select(
        conn,
        &format!("{WAITS_BENEATH} ORDER BY created_ms, rowid"),
        [],
    )?;
    let mut any = false;
    // One that ends keeps the message above it open, whose session is told now.
    for row in waiting {
        if is_open_on(conn, row.id)? {
            continue;
        }
        let reason = match has_unread_on(conn, row.id)? {
            true => Some(SessionMessage::WAKE_FAILED),
            false => row.reason.as_deref(),
        };
        let state = match reason {
            Some(SessionMessage::CANCELLED | SessionMessage::REPLACED) => {
                SessionMessageState::Cancelled
            }
            Some(SessionMessage::DAEMON_RESTARTED) => SessionMessageState::Interrupted,
            Some(_) => SessionMessageState::Failed,
            None => SessionMessageState::Done,
        };
        end_on(conn, row.id, state, reason, row.result.as_deref(), now)?;
        any = true;
    }
    Ok(any)
}

fn select(
    conn: &Connection,
    which: &str,
    values: impl rusqlite::Params,
) -> Result<Vec<SessionMessage>> {
    let mut statement = conn.prepare(&format!("SELECT * FROM session_messages WHERE {which}"))?;
    let rows = statement.query_map(values, |row| Ok(read_row(row)))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .collect()
}

fn count(conn: &Connection, which: &str, value: String) -> Result<u32> {
    let sql = format!("SELECT count(*) FROM session_messages WHERE {which}");
    Ok(conn.query_row(&sql, [value], |row| row.get(0))?)
}

/// The tasks with settings of their own whose sessions can go on with them, because
/// something that they waited for has come.
pub(super) const GOES_ON: &str = "finished_ms IS NULL AND state = 'waiting'
     AND not_before_ms IS NULL AND settings IS NOT NULL AND EXISTS (
         SELECT 1 FROM session_messages AS beneath
         WHERE beneath.parent_id = session_messages.id AND beneath.reply = 'owed'
     )";

/// The tasks that this session has sent and that have not ended.
const OPEN_OF_SENDER: &str = "from_session IS NOT NULL AND kind <> 'job' AND kind = 'task'
     AND from_session = ?1 AND finished_ms IS NULL";

pub(super) fn open_tasks_on(conn: &Connection, session: SessionId) -> Result<u32> {
    count(conn, OPEN_OF_SENDER, session.to_string())
}

/// Whether as many tasks and questions as allowed have come from the message `origin`.
pub(super) fn is_chain_full_on(
    conn: &Connection,
    origin: RequestId,
    limits: &TaskLimits,
) -> Result<bool> {
    let sent = "from_session IS NOT NULL AND kind <> 'job' AND kind <> 'asked' AND origin = ?1";
    Ok(count(conn, sent, origin.to_string())? >= limits.chain)
}

impl SessionMessageStore {
    /// Queue a task that a turn sends. If the turn has no message yet, `own` is the one
    /// that it gets; that is saved together with the task or not at all.
    pub fn send(
        &self,
        task: &SessionMessage,
        own: Option<&SessionMessage>,
        limits: &TaskLimits,
    ) -> Result<Enqueued> {
        let tx = self.write()?;
        if let Some(own) = own {
            insert_on(&tx, own)?;
        }
        let parent = task.parent_id.map(|id| get_on(&tx, id)).transpose()?;
        if let Some(parent) = parent.flatten() {
            if parent.depth >= limits.depth {
                return Ok(Enqueued::TooDeep);
            }
            if is_chain_full_on(&tx, parent.origin, limits)? {
                return Ok(Enqueued::ChainFull);
            }
        }
        if let Some(sender) = task.from_session {
            if open_tasks_on(&tx, sender)? >= limits.open {
                return Ok(Enqueued::SenderFull);
            }
        }
        let enqueued = enqueue_on(&tx, task, limits.queued)?;
        if enqueued == Enqueued::Saved {
            tx.commit()?;
        }
        Ok(enqueued)
    }

    /// The newest tasks that a session has sent, with their results.
    pub fn tasks_of(&self, session: SessionId, limit: u32) -> Result<Vec<SessionMessage>> {
        select(
            &self.conn,
            "from_session IS NOT NULL AND kind <> 'job' AND kind = 'task' AND from_session = ?1
             ORDER BY created_ms DESC, rowid DESC LIMIT ?2",
            params![session.to_string(), limit],
        )
    }

    /// Every task that one session has given to another and that has not ended, oldest
    /// first.
    pub fn open_tasks(&self) -> Result<Vec<SessionMessage>> {
        select(
            &self.conn,
            "finished_ms IS NULL AND from_session IS NOT NULL AND kind = 'task'
             ORDER BY created_ms, rowid",
            [],
        )
    }

    /// The newest task that `sender` gave to this session, if it ever gave one.
    pub fn task_between(
        &self,
        sender: SessionId,
        helper: SessionId,
    ) -> Result<Option<SessionMessage>> {
        let tasks = select(
            &self.conn,
            "from_session IS NOT NULL AND kind <> 'job' AND kind = 'task' AND from_session = ?1
             AND to_session = ?2 ORDER BY created_ms DESC, rowid DESC LIMIT 1",
            params![sender.to_string(), helper.to_string()],
        )?;
        Ok(tasks.into_iter().next())
    }

    /// The task that this session [can go on with](GOES_ON).
    pub fn waiting_task(&self, session: SessionId) -> Result<Option<SessionMessage>> {
        let tasks = select(
            &self.conn,
            &format!("to_session = ?1 AND {GOES_ON} LIMIT 1"),
            [session.to_string()],
        )?;
        Ok(tasks.into_iter().next())
    }

    /// What a turn that works on `message`, if on any, is to tell its session. Results
    /// for a task that the session works on are left to the turns on that task.
    pub fn task_news(&self, session: SessionId, message: Option<RequestId>) -> Result<TaskNews> {
        let ended = select(
            &self.conn,
            "from_session = ?1 AND reply = 'owed' AND reply_turn IS NULL AND kind <> 'job'
             AND NOT EXISTS (
                 SELECT 1 FROM session_messages AS task
                 WHERE task.id = session_messages.parent_id AND task.finished_ms IS NULL
                   AND task.settings IS NOT NULL AND task.id IS NOT ?2
             )
             ORDER BY finished_ms, rowid",
            params![session.to_string(), message.map(|id| id.to_string())],
        )?;
        let open = open_tasks_on(&self.conn, session)?;
        Ok(TaskNews { ended, open })
    }

    /// Whether this turn still has the message for which a wake began.
    pub fn is_woken(&self, id: RequestId, turn: RequestId) -> Result<bool> {
        let sql = "SELECT 1 FROM session_messages
             WHERE id = ?1 AND turn_id = ?2 AND state = 'running' AND cancel_ms IS NULL";
        let mut statement = self.conn.prepare(sql)?;
        Ok(statement
            .query_row([id.to_string(), turn.to_string()], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// The wake that went on with this message is gone without an end, so the message
    /// waits again. If Ocean `cut_off` a turn that had begun, the message ends for that
    /// reason unless another one goes on with it. If it was asked to stop meanwhile, it
    /// ends. Returns what stops with it, as [`Self::finish`] does.
    pub fn put_back(
        &self,
        id: RequestId,
        cut_off: Option<&str>,
        now: i64,
    ) -> Result<Vec<SessionMessage>> {
        let tx = self.write()?;
        let row = get_on(&tx, id)?;
        let Some(row) = row.filter(|row| row.woken && row.state == SessionMessageState::Running)
        else {
            return Ok(Vec::new());
        };
        let stopped = match row.stopped() {
            Some((state, reason)) => end_on(&tx, id, state, Some(reason), None, now)?,
            None => {
                tx.execute(
                    "UPDATE session_messages SET state = 'waiting', reason = coalesce(?2, reason)
                     WHERE id = ?1",
                    params![id.to_string(), cut_off],
                )?;
                Vec::new()
            }
        };
        tx.commit()?;
        Ok(stopped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StopMessages, WakeTurn, WAKE_AGAIN_AFTER_MINUTES};
    use SessionMessageState::{Cancelled, Done, Failed, Interrupted, Queued, Running, Waiting};

    const LIMITS: TaskLimits = TaskLimits {
        queued: 16,
        depth: 2,
        open: 8,
        chain: 50,
    };
    const CHAT: u128 = 100;

    fn id(id: u128) -> RequestId {
        RequestId::from_u128(id)
    }

    /// The message of a chat, whose first turn runs.
    fn chat(number: u128) -> SessionMessage {
        SessionMessage {
            state: Running,
            ..SessionMessage::new(id(number), Some(id(CHAT)), 0)
        }
    }

    /// A task that `parent` gives to a session of its own.
    fn task(number: u128, parent: &SessionMessage) -> SessionMessage {
        SessionMessage {
            from_session: parent.to_session,
            from_turn: Some(parent.turn_id),
            parent_id: Some(parent.id),
            settings: Some("{}".into()),
            body: Some("{}".into()),
            ..SessionMessage::new(id(number), Some(id(CHAT + number)), number as i64)
        }
    }

    /// A chat with message 1, which has sent the tasks 2 and up. They all run.
    fn sent(tasks: u128) -> SessionMessageStore {
        let store = SessionMessageStore::open_in_memory().unwrap();
        for number in 2..2 + tasks {
            let own = (number == 2).then(|| chat(1));
            let sent = store.send(&task(number, &chat(1)), own.as_ref(), &LIMITS);
            assert_eq!(sent.unwrap(), Enqueued::Saved);
            assert!(store.start(id(number), true, 5).unwrap());
        }
        store
    }

    fn row(store: &SessionMessageStore, number: u128) -> SessionMessage {
        store.get(id(number)).unwrap().unwrap()
    }

    fn state(store: &SessionMessageStore, number: u128) -> SessionMessageState {
        row(store, number).state
    }

    fn end(store: &SessionMessageStore, number: u128, now: i64) {
        let result = Some(r#"{"text":"it"}"#);
        let ended = store.end_turn(id(number), Done, None, result, now);
        assert_eq!(ended.unwrap(), []);
    }

    fn wake_as(
        store: &SessionMessageStore,
        session: u128,
        turn: u128,
        task: Option<u128>,
        now: i64,
    ) -> Option<crate::Wake> {
        let turn = WakeTurn {
            id: id(turn),
            task: task.map(id),
            hears_jobs: true,
        };
        store.begin_wake(id(session), turn, now).unwrap()
    }

    /// The turn of this message takes all results that it may, and a model answers.
    fn reads(store: &SessionMessageStore, session: u128, message: u128, turn: u128) -> Vec<u128> {
        let news = store.task_news(id(session), Some(id(message))).unwrap();
        let ids: Vec<_> = news.ended.iter().map(|row| row.id).collect();
        store.told_about_jobs(id(turn), &ids, &[], 0).unwrap();
        store.answered(id(session), id(turn)).unwrap();
        ids.iter().map(|id| id.as_u128()).collect()
    }

    #[test]
    fn a_message_waits_for_its_tasks_and_goes_on_with_all_results_in_one_turn() {
        let store = sent(2);
        // One is faster than the turn that sent it.
        end(&store, 2, 1_000);
        assert_eq!(row(&store, 2).reply.as_deref(), Some("owed"));
        // Its own turn, also one that a restart has yet to resume, comes first.
        let due = store.due(9_000).unwrap();
        assert_eq!((due.wakes, due.next_ms), (vec![], None));
        end(&store, 1, 1_500);
        assert_eq!(
            (state(&store, 1), row(&store, 1).finished_ms),
            (Waiting, None)
        );
        end(&store, 3, 2_000);
        let due = store.due(4_000).unwrap();
        assert_eq!((due.wakes, due.ended), (vec![id(CHAT)], false));

        let wake = wake_as(&store, CHAT, 50, None, 4_000).unwrap();
        assert_eq!(
            (wake.message, wake.results.len(), wake.open),
            (Some(id(1)), 2, 0)
        );
        let woken = row(&store, 1);
        assert_eq!(
            (woken.state, woken.turn_id, woken.woken),
            (Running, id(50), true)
        );
        assert!(store.is_woken(id(1), id(50)).unwrap());
        assert_eq!(reads(&store, CHAT, 1, 50), [2, 3]);
        end(&store, 1, 5_000);
        assert_eq!(state(&store, 1), Done);
        assert!(store.due(i64::MAX).unwrap().wakes.is_empty());
    }

    /// What a person's next message has read needs no wake, and the message that waited
    /// for it ends as its own turn did.
    #[test]
    fn a_message_ends_when_another_turn_of_the_chat_has_read_its_results() {
        for (outcome, reason) in [(Done, None), (Failed, Some("provider_error"))] {
            let store = sent(1);
            store
                .end_turn(id(1), outcome, reason, Some("{}"), 1)
                .unwrap();
            end(&store, 2, 2);
            assert_eq!(reads(&store, CHAT, 9, 60), [2]);
            assert_eq!(state(&store, 1), Waiting);
            assert!(store.due(10).unwrap().ended);
            let row = row(&store, 1);
            assert_eq!((row.state, row.reason.as_deref()), (outcome, reason));
            assert_eq!(row.result.as_deref(), Some("{}"));
            assert!(!store.due(10).unwrap().ended);
        }
        // The same when nobody is woken for them.
        let store = sent(1);
        end(&store, 1, 1);
        end(&store, 2, 2);
        store.let_rest(id(CHAT)).unwrap();
        assert!(store.due(10).unwrap().ended);
        assert_eq!(state(&store, 1), Done);
        assert_eq!(store.task_news(id(CHAT), None).unwrap().ended.len(), 1);
    }

    /// Task 2 is at work, and the turn of message 1 met the limit of its provider, which
    /// ends at 9 s. The message came with the deadline of its own.
    fn waits_for_both(own_deadline: Option<i64>) -> SessionMessageStore {
        let store = sent(1);
        let request = serde_json::json!({ "wait": { "deadline_ms": own_deadline } });
        let waits = SessionMessage {
            reason: Some(SessionMessage::PROVIDER_LIMIT.into()),
            body: Some(request.to_string()),
            not_before_ms: Some(9_000),
            deadline_ms: Some(60_000),
            ..chat(1)
        };
        assert!(store.wait_for_provider(&waits).unwrap());
        store
    }

    /// No try to wake it is used up meanwhile, and the turn that goes on has the result.
    #[test]
    fn a_message_that_waits_for_its_provider_as_well_goes_on_for_that_first() {
        let store = waits_for_both(None);
        end(&store, 2, 2_000);
        let due = store.due(8_000).unwrap();
        assert_eq!((due.wakes, due.ended), (vec![], false));
        assert_eq!(wake_as(&store, CHAT, 50, None, 8_000), None);
        assert_eq!(state(&store, 1), Waiting);

        assert!(store.go_on(id(1), id(51), false, None, 9_000).unwrap());
        assert!(store.due(9_000).unwrap().wakes.is_empty());
        assert_eq!(reads(&store, CHAT, 1, 51), [2]);
        end(&store, 1, 9_500);
        assert_eq!(state(&store, 1), Done);
        assert!(store.due(i64::MAX).unwrap().wakes.is_empty());
    }

    /// That it does not go on by itself is no word about its helpers.
    #[test]
    fn a_message_without_its_provider_still_waits_for_its_helpers() {
        let give_up = |store: &SessionMessageStore, reason: &str| match reason {
            "agent_unavailable" => store.finish(id(1), Failed, Some(reason), Some("{}"), 3_000),
            reason => store.end_wait(id(1), reason, 3_000),
        };
        for (reason, ending, woken) in [
            (SessionMessage::CANCELLED, Cancelled, false),
            (SessionMessage::REPLACED, Cancelled, true),
            ("agent_unavailable", Failed, true),
        ] {
            let store = waits_for_both(Some(50_000));
            assert_eq!(give_up(&store, reason).unwrap(), [], "{reason}");
            let waits = row(&store, 1);
            assert_eq!((waits.state, waits.body), (Waiting, None), "{reason}");
            assert_eq!(
                (waits.not_before_ms, waits.deadline_ms),
                (None, Some(50_000))
            );
            assert_eq!(row(&store, 2).cancel_ms, None);
            let stopped = (reason == SessionMessage::CANCELLED).then_some(3_000);
            assert_eq!(store.stopped_at(id(CHAT)).unwrap(), stopped);

            // Whether the chat is woken now is up to the daemon, which asks who stopped it.
            end(&store, 2, 4_000);
            assert_eq!(store.due(7_000).unwrap().wakes, [id(CHAT)]);
            if woken {
                assert_eq!(reads(&store, CHAT, 9, 60), [2]);
            } else {
                store.let_rest(id(CHAT)).unwrap();
            }
            assert!(store.due(7_000).unwrap().ended);
            let ended = row(&store, 1);
            assert_eq!(
                (ended.state, ended.reason.as_deref()),
                (ending, Some(reason))
            );
        }
        // What it has sent has ended already, and no turn has read it. A chat that was
        // given up is not woken for that.
        let store = waits_for_both(None);
        end(&store, 2, 2_000);
        give_up(&store, SessionMessage::CANCELLED).unwrap();
        assert_eq!(state(&store, 1), Cancelled);
        assert!(store.due(i64::MAX).unwrap().wakes.is_empty());
        assert_eq!(store.task_news(id(CHAT), None).unwrap().ended.len(), 1);
    }

    /// Somebody who stops the chat or the message means all of it, and so does its time.
    #[test]
    fn a_stop_and_a_deadline_reach_the_helpers_of_a_message_that_waits_for_both() {
        for which in [
            StopMessages::Message(id(1)),
            StopMessages::Session(id(CHAT)),
            StopMessages::SessionOf(id(1)),
            StopMessages::SessionWithJobs(id(CHAT)),
        ] {
            let store = waits_for_both(None);
            assert_eq!(store.stop(which, 3_000).unwrap().len(), 2, "{which:?}");
            assert_eq!(state(&store, 1), Cancelled);
            assert_eq!(row(&store, 2).cancel_ms, Some(3_000));
        }
        let store = waits_for_both(None);
        end(&store, 2, 2_000);
        assert_eq!(store.due(60_000).unwrap().stopped.len(), 1);
        assert_eq!(row(&store, 1).reason.as_deref(), Some("deadline"));
        let wakes = store.due(i64::MAX).unwrap().wakes;
        assert!(wakes.is_empty(), "nobody goes on with it");
    }

    /// It ended the task and did not know that a chat waits for that.
    #[test]
    fn a_chat_hears_of_a_helper_that_ended_under_an_older_ocean() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let store = SessionMessageStore::open(&path).unwrap();
        for number in [2, 3] {
            let own = (number == 2).then(|| chat(1));
            let task = task(number, &chat(1));
            assert_eq!(
                store.send(&task, own.as_ref(), &LIMITS).unwrap(),
                Enqueued::Saved
            );
            assert!(store.start(id(number), true, 5).unwrap());
        }
        end(&store, 1, 6);
        let older = "UPDATE session_messages
             SET state = 'interrupted', reason = 'daemon_restarted', finished_ms = 7 WHERE id = ?1";
        store.conn.execute(older, [id(2).to_string()]).unwrap();
        drop(store);

        let store = SessionMessageStore::open(&path).unwrap();
        let news = store.task_news(id(CHAT), None).unwrap();
        assert_eq!((news.ended.len(), news.open), (1, 1));
        assert_eq!(news.ended[0].id, id(2));
        assert_eq!(state(&store, 1), Waiting);
        // Once.
        reads(&store, CHAT, 1, 50);
        drop(store);
        let store = SessionMessageStore::open(&path).unwrap();
        assert_eq!(store.task_news(id(CHAT), None).unwrap().ended, []);
    }

    #[test]
    fn a_task_whose_session_cannot_be_woken_fails_and_its_sender_hears_of_it() {
        let store = sent(1);
        let beneath = task(3, &row(&store, 2));
        assert_eq!(
            store.send(&beneath, None, &LIMITS).unwrap(),
            Enqueued::Saved
        );
        end(&store, 2, 1);
        end(&store, 1, 1);
        end(&store, 3, 2);
        let session = CHAT + 2;
        let mut now = 10_000;
        for tries in 0..=WAKE_AGAIN_AFTER_MINUTES.len() {
            assert_eq!(state(&store, 2), Waiting, "{tries}");
            let task = store.waiting_task(id(session)).unwrap().unwrap();
            let turn = 50 + tries as u128;
            assert!(wake_as(&store, session, turn, Some(task.id.as_u128()), now).is_some());
            store
                .end_turn(id(2), Failed, Some("provider_error"), None, now)
                .unwrap();
            assert!(!store.due(now).unwrap().ended);
            now += 3_600_000;
        }
        let failed = row(&store, 2);
        let reason = failed.reason.as_deref();
        assert_eq!((failed.state, reason), (Failed, Some("wake_failed")));
        assert_eq!(failed.reply.as_deref(), Some("owed"));
        assert_eq!(state(&store, 1), Waiting);
        assert_eq!(store.due(now).unwrap().wakes, [id(CHAT)]);
    }

    /// The restart counts the wake that it cut off, and no wake is lost or tried for ever.
    #[test]
    fn a_wake_that_is_gone_leaves_its_message_waiting() {
        let store = sent(1);
        end(&store, 1, 1);
        end(&store, 2, 1);
        assert!(wake_as(&store, CHAT, 50, None, 5_000).is_some());
        assert_eq!(store.put_back(id(1), None, 6_000).unwrap(), []);
        assert_eq!(state(&store, 1), Waiting);
        // It is no wake now, so there is nothing to put back.
        store.put_back(id(1), None, 6_000).unwrap();
        assert!(!store.due(6_000).unwrap().ended);

        // Somebody stopped it meanwhile.
        assert!(wake_as(&store, CHAT, 51, None, 100_000).is_some());
        store.stop(StopMessages::Message(id(1)), 100_001).unwrap();
        assert!(!store.is_woken(id(1), id(51)).unwrap());
        store.put_back(id(1), None, 100_002).unwrap();
        assert_eq!(state(&store, 1), Cancelled);
    }

    /// A person has written into the session of a helper, and that turn waits for its
    /// provider. The time of the task goes on, so the task does too.
    #[test]
    fn what_a_person_typed_does_not_hold_a_task_up_while_it_waits() {
        let store = sent(1);
        let beneath = task(3, &row(&store, 2));
        store.send(&beneath, None, &LIMITS).unwrap();
        assert!(store.start(id(3), true, 5).unwrap());
        end(&store, 2, 6);
        let helper = id(CHAT + 2);
        let typed = SessionMessage {
            state: Waiting,
            not_before_ms: Some(900_000),
            ..SessionMessage::new(id(9), Some(helper), 7)
        };
        for (number, reason) in [
            (9, SessionMessage::CANCELLED),
            (10, SessionMessage::REPLACED),
        ] {
            let typed = SessionMessage {
                id: id(number),
                turn_id: id(number),
                origin: id(number),
                ..typed.clone()
            };
            assert!(store.wait_for_provider(&typed).unwrap());
            assert!(store.due(100_000).unwrap().wakes.is_empty());
            if reason == SessionMessage::REPLACED {
                end(&store, 3, 8);
                assert_eq!(store.due(100_000).unwrap().wakes, [helper]);
                let wake = wake_as(&store, CHAT + 2, 50, Some(2), 100_000).unwrap();
                assert_eq!(wake.message, Some(id(2)));
            }
            // The person gives it up, or the turn that begins takes its place.
            store.end_wait(id(number), reason, 100_000).unwrap();
            assert_eq!(state(&store, number), Cancelled);
        }
        assert_eq!(state(&store, 2), Running);
        // No other wake begins beside that one.
        assert_eq!(wake_as(&store, CHAT + 2, 51, Some(2), i64::MAX), None);
    }

    /// Its first turn ended well, but the newest one did not.
    #[test]
    fn a_message_whose_wake_was_cut_off_ends_for_that_reason() {
        let store = sent(1);
        end(&store, 1, 1);
        end(&store, 2, 1);
        assert!(wake_as(&store, CHAT, 50, None, 5_000).is_some());
        let restarted = SessionMessage::DAEMON_RESTARTED;
        store.put_back(id(1), Some(restarted), 6_000).unwrap();
        assert!(!store.due(6_000).unwrap().ended);
        // The next message of the person has the result, so nobody is woken for it.
        assert_eq!(reads(&store, CHAT, 9, 60), [2]);
        assert!(store.due(7_000).unwrap().ended);
        let ended = row(&store, 1);
        let reason = ended.reason.as_deref();
        assert_eq!((ended.state, reason), (Interrupted, Some(restarted)));
    }

    /// Whoever stops a task that another session waits for has not stopped that one.
    #[test]
    fn a_sender_hears_of_every_end_but_not_when_it_is_stopped_itself() {
        let store = sent(3);
        store.stop(StopMessages::Session(id(CHAT + 2)), 10).unwrap();
        store
            .end_turn(id(2), Cancelled, Some("cancelled"), None, 11)
            .unwrap();
        let queued = task(5, &chat(1));
        store.send(&queued, None, &LIMITS).unwrap();
        store.stop(StopMessages::Message(id(5)), 12).unwrap();
        for number in [2, 5] {
            let row = row(&store, number);
            assert_eq!((row.state, row.reply.as_deref()), (Cancelled, Some("owed")));
        }
        store.stop(StopMessages::Session(id(CHAT)), 20).unwrap();
        store
            .end_turn(id(3), Cancelled, Some("cancelled"), None, 21)
            .unwrap();
        // Its turn had ended before it could be told.
        store.end_turn(id(4), Done, None, None, 21).unwrap();
        for number in [3, 4] {
            assert_eq!(row(&store, number).reply, None, "{number}");
        }
    }

    #[test]
    fn a_deadline_is_told_to_the_sender() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let late = SessionMessage {
            deadline_ms: Some(100),
            ..task(2, &chat(1))
        };
        store.send(&late, Some(&chat(1)), &LIMITS).unwrap();
        end(&store, 1, 50);
        let due = store.due(100).unwrap();
        assert_eq!(
            (due.stopped.len(), due.next_ms),
            (1, Some(100 + WAKE_GATHERS_MS))
        );
        let news = store.task_news(id(CHAT), None).unwrap();
        assert_eq!(
            news.ended[0].reason.as_deref(),
            Some(SessionMessage::DEADLINE)
        );
    }

    #[test]
    fn every_limit_holds_and_a_refused_task_leaves_nothing() {
        let store = sent(8);
        let more = task(20, &chat(1));
        let send = |task: &SessionMessage| store.send(task, None, &LIMITS).unwrap();
        assert_eq!(send(&more), Enqueued::SenderFull);
        end(&store, 2, 1);
        assert_eq!(send(&more), Enqueued::Saved);

        let below = task(21, &row(&store, 3));
        assert_eq!(send(&below), Enqueued::Saved);
        assert_eq!(row(&store, 21).depth, 2);
        assert_eq!(send(&task(22, &row(&store, 21))), Enqueued::TooDeep);

        // All that ever followed from message 1 counts, in whatever session.
        for number in 30..70 {
            store.finish(id(number - 1), Done, None, None, 2).unwrap();
            assert_eq!(send(&task(number, &row(&store, 4))), Enqueued::Saved);
        }
        store.finish(id(69), Done, None, None, 2).unwrap();
        assert_eq!(send(&task(80, &row(&store, 4))), Enqueued::ChainFull);

        // The message of the sender goes away with the task.
        let own = SessionMessage {
            state: Running,
            ..SessionMessage::new(id(90), Some(id(CHAT)), 0)
        };
        let refused = task(91, &own);
        assert_eq!(
            store.send(&refused, Some(&own), &LIMITS).unwrap(),
            Enqueued::SenderFull
        );
        for number in [90, 91] {
            assert_eq!(store.get(id(number)).unwrap(), None);
        }
    }

    /// A person who writes into the session of a helper does not take the results away
    /// from the task.
    #[test]
    fn results_for_a_task_go_to_the_turns_on_that_task() {
        let store = sent(1);
        let beneath = task(3, &row(&store, 2));
        store.send(&beneath, None, &LIMITS).unwrap();
        end(&store, 2, 1);
        end(&store, 3, 2);
        let session = id(CHAT + 2);
        for other in [None, Some(id(77))] {
            assert_eq!(store.task_news(session, other).unwrap().ended, []);
        }
        let news = store.task_news(session, Some(id(2))).unwrap();
        assert_eq!((news.ended.len(), news.open), (1, 0));
        assert_eq!(store.waiting_task(session).unwrap().unwrap().id, id(2));
        assert_eq!(store.waiting_task(id(CHAT)).unwrap(), None);
    }

    #[test]
    fn a_session_finds_its_own_helpers_only() {
        let store = sent(2);
        let newest = store.tasks_of(id(CHAT), 1).unwrap();
        assert_eq!(newest[0].id, id(3));
        let mut again = task(9, &chat(1));
        again.to_session = Some(id(CHAT + 2));
        store.send(&again, None, &LIMITS).unwrap();
        assert_eq!(state(&store, 9), Queued);
        let between = |sender, helper| {
            let found = store.task_between(id(sender), id(helper)).unwrap();
            found.map(|row| row.id.as_u128())
        };
        assert_eq!(between(CHAT, CHAT + 2), Some(9));
        assert_eq!(between(CHAT + 3, CHAT + 2), None);
        assert_eq!(between(CHAT, CHAT), None);
    }
}

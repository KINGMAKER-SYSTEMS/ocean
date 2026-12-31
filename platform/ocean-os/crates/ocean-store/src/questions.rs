//! Questions that a task asks whoever gave it.
//!
//! A question is a row beneath the task, sent by the session that works on it. Its
//! result is the answer, so that reaches the session like any other result
//! (`wakes.rs`), and the task is open until then (`helpers.rs`). If a session gave the
//! task, a second row tells that session of the question. It has ended already and is
//! owed to the session like the result of a task, until the question is closed.
//!
//! While a question is open, the time of its task stands still: [`PAUSED`] keeps the
//! task out of the scan for deadlines, and [`close_on`] moves its deadline on.

use ocean_core::RequestId;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use super::{
    helpers::{is_chain_full_on, owe_on},
    session_messages::{end_on, get_on, insert_on, read_row},
    Enqueued, Result, SessionMessage, SessionMessageState, SessionMessageStore, TaskLimits,
};

/// Whether the task of the outer query has asked and waits for the answer.
pub(super) const PAUSED: &str = "EXISTS (
    SELECT 1 FROM session_messages AS question
    WHERE question.parent_id = session_messages.id AND question.kind = 'question'
      AND question.finished_ms IS NULL
)";

/// These rows have just been asked to stop. Close the questions among them. A task
/// that stops with its question is measured by the deadline that it has then.
pub(super) fn close_all_on(
    conn: &Connection,
    stopped: &mut [SessionMessage],
    now: i64,
) -> Result<()> {
    let questions = stopped
        .iter()
        .filter(|row| row.kind == SessionMessage::QUESTION);
    for question in questions.cloned().collect::<Vec<_>>() {
        close_on(conn, &question, now)?;
        for task in &mut *stopped {
            if Some(task.id) == question.parent_id {
                task.deadline_ms = task.deadline_ms.map(|at| at + now - question.created_ms);
            }
        }
    }
    Ok(())
}

/// Nobody waits for the answer to this question any more: the time of its task goes on,
/// and its sender is not told of it any more.
fn close_on(conn: &Connection, question: &SessionMessage, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE session_messages
         SET deadline_ms = deadline_ms + ?2, reason = nullif(reason, ?3)
         WHERE id = ?1 AND finished_ms IS NULL",
        params![
            question.parent_id.map(|id| id.to_string()),
            now - question.created_ms,
            SessionMessage::QUESTION,
        ],
    )?;
    conn.execute(
        "DELETE FROM session_messages WHERE about = ?1",
        [question.id.to_string()],
    )?;
    Ok(())
}

/// Tell nobody any more of a question that an older Ocean has closed.
pub(super) fn forget_closed_on(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM session_messages WHERE kind = 'asked' AND about IN (
             SELECT id FROM session_messages WHERE kind = 'question' AND finished_ms IS NOT NULL
         )",
        [],
    )?;
    Ok(())
}

fn open_question_on(conn: &Connection, task: RequestId) -> Result<Option<SessionMessage>> {
    let sql = "SELECT * FROM session_messages
         WHERE parent_id = ?1 AND kind = 'question' AND finished_ms IS NULL";
    conn.prepare(sql)?
        .query_row([task.to_string()], |row| Ok(read_row(row)))
        .optional()?
        .transpose()
}

impl SessionMessageStore {
    /// The question of a task that has no answer yet.
    pub fn open_question(&self, task: RequestId) -> Result<Option<SessionMessage>> {
        open_question_on(&self.conn, task)
    }

    /// Save a question beneath its task, and tell the session that gave the task. The
    /// body has the text. `settings` are what later turns of the task run with, unless
    /// that is saved already.
    pub fn ask(
        &self,
        question: &SessionMessage,
        settings: &str,
        limits: &TaskLimits,
    ) -> Result<Enqueued> {
        let tx = self.write()?;
        let task = question.parent_id.map(|id| get_on(&tx, id)).transpose()?;
        let is_open = |task: &SessionMessage| task.state.is_open() && task.cancel_ms.is_none();
        let Some(task) = task.flatten().filter(is_open) else {
            return Ok(Enqueued::ParentEnded);
        };
        if open_question_on(&tx, task.id)?.is_some() {
            return Ok(Enqueued::AlreadyAsked);
        }
        if is_chain_full_on(&tx, task.origin, limits)? {
            return Ok(Enqueued::ChainFull);
        }
        insert_on(
            &tx,
            &SessionMessage {
                kind: SessionMessage::QUESTION.into(),
                // It has no turn, and its receiver is known by the task. With one it
                // would look like work for that session.
                to_session: None,
                state: SessionMessageState::Waiting,
                origin: task.origin,
                depth: task.depth + 1,
                ..question.clone()
            },
        )?;
        tx.execute(
            "UPDATE session_messages SET settings = coalesce(settings, ?2) WHERE id = ?1",
            params![task.id.to_string(), settings],
        )?;
        if task.from_session.is_some() {
            let now = question.created_ms;
            let news = SessionMessage {
                id: RequestId::new_v4(),
                kind: SessionMessage::ASKED.into(),
                about: Some(question.id),
                state: SessionMessageState::Done,
                reason: None,
                created_ms: now,
                finished_ms: Some(now),
                result: question.body.clone(),
                body: None,
                deadline_ms: None,
                ..task
            };
            insert_on(&tx, &news)?;
            owe_on(&tx, news.id, now)?;
        }
        tx.commit()?;
        Ok(Enqueued::Saved)
    }

    /// Answer a question. The first answer stays, and one that came too late changes
    /// nothing. Returns the question as it is now, or `None` when there is no such one.
    pub fn answer(&self, id: RequestId, text: &str, now: i64) -> Result<Option<SessionMessage>> {
        let tx = self.write()?;
        let is_question = |row: &SessionMessage| row.kind == SessionMessage::QUESTION;
        let Some(question) = get_on(&tx, id)?.filter(is_question) else {
            return Ok(None);
        };
        if question.finished_ms.is_some() {
            return Ok(Some(question));
        }
        close_on(&tx, &question, now)?;
        let result = json!({ "text": text }).to_string();
        end_on(&tx, id, SessionMessageState::Done, None, Some(&result), now)?;
        let answered = get_on(&tx, id)?;
        tx.commit()?;
        Ok(answered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StopMessages, WAKE_GATHERS_MS};
    use ocean_core::SessionId;
    use SessionMessageState::{Cancelled, Done, Failed, Running, Waiting};

    const LIMITS: TaskLimits = TaskLimits {
        queued: 16,
        depth: 2,
        open: 8,
        chain: 50,
    };
    const CHAT: SessionId = SessionId::from_u128(100);
    const HELPER: SessionId = SessionId::from_u128(102);
    const HOUR: i64 = 3_600_000;

    fn id(id: u128) -> RequestId {
        RequestId::from_u128(id)
    }

    /// The chat with message 1 has given task 2 to a helper, for an hour. Both run.
    fn sent() -> SessionMessageStore {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let own = SessionMessage {
            state: Running,
            ..SessionMessage::new(id(1), Some(CHAT), 0)
        };
        let task = SessionMessage {
            from_session: Some(CHAT),
            parent_id: Some(id(1)),
            settings: Some("{}".into()),
            deadline_ms: Some(HOUR),
            ..SessionMessage::new(id(2), Some(HELPER), 0)
        };
        let sent = store.send(&task, Some(&own), &LIMITS).unwrap();
        assert_eq!(sent, Enqueued::Saved);
        assert!(store.start(id(2), true, 0).unwrap());
        store.end_turn(id(1), Done, None, None, 1).unwrap();
        store
    }

    fn ask(store: &SessionMessageStore, number: u128, task: u128, now: i64) -> Enqueued {
        let question = SessionMessage {
            from_session: store.get(id(task)).unwrap().unwrap().to_session,
            parent_id: Some(id(task)),
            body: Some(r#"{"text":"which one?"}"#.into()),
            deadline_ms: Some(now + 24 * HOUR),
            ..SessionMessage::new(id(number), None, now)
        };
        store.ask(&question, "{}", &LIMITS).unwrap()
    }

    /// Task 2 has asked question 3 at this time, and its turn has ended.
    fn asked(now: i64) -> SessionMessageStore {
        let store = sent();
        assert_eq!(ask(&store, 3, 2, now), Enqueued::Saved);
        store.end_turn(id(2), Done, None, None, now).unwrap();
        store
    }

    fn row(store: &SessionMessageStore, number: u128) -> SessionMessage {
        store.get(id(number)).unwrap().unwrap()
    }

    fn told(store: &SessionMessageStore, session: SessionId, message: u128) -> Vec<SessionMessage> {
        store.task_news(session, Some(id(message))).unwrap().ended
    }

    #[test]
    fn a_question_is_told_to_the_chat_and_the_answer_to_the_helper() {
        let store = asked(1_000);
        let task = row(&store, 2);
        assert_eq!(
            (task.state, task.reason.as_deref()),
            (Waiting, Some("question"))
        );
        let question = row(&store, 3);
        assert_eq!((question.state, question.depth), (Waiting, 2));
        assert_eq!((question.origin, question.to_session), (id(1), None));
        assert_eq!(store.open_question(id(2)).unwrap(), Some(question));

        let due = store.due(1_000 + WAKE_GATHERS_MS).unwrap();
        assert_eq!((due.wakes, due.ended), (vec![CHAT], false));
        let news = told(&store, CHAT, 1);
        assert_eq!((news.len(), news[0].about), (1, Some(id(3))));
        assert_eq!(news[0].result.as_deref(), Some(r#"{"text":"which one?"}"#));

        let answered = store.answer(id(3), "the \"second\"", 5_000).unwrap();
        let answered = answered.unwrap();
        assert_eq!((answered.state, answered.finished_ms), (Done, Some(5_000)));
        assert_eq!(
            answered.result.as_deref(),
            Some(r#"{"text":"the \"second\""}"#)
        );
        assert_eq!(told(&store, CHAT, 1), [], "it is no news any more");
        assert_eq!(told(&store, HELPER, 2), [answered]);
        assert_eq!(store.due(8_000).unwrap().wakes, [HELPER]);
        let task = row(&store, 2);
        assert_eq!((task.state, task.reason), (Waiting, None));
    }

    #[test]
    fn the_first_answer_wins_and_only_a_question_has_one() {
        let store = asked(0);
        let first = store.answer(id(3), "yes", 1).unwrap();
        assert_eq!(store.answer(id(3), "no", 2).unwrap(), first);
        assert_eq!(store.answer(id(2), "no", 2).unwrap(), None);
        assert_eq!(store.answer(id(9), "no", 2).unwrap(), None);
        // The next one may come only now.
        assert_eq!(ask(&store, 4, 2, 10), Enqueued::Saved);
        assert_eq!(ask(&store, 5, 2, 10), Enqueued::AlreadyAsked);
        store.stop(StopMessages::Message(id(2)), 11).unwrap();
        assert_eq!(ask(&store, 5, 2, 12), Enqueued::ParentEnded);
        let late = store.answer(id(4), "yes", 13).unwrap().unwrap();
        assert_eq!((late.state, late.result), (Cancelled, None));
        let news = told(&store, CHAT, 1);
        assert_eq!(
            (news.len(), news[0].id),
            (1, id(2)),
            "only the end of the task"
        );
    }

    #[test]
    fn the_time_of_a_task_stands_still_while_it_waits_for_an_answer() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let store = SessionMessageStore::open(&path).unwrap();
        for row in [
            SessionMessage {
                state: Running,
                deadline_ms: Some(HOUR),
                ..SessionMessage::new(id(2), Some(HELPER), 0)
            },
            SessionMessage::new(id(9), Some(CHAT), 0),
        ] {
            store.insert(&row).unwrap();
        }
        let half = HOUR / 2;
        assert_eq!(ask(&store, 3, 2, half), Enqueued::Saved);
        store.end_turn(id(2), Done, None, None, half).unwrap();
        // The answer comes two hours later, and the daemon was restarted meanwhile.
        let store = SessionMessageStore::open(&path).unwrap();
        let due = store.due(half + 2 * HOUR).unwrap();
        assert_eq!((due.stopped, due.next_ms), (vec![], Some(half + 24 * HOUR)));
        store.answer(id(3), "yes", half + 2 * HOUR).unwrap();
        assert_eq!(row(&store, 2).deadline_ms, Some(3 * HOUR));
        assert_eq!(store.due(3 * HOUR - 1).unwrap().stopped, []);
        assert_eq!(store.due(3 * HOUR).unwrap().stopped.len(), 1);
        assert_eq!(row(&store, 2).reason.as_deref(), Some("deadline"));
    }

    #[test]
    fn nobody_has_to_answer_for_ever() {
        let store = asked(0);
        assert_eq!(store.due(24 * HOUR - 1).unwrap().stopped, []);
        let due = store.due(24 * HOUR).unwrap();
        assert_eq!(due.stopped.len(), 1);
        let closed = row(&store, 3);
        assert_eq!(
            (closed.state, closed.reason.as_deref()),
            (Failed, Some(SessionMessage::DEADLINE))
        );
        assert_eq!(row(&store, 2).deadline_ms, Some(25 * HOUR));
        assert_eq!(told(&store, HELPER, 2), [closed]);
        assert_eq!(told(&store, CHAT, 1), []);
    }

    /// Somebody stops it after more than an hour, and that is not its deadline.
    #[test]
    fn the_end_of_a_task_closes_its_question() {
        for which in [
            StopMessages::Message(id(2)),
            StopMessages::Message(id(1)),
            StopMessages::Session(HELPER),
            StopMessages::SessionOf(id(2)),
            StopMessages::SessionWithJobs(CHAT),
        ] {
            let store = asked(0);
            store.stop(which, 2 * HOUR).unwrap();
            for number in [2, 3] {
                let row = row(&store, number);
                let end = (row.state, row.reason.as_deref());
                assert_eq!(end, (Cancelled, Some("cancelled")), "{which:?}, {number}");
            }
            assert_eq!(told(&store, HELPER, 2), []);
            assert_eq!(store.due(i64::MAX).unwrap().next_ms, None);
        }
        // Its turn still runs, and is told to stop.
        let store = sent();
        ask(&store, 3, 2, 0);
        store.stop(StopMessages::Message(id(2)), 2 * HOUR).unwrap();
        assert_eq!(
            row(&store, 2).stopped(),
            Some((Cancelled, SessionMessage::CANCELLED))
        );
        // A turn that a restart cannot resume.
        let store = sent();
        ask(&store, 3, 2, 0);
        let interrupted = SessionMessageState::Interrupted;
        store.finish(id(2), interrupted, None, None, 1).unwrap();
        assert_eq!(row(&store, 3).state, Cancelled);
    }

    /// A question is no task: a helper cannot give the chat one because it has asked it
    /// something, and no limit on tasks counts it but the one for the chain.
    #[test]
    fn a_question_is_no_task() {
        let store = asked(0);
        assert_eq!(store.task_between(HELPER, CHAT).unwrap(), None);
        assert_eq!(store.tasks_of(HELPER, 9).unwrap(), []);
        let tasks = store.tasks_of(CHAT, 9).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(
            store.task_between(CHAT, HELPER).unwrap(),
            Some(tasks[0].clone())
        );
        assert_eq!(store.task_news(HELPER, None).unwrap().open, 0);
        let listed = store.list(None, None, 9, None).unwrap();
        let mut kinds: Vec<_> = listed.iter().map(|row| row.kind.as_str()).collect();
        kinds.sort_unstable();
        assert_eq!(kinds, ["question", "task", "task"]);
        for number in 4..52 {
            store.answer(id(number - 1), "yes", 1).unwrap();
            assert_eq!(ask(&store, number, 2, 1), Enqueued::Saved, "{number}");
        }
        store.answer(id(51), "yes", 1).unwrap();
        assert_eq!(ask(&store, 52, 2, 1), Enqueued::ChainFull);
    }

    /// A program gave this task. It looks for the question itself, and the task has its
    /// settings from now on.
    #[test]
    fn a_question_to_a_program_is_told_to_no_session() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let task = SessionMessage {
            state: Running,
            ..SessionMessage::new(id(2), Some(HELPER), 0)
        };
        store.insert(&task).unwrap();
        assert_eq!(ask(&store, 3, 2, 0), Enqueued::Saved);
        store.end_turn(id(2), Done, None, None, 1).unwrap();
        assert!(store.due(HOUR).unwrap().wakes.is_empty());
        assert_eq!(row(&store, 2).settings.as_deref(), Some("{}"));
        assert_eq!(store.waiting_task(HELPER).unwrap(), None);
        store.answer(id(3), "yes", HOUR).unwrap();
        assert_eq!(store.due(HOUR + 3_000).unwrap().wakes, [HELPER]);
        assert_eq!(store.waiting_task(HELPER).unwrap().unwrap().id, id(2));
        assert_eq!(
            told(&store, HELPER, 9),
            [],
            "another message of the session"
        );
        assert_eq!(told(&store, HELPER, 2).len(), 1);
    }
}

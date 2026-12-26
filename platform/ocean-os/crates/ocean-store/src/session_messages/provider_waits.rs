//! Messages whose turn stopped because no provider could serve it. Such a row is
//! `waiting` and has a time before which it does not go on.
//!
//! What it has sent can be open as well (`helpers.rs`). Then it waits for both, and for
//! the provider first: its next turn gets what has come meanwhile, so its session is not
//! woken before (`wakes.rs`). When no turn goes on with it, what it has sent goes on all
//! the same, and the message stays open for that (`wait_on` in `helpers.rs`). Only a
//! deadline and a stop of the message or its session take everything along.

use ocean_core::RequestId;
use rusqlite::{params, Connection};

use super::{
    get_on, insert_on, read_row, stop_on, wakes, Result, SessionMessage, SessionMessageState,
    SessionMessageStore, WITHOUT_JOBS,
};
use crate::helpers;

/// The rows that wait for a provider.
pub(crate) const WAITS: &str =
    "finished_ms IS NULL AND state = 'waiting' AND not_before_ms IS NOT NULL";

/// The deadline that a message came with. While it waits for a provider, its row has the
/// end of that wait, and its request has what was there before.
pub(crate) const OWN_DEADLINE: &str = "CASE
     WHEN state = 'waiting' AND not_before_ms IS NOT NULL AND json_valid(body)
     THEN json_extract(body, '$.wait.deadline_ms') ELSE deadline_ms END";

/// End what matches `overdue` and waits for a provider, with all beneath but its jobs:
/// that a chat could not go on is no reason to stop those. Nobody goes on with its work
/// now, so what it is owed waits for its next turn. Returned as by
/// [`SessionMessageStore::stop`].
pub(super) fn end_overdue_on(
    conn: &Connection,
    overdue: &str,
    now: i64,
) -> Result<Vec<SessionMessage>> {
    let waits = format!("{overdue} AND {WAITS}");
    let stopped = stop_on(conn, &waits, WITHOUT_JOBS, now, now)?;
    for session in stopped.iter().filter_map(|message| message.to_session) {
        wakes::let_rest_on(conn, session)?;
    }
    Ok(stopped)
}

impl SessionMessage {
    /// Why a message waits.
    pub const PROVIDER_LIMIT: &str = "provider_limit";
    /// The reason of a message that ended because its chat went on without it.
    pub const REPLACED: &str = "replaced";

    /// Whether it goes on when a provider can serve it again. It can wait for what it
    /// has sent as well.
    pub fn waits_for_provider(&self) -> bool {
        self.state == SessionMessageState::Waiting && self.not_before_ms.is_some()
    }
}

impl SessionMessageStore {
    /// Save that the turn of a message has ended and goes on at `not_before_ms`. A
    /// turn without a row gets this one. False when the message was asked to stop.
    pub fn wait_for_provider(&self, message: &SessionMessage) -> Result<bool> {
        let tx = self.write()?;
        let id = message.id.to_string();
        let waits = match get_on(&tx, message.id)? {
            Some(_) => {
                tx.execute(
                    "UPDATE session_messages
                     SET state = 'waiting', reason = ?2, body = ?3, not_before_ms = ?4,
                         deadline_ms = ?5
                     WHERE id = ?1 AND state = 'running' AND cancel_ms IS NULL",
                    params![
                        id,
                        message.reason,
                        message.body,
                        message.not_before_ms,
                        message.deadline_ms,
                    ],
                )? == 1
            }
            None => {
                insert_on(&tx, message)?;
                true
            }
        };
        tx.commit()?;
        Ok(waits)
    }

    /// The messages that wait for a provider, with their requests.
    pub fn provider_waits(&self) -> Result<Vec<SessionMessage>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT * FROM session_messages INDEXED BY session_messages_unfinished WHERE {WAITS}"
        ))?;
        let rows = statement.query_map([], |row| Ok(read_row(row)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .collect()
    }

    /// Let a waiting message go on at another time, with this request. False when it
    /// no longer waits.
    pub fn change_wait(&self, id: RequestId, body: &str, not_before_ms: i64) -> Result<bool> {
        let changed = self.conn.execute(
            &format!(
                "UPDATE session_messages SET body = ?2, not_before_ms = ?3
                 WHERE id = ?1 AND {WAITS}"
            ),
            params![id.to_string(), body, not_before_ms],
        )?;
        Ok(changed == 1)
    }

    /// Give a waiting message its next turn, which ends at its own `deadline_ms` if it
    /// has one. It keeps its request only if a restart may `resume` it. False when it
    /// no longer waits.
    pub fn go_on(
        &self,
        id: RequestId,
        turn_id: RequestId,
        resume: bool,
        deadline_ms: Option<i64>,
        now: i64,
    ) -> Result<bool> {
        let tx = self.write()?;
        // What its last turn was told is this one's to answer, and if Ocean cuts this one
        // off, all of it is owed again, also what a model has read.
        tx.execute(
            "UPDATE session_messages SET reply_turn = ?2
             WHERE reply_turn = (SELECT turn_id FROM session_messages WHERE id = ?1)",
            params![id.to_string(), turn_id.to_string()],
        )?;
        let went_on = tx.execute(
            &format!(
                "UPDATE session_messages
                 SET state = 'running', reason = NULL, turn_id = ?2, attempt = attempt + 1,
                     started_ms = ?3, not_before_ms = NULL, deadline_ms = ?5,
                     body = CASE WHEN ?4 THEN body END
                 WHERE id = ?1 AND {WAITS}"
            ),
            params![
                id.to_string(),
                turn_id.to_string(),
                now,
                resume,
                deadline_ms
            ],
        )?;
        if went_on == 1 {
            tx.commit()?;
        }
        Ok(went_on == 1)
    }

    /// No turn goes on with a message that waits for a provider: a person cancelled that,
    /// or its chat has gone on without it ([`SessionMessage::REPLACED`]). What it has sent
    /// goes on, and so do its jobs. The message ends for this `reason`, at once or when
    /// nothing beneath it is open any more. A chat whose wait was cancelled rests until
    /// somebody writes to it. Returned as by [`Self::stop`].
    pub fn end_wait(&self, id: RequestId, reason: &str, now: i64) -> Result<Vec<SessionMessage>> {
        let tx = self.write()?;
        let Some(row) = get_on(&tx, id)?.filter(SessionMessage::waits_for_provider) else {
            return Ok(Vec::new());
        };
        if let Some(session) = row
            .to_session
            .filter(|_| reason == SessionMessage::CANCELLED)
        {
            wakes::rest_on(&tx, session, now)?;
        }
        let mut stopped = Vec::new();
        if !helpers::wait_on(&tx, id, Some(reason), None)? {
            stopped = stop_on(&tx, "id = ?1", WITHOUT_JOBS, id.to_string(), now)?;
            for message in &mut stopped {
                if message.state == SessionMessageState::Cancelled {
                    message.reason = Some(reason.into());
                    tx.execute(
                        "UPDATE session_messages SET reason = ?2 WHERE id = ?1",
                        params![message.id.to_string(), message.reason],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(stopped)
    }

    /// Whether a person has cancelled the wait of this message, by its id or that of its
    /// last turn, and it is still open for what it has sent.
    pub fn rests_after_cancel(&self, id: RequestId) -> Result<bool> {
        let sql = "SELECT EXISTS (
            SELECT 1 FROM session_messages INDEXED BY session_messages_unfinished
            WHERE finished_ms IS NULL AND state = 'waiting' AND reason = ?2
              AND ?1 IN (id, turn_id)
        )";
        let values = params![id.to_string(), SessionMessage::CANCELLED];
        Ok(self.conn.query_row(sql, values, |row| row.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{enqueue, message, queued, row};
    use super::*;
    use crate::StopMessages;
    use ocean_core::SessionId;

    fn session(id: u128) -> SessionId {
        SessionId::from_u128(id)
    }

    /// The turn of message `id` stopped at 100 and goes on at `until`.
    fn waiting(id: u128, chat: u128, until: i64) -> SessionMessage {
        SessionMessage {
            to_session: Some(session(chat)),
            started_ms: Some(50),
            reason: Some(SessionMessage::PROVIDER_LIMIT.into()),
            body: Some("request".into()),
            not_before_ms: Some(until),
            deadline_ms: Some(until + 1000),
            ..message(id, SessionMessageState::Waiting)
        }
    }

    #[test]
    fn a_turn_waits_with_or_without_a_row_and_goes_on_once() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let mut running = message(1, SessionMessageState::Running);
        running.to_session = Some(session(7));
        store.insert(&running).unwrap();
        assert!(store.wait_for_provider(&waiting(1, 7, 500)).unwrap());
        assert!(store.wait_for_provider(&waiting(2, 8, 600)).unwrap());
        assert_eq!(store.provider_waits().unwrap().len(), 2);
        assert_eq!(row(&store, 2), waiting(2, 8, 600));

        // Nothing else starts in that session meanwhile.
        enqueue(&store, &queued(3, 7, 200));
        assert!(store.due(550).unwrap().ready.is_empty());

        assert!(store.change_wait(row(&store, 1).id, "other", 300).unwrap());
        let next = RequestId::from_u128(11);
        let go_on = |id, resume, now| store.go_on(row(&store, id).id, next, resume, None, now);
        assert!(go_on(1, true, 310).unwrap());
        assert!(!go_on(1, true, 311).unwrap());
        assert!(!store.change_wait(row(&store, 1).id, "late", 1).unwrap());
        let went_on = row(&store, 1);
        assert_eq!(
            (went_on.state, went_on.turn_id, went_on.attempt),
            (SessionMessageState::Running, next, 2)
        );
        assert_eq!(went_on.body.as_deref(), Some("other"));
        assert_eq!((went_on.not_before_ms, went_on.deadline_ms), (None, None));
        assert!(go_on(2, false, 700).unwrap());
        assert_eq!(row(&store, 2).body, None);
    }

    /// A server that the chat has started outlives the turn that waits.
    #[test]
    fn the_jobs_of_a_chat_go_on_when_its_wait_is_over() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        for (id, chat) in [(1, 7), (2, 8), (3, 9)] {
            store.wait_for_provider(&waiting(id, chat, 500)).unwrap();
            let job = crate::Job {
                number: 0,
                id: RequestId::from_u128(id + 20),
                session: session(chat),
                turn: RequestId::from_u128(id),
                call: "call".into(),
                message: Some(RequestId::from_u128(id)),
                device: None,
                command: "serve".into(),
                folder: "/project".into(),
                state: crate::JobState::Running,
                exit: None,
                started_ms: 60,
                finished_ms: None,
                background: true,
                wait: None,
            };
            store.create_job(&job, 64).unwrap().unwrap();
            assert!(!store.detach_job(job.id).unwrap());
        }
        for (id, reason) in [
            (1, SessionMessage::REPLACED),
            (2, SessionMessage::CANCELLED),
        ] {
            let id = RequestId::from_u128(id);
            assert_eq!(store.end_wait(id, reason, 120).unwrap().len(), 1);
        }
        assert_eq!(store.due(1500).unwrap().stopped.len(), 1);
        use SessionMessageState::{Cancelled, Failed};
        for (id, ended) in [(1, Cancelled), (2, Cancelled), (3, Failed)] {
            assert_eq!(row(&store, id).state, ended);
            let job = row(&store, id + 20);
            assert_eq!((job.state.is_open(), job.cancel_ms), (true, None));
            assert_eq!(job.parent_id, Some(RequestId::from_u128(id)));
        }
    }

    #[test]
    fn a_stopped_turn_does_not_wait_and_a_waiting_one_can_be_stopped() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let mut running = message(1, SessionMessageState::Running);
        running.to_session = Some(session(7));
        store.insert(&running).unwrap();
        store.stop(StopMessages::Message(running.id), 90).unwrap();
        assert!(!store.wait_for_provider(&waiting(1, 7, 500)).unwrap());
        assert_eq!(row(&store, 1).state, SessionMessageState::Running);

        for (id, chat) in [(2, 8), (3, 9), (4, 10)] {
            store.wait_for_provider(&waiting(id, chat, 500)).unwrap();
        }
        store.stop(StopMessages::Session(session(8)), 110).unwrap();
        let replace = |now| {
            let id = RequestId::from_u128(3);
            store.end_wait(id, SessionMessage::REPLACED, now).unwrap()
        };
        assert_eq!(replace(120).len(), 1);
        assert_eq!(replace(121).len(), 0);
        store.due(1500).unwrap();
        let ended = [2, 3, 4].map(|id| {
            let row = row(&store, id);
            assert_eq!(row.body, None);
            (row.state, row.reason.unwrap())
        });
        use SessionMessageState::{Cancelled, Failed};
        assert_eq!(
            ended,
            [
                (Cancelled, "cancelled".into()),
                (Cancelled, "replaced".into()),
                (Failed, "deadline".into())
            ]
        );
    }
}

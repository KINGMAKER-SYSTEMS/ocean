//! Messages whose turn stopped because no provider could serve it. Such a row is
//! `waiting` and has a time before which it does not go on.

use ocean_core::{RequestId, SessionId};
use rusqlite::params;

use super::{
    get_on, insert_on, read_row, stop_on, Result, SessionMessage, SessionMessageState,
    SessionMessageStore, WITHOUT_JOBS,
};

/// The rows that wait for a provider.
pub(super) const WAITS: &str =
    "finished_ms IS NULL AND state = 'waiting' AND not_before_ms IS NOT NULL";

impl SessionMessage {
    /// Why a message waits.
    pub const PROVIDER_LIMIT: &str = "provider_limit";
    /// The reason of a message that ended because its chat went on without it.
    pub const REPLACED: &str = "replaced";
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
        let went_on = self.conn.execute(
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
        Ok(went_on == 1)
    }

    /// End what waits for a provider in a session that goes on without it, with all
    /// beneath but its jobs. Returned as by [`Self::stop`].
    pub fn replace_wait(&self, session: SessionId, now: i64) -> Result<Vec<SessionMessage>> {
        let tx = self.write()?;
        let top = format!("to_session = ?1 AND {WAITS}");
        let mut stopped = stop_on(&tx, &top, WITHOUT_JOBS, session.to_string(), now)?;
        for message in &mut stopped {
            if message.to_session == Some(session)
                && message.state == SessionMessageState::Cancelled
            {
                message.reason = Some(SessionMessage::REPLACED.into());
                tx.execute(
                    "UPDATE session_messages SET reason = ?2 WHERE id = ?1",
                    params![message.id.to_string(), message.reason],
                )?;
            }
        }
        tx.commit()?;
        Ok(stopped)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{enqueue, message, queued, row};
    use super::*;
    use crate::StopMessages;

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
            };
            store.create_job(&job, 64).unwrap().unwrap();
            assert!(!store.detach_job(job.id).unwrap());
        }
        assert_eq!(store.replace_wait(session(7), 120).unwrap().len(), 1);
        let cancel = StopMessages::SessionOf(RequestId::from_u128(2));
        assert_eq!(store.stop(cancel, 120).unwrap().len(), 1);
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
        assert_eq!(store.replace_wait(session(9), 120).unwrap().len(), 1);
        assert_eq!(store.replace_wait(session(9), 121).unwrap().len(), 0);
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

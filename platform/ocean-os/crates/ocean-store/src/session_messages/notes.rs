//! Notes: rows that tell a session something and expect nothing back.
//!
//! A note has the shape of the `asked` row (`questions.rs`): `done`, with `finished_ms` and
//! the text in `result`. It has no `reply`, so no task news owes it, no wake plans it and
//! no turn starts for it. It is read when `started_ms` is set, and `NULL` there means
//! unread. A note that stays unread for [`NOTE_DAYS`] days is deleted by `expire_notes`,
//! which gets its time as an argument.

use ocean_core::{RequestId, SessionId};
use rusqlite::params;

use super::{
    insert_on, read_row, Result, SessionMessage, SessionMessageState, SessionMessageStore,
};

/// How many days a note may stay unread.
pub const NOTE_DAYS: u64 = 7;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

impl SessionMessageStore {
    /// Save a note for `receiver`. `note` has the id, the sender and the time of
    /// `created_ms`, and `text` is the body. It starts no turn and joins no chain.
    /// Fails if the id is taken.
    pub fn save_note(&self, note: &SessionMessage, receiver: SessionId, text: &str) -> Result<()> {
        insert_on(
            &self.conn,
            &SessionMessage {
                kind: SessionMessage::NOTE.into(),
                to_session: Some(receiver),
                state: SessionMessageState::Done,
                reason: None,
                started_ms: None,
                finished_ms: Some(note.created_ms),
                result: Some(text.into()),
                body: None,
                cancel_ms: None,
                parent_id: None,
                origin: note.id,
                depth: 0,
                deadline_ms: None,
                not_before_ms: None,
                reply: None,
                settings: None,
                woken: false,
                about: None,
                ..note.clone()
            },
        )
    }

    /// The notes for this session that nobody has read, oldest first.
    pub fn unread_notes(&self, receiver: SessionId) -> Result<Vec<SessionMessage>> {
        let mut statement = self.conn.prepare(
            "SELECT * FROM session_messages
             WHERE kind = 'note' AND to_session = ?1 AND started_ms IS NULL
             ORDER BY created_ms, rowid",
        )?;
        let rows = statement.query_map([receiver.to_string()], |row| Ok(read_row(row)))?;
        rows.map(|row| row?).collect()
    }

    /// Mark a note read at `now`. Whether it was an unread note.
    pub fn mark_note_read(&self, id: RequestId, now: i64) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE session_messages SET started_ms = ?2
             WHERE id = ?1 AND kind = 'note' AND started_ms IS NULL",
            params![id.to_string(), now],
        )?;
        Ok(changed > 0)
    }

    /// Delete the notes that were unread for more than [`NOTE_DAYS`] days at `now`, and
    /// return how many. Notes that were read stay until `clean_up`.
    pub fn expire_notes(&self, now: i64) -> Result<usize> {
        let before = now.saturating_sub((NOTE_DAYS as i64).saturating_mul(DAY_MS));
        Ok(self.conn.execute(
            "DELETE FROM session_messages
             WHERE kind = 'note' AND started_ms IS NULL AND created_ms < ?1",
            [before],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::message;
    use super::*;

    const SENDER: u128 = 3;
    const RECEIVER: u128 = 4;

    fn session(id: u128) -> SessionId {
        SessionId::from_u128(id)
    }

    fn note(id: u128, created_ms: i64) -> SessionMessage {
        SessionMessage {
            from_session: Some(session(SENDER)),
            to_session: None,
            created_ms,
            ..message(id, SessionMessageState::Done)
        }
    }

    fn save(store: &SessionMessageStore, id: u128, created_ms: i64, to: u128) {
        store
            .save_note(&note(id, created_ms), session(to), &format!("text {id}"))
            .unwrap();
    }

    fn unread(store: &SessionMessageStore) -> Vec<u128> {
        let notes = store.unread_notes(session(RECEIVER)).unwrap();
        notes.iter().map(|note| note.id.as_u128()).collect()
    }

    #[test]
    fn unread_notes_come_oldest_first_for_one_receiver() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        save(&store, 1, 3_000, RECEIVER);
        save(&store, 2, 1_000, RECEIVER);
        save(&store, 3, 2_000, RECEIVER);
        save(&store, 4, 500, 9);
        assert_eq!(unread(&store), [2, 3, 1]);
        let first = store.get(RequestId::from_u128(2)).unwrap().unwrap();
        assert_eq!(first.kind, SessionMessage::NOTE);
        assert_eq!(first.state, SessionMessageState::Done);
        assert_eq!(first.finished_ms, Some(1_000));
        assert_eq!(first.result.as_deref(), Some("text 2"));
        assert_eq!(first.reply, None);
    }

    #[test]
    fn a_note_that_was_read_leaves_the_unread_list() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        save(&store, 1, 1_000, RECEIVER);
        save(&store, 2, 2_000, RECEIVER);
        assert!(store
            .mark_note_read(RequestId::from_u128(1), 5_000)
            .unwrap());
        assert_eq!(unread(&store), [2]);
        assert!(!store
            .mark_note_read(RequestId::from_u128(1), 6_000)
            .unwrap());
        assert!(!store
            .mark_note_read(RequestId::from_u128(99), 6_000)
            .unwrap());
    }

    #[test]
    fn expiry_deletes_only_unread_notes_older_than_the_window() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        let week = NOTE_DAYS as i64 * DAY_MS;
        let now = 100 * DAY_MS;
        save(&store, 1, now - week - 1, RECEIVER); // too old
        save(&store, 2, now - week - 2, RECEIVER); // too old, but read
        save(&store, 3, now - week, RECEIVER); // exactly the window
        save(&store, 4, now - 1_000, RECEIVER); // new
        assert!(store
            .mark_note_read(RequestId::from_u128(2), now - 5)
            .unwrap());
        assert_eq!(store.expire_notes(now).unwrap(), 1);
        assert_eq!(unread(&store), [3, 4]);
        assert!(store.get(RequestId::from_u128(1)).unwrap().is_none());
        assert!(store.get(RequestId::from_u128(2)).unwrap().is_some());
        assert_eq!(store.expire_notes(now).unwrap(), 0);
    }

    #[test]
    fn a_note_is_no_task_and_starts_nothing() {
        let store = SessionMessageStore::open_in_memory().unwrap();
        save(&store, 1, 1_000, RECEIVER);
        let news = store.task_news(session(SENDER), None).unwrap();
        assert!(news.ended.is_empty());
        assert_eq!(news.open, 0);
        assert!(store
            .task_news(session(RECEIVER), None)
            .unwrap()
            .ended
            .is_empty());
        assert!(store.list(None, None, 10, None).unwrap().is_empty());
        assert!(store
            .list(Some(session(RECEIVER)), None, 10, None)
            .unwrap()
            .is_empty());
        assert!(store.waiting_task(session(RECEIVER)).unwrap().is_none());
        assert!(store
            .task_between(session(SENDER), session(RECEIVER))
            .unwrap()
            .is_none());
        let due = store.due(10_000_000).unwrap();
        assert!(due.ready.is_empty() && due.wakes.is_empty() && due.stopped.is_empty());
        assert!(!due.ended);
        assert_eq!(due.next_ms, None);
    }
}

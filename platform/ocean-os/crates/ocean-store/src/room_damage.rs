//! A message of a shared room that cannot be shown. A line in the room says so,
//! and the room goes on behind it.

use chrono::{DateTime, Utc};
use ocean_core::{RoomKey, RoomMessage, RoomMessageKind, RoomParticipantKind};
use rusqlite::{params, TransactionBehavior};

use super::{write_u64_text, MessageDraft, Result, RoomStoreError, SqliteRoomStore};

/// What is known of a confirmed message that cannot be shown.
#[derive(Debug, Clone)]
pub struct DamagedEvent {
    /// Its number in the ledger, which the room moves to.
    pub global_sequence: u64,
    /// Who sent it: the source and the number there.
    pub producer: Option<(String, u64)>,
    /// The line that stands in its place. It must not quote the message.
    pub note: String,
}

impl SqliteRoomStore {
    /// Writes the line and moves the room behind the message, both or neither.
    /// None when the room is there already. If this Ocean sent the message, it
    /// leaves the outbox like any other that the ledger has.
    pub fn step_past_damaged_event(
        &mut self,
        key: &RoomKey,
        event: &DamagedEvent,
        now: DateTime<Utc>,
    ) -> Result<Option<RoomMessage>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::room_is_open_on(&tx, key)? {
            return Err(RoomStoreError::UnknownRoom(key.clone()));
        }
        let position = Self::confirmed_position_on(&tx, key)?;
        if position.is_some_and(|position| event.global_sequence <= position) {
            return Ok(None);
        }
        let line = MessageDraft::marker(
            "system",
            RoomParticipantKind::System,
            RoomMessageKind::System,
            &event.note,
        );
        let message = Self::insert_message_on(&tx, key, line, now)?;
        if let Some((source_id, source_sequence)) = &event.producer {
            tx.execute(
                "DELETE FROM outbox
                  WHERE room_id = ?1 AND source_id = ?2 AND source_sequence = ?3",
                params![key.as_str(), source_id, write_u64_text(*source_sequence)],
            )?;
        }
        tx.execute(
            "UPDATE room_access SET confirmed_sequence = ?2 WHERE room_id = ?1",
            params![key.as_str(), write_u64_text(event.global_sequence)],
        )?;
        Self::touch_on(&tx, key, now)?;
        tx.commit()?;
        Ok(Some(message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RoomStore;
    use serde_json::json;

    fn shared_room() -> (SqliteRoomStore, RoomKey) {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let key = RoomKey::new("r");
        store.create(key.clone(), "R", None, Utc::now()).unwrap();
        store
            .update_room_access_safe(&key, None, None, Some(4))
            .unwrap();
        (store, key)
    }

    fn damaged(global_sequence: u64) -> DamagedEvent {
        DamagedEvent {
            global_sequence,
            producer: None,
            note: "could not be shown".into(),
        }
    }

    fn position(store: &SqliteRoomStore, key: &RoomKey) -> Option<u64> {
        let access = store.room_access(key).unwrap();
        access.last_confirmed_global_sequence
    }

    #[test]
    fn a_damaged_message_leaves_one_line_and_the_new_position() {
        let (mut store, key) = shared_room();

        let line = store
            .step_past_damaged_event(&key, &damaged(9), Utc::now())
            .unwrap()
            .unwrap();
        assert_eq!(line.author_kind, RoomParticipantKind::System);
        assert_eq!(position(&store, &key), Some(9));

        // The same one again, and one from before the position.
        for sequence in [9, 3] {
            let again = store.step_past_damaged_event(&key, &damaged(sequence), Utc::now());
            assert!(again.unwrap().is_none());
        }
        assert_eq!(position(&store, &key), Some(9));
        assert_eq!(store.transcript(&key, None).unwrap().len(), 1);
    }

    #[test]
    fn the_line_and_the_position_are_saved_together_or_not_at_all() {
        let (mut store, key) = shared_room();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER fail BEFORE UPDATE ON room_access
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();

        assert!(store
            .step_past_damaged_event(&key, &damaged(9), Utc::now())
            .is_err());

        assert_eq!(position(&store, &key), Some(4));
        assert!(store.transcript(&key, None).unwrap().is_empty());
    }

    #[test]
    fn a_damaged_message_from_here_leaves_the_outbox_and_no_other_does() {
        let (mut store, key) = shared_room();
        let mut sent = ["one", "two"].map(|id| {
            store
                .allocate_outbox_pending(&key, "ann", id, "message", json!({"body": id}), vec![])
                .unwrap()
        });
        let event = DamagedEvent {
            producer: Some((sent[0].source_id.clone(), sent[0].source_sequence)),
            ..damaged(9)
        };

        store
            .step_past_damaged_event(&key, &event, Utc::now())
            .unwrap();

        sent.rotate_left(1);
        assert_eq!(store.pending_outbox(&key).unwrap(), sent[..1]);
    }

    #[test]
    fn a_room_that_is_closed_or_not_shared_takes_no_line() {
        let (mut store, key) = shared_room();
        store.close(&key).unwrap();
        assert!(matches!(
            store.step_past_damaged_event(&key, &damaged(9), Utc::now()),
            Err(RoomStoreError::UnknownRoom(_))
        ));
        let local = RoomKey::new("local");
        store.create(local.clone(), "L", None, Utc::now()).unwrap();
        assert!(matches!(
            store.step_past_damaged_event(&local, &damaged(9), Utc::now()),
            Err(RoomStoreError::RoomNotFederated(_))
        ));
    }
}

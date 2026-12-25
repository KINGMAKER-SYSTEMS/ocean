//! Posts that carry an id of the sender's own, so that a repeat is the same post.
//!
//! A message of a local room keeps its id in `room_message_ids`. In a shared room
//! the id is the `client_event_id`, which the outbox and the confirmed message
//! have anyway.

use chrono::{DateTime, Utc};
use ocean_core::{RoomKey, RoomMessage, RoomMessageKind, RoomParticipantKind};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::json;

use super::{
    MessageDraft, RawMessageRow, Result, RoomStoreError, SqliteRoomStore, ThreadAppendError,
    MESSAGE_ROW_COLUMNS,
};

pub(super) const ROOM_MESSAGE_IDS_DDL: &str = "
    CREATE TABLE IF NOT EXISTS room_message_ids (
        room_id    TEXT NOT NULL,
        message_id TEXT NOT NULL,
        seq        INTEGER NOT NULL,
        PRIMARY KEY (room_id, message_id),
        FOREIGN KEY (room_id, seq) REFERENCES messages(room_id, seq) ON DELETE CASCADE
    );
    CREATE UNIQUE INDEX IF NOT EXISTS idx_room_message_ids_seq
        ON room_message_ids(room_id, seq);
    CREATE INDEX IF NOT EXISTS idx_federated_events_client
        ON federated_events(room_id, client_event_id);";

/// What a post with an id came to.
#[derive(Debug)]
pub enum PostedOnce {
    New(RoomMessage),
    /// The message that the first post with this id left.
    Repeat(RoomMessage),
}

impl SqliteRoomStore {
    /// Appends a chat message unless one with `message_id` is there. The same id
    /// with another text, thread or author is [`RoomStoreError::MessageIdTaken`].
    #[allow(clippy::too_many_arguments)]
    pub fn append_message_once(
        &mut self,
        key: &RoomKey,
        message_id: &str,
        author_id: &str,
        author_kind: RoomParticipantKind,
        body: &str,
        now: DateTime<Utc>,
        thread_parent_seq: Option<u64>,
    ) -> std::result::Result<PostedOnce, ThreadAppendError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::room_is_open_on(&tx, key)? {
            return Err(RoomStoreError::UnknownRoom(key.clone()).into());
        }
        if let Some(first) = message_with_id(&tx, key, message_id)? {
            if first.body != body
                || first.thread_parent_seq != thread_parent_seq
                || first.author_id != author_id
            {
                return Err(taken(key, message_id).into());
            }
            return Ok(PostedOnce::Repeat(first));
        }
        let draft = MessageDraft {
            thread_parent_seq,
            ..MessageDraft::marker(author_id, author_kind, RoomMessageKind::Message, body)
        };
        let message = Self::append_on(&tx, key, draft, now)?;
        tx.execute(
            "INSERT INTO room_message_ids (room_id, message_id, seq) VALUES (?1, ?2, ?3)",
            params![key.as_str(), message_id, message.seq],
        )?;
        tx.commit()?;
        Ok(PostedOnce::New(message))
    }

    /// Puts a message into the outbox of a shared room, unless `author_member_id`
    /// has sent this one already. Returns whether it is new. The same id with
    /// another text is [`RoomStoreError::MessageIdTaken`].
    pub fn enqueue_message_once(
        &mut self,
        key: &RoomKey,
        author_member_id: &str,
        client_event_id: &str,
        body: &str,
        mention_member_ids: Vec<String>,
    ) -> Result<bool> {
        match self.sent_text(key, author_member_id, client_event_id)? {
            Some(sent) if sent == body => Ok(false),
            Some(_) => Err(taken(key, client_event_id)),
            None => {
                self.allocate_outbox_pending(
                    key,
                    author_member_id,
                    client_event_id,
                    "message",
                    json!({ "body": body }),
                    mention_member_ids,
                )?;
                Ok(true)
            }
        }
    }

    /// The text of a message that `author_member_id` sent from here, whether the
    /// room has confirmed it or not. Another member's message with the same id is
    /// not this one.
    fn sent_text(
        &self,
        key: &RoomKey,
        author_member_id: &str,
        client_event_id: &str,
    ) -> Result<Option<String>> {
        let source_id = Self::producer_source_id_on(&self.conn, key, author_member_id)?;
        let text = self
            .conn
            .query_row(
                "SELECT json_extract(payload, '$.body') FROM outbox
                  WHERE room_id = ?1 AND client_event_id = ?2 AND source_id = ?3
                 UNION ALL
                 SELECT m.body FROM federated_events e
                   JOIN messages m ON m.room_id = e.room_id AND m.seq = e.local_seq
                  WHERE e.room_id = ?1 AND e.client_event_id = ?2 AND e.source_id = ?3
                 LIMIT 1",
                params![key.as_str(), client_event_id, source_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(text)
    }
}

fn taken(room: &RoomKey, message_id: &str) -> RoomStoreError {
    RoomStoreError::MessageIdTaken {
        room: room.clone(),
        message_id: message_id.to_owned(),
    }
}

fn message_with_id(
    conn: &Connection,
    key: &RoomKey,
    message_id: &str,
) -> Result<Option<RoomMessage>> {
    conn.query_row(
        &format!(
            "SELECT {MESSAGE_ROW_COLUMNS} FROM messages
              WHERE room_id = ?1 AND seq =
                (SELECT seq FROM room_message_ids WHERE room_id = ?1 AND message_id = ?2)"
        ),
        params![key.as_str(), message_id],
        RawMessageRow::read,
    )
    .optional()?
    .map(RawMessageRow::decode)
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfirmedEvent, IngestOutcome, RoomStore};

    const HUMAN: RoomParticipantKind = RoomParticipantKind::Human;

    fn store_with_room() -> (SqliteRoomStore, RoomKey) {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let key = RoomKey::new("r");
        store.create(key.clone(), "R", None, Utc::now()).unwrap();
        (store, key)
    }

    fn post(
        store: &mut SqliteRoomStore,
        key: &RoomKey,
        id: &str,
        body: &str,
        thread: Option<u64>,
    ) -> std::result::Result<PostedOnce, ThreadAppendError> {
        store.append_message_once(key, id, "ann", HUMAN, body, Utc::now(), thread)
    }

    #[test]
    fn a_repeat_is_the_first_message_and_another_text_is_refused() {
        let (mut store, key) = store_with_room();
        let Ok(PostedOnce::New(first)) = post(&mut store, &key, "one", "hello", None) else {
            panic!("the first post is new");
        };
        post(&mut store, &key, "two", "hello", None).unwrap();

        let Ok(PostedOnce::Repeat(again)) = post(&mut store, &key, "one", "hello", None) else {
            panic!("the second post is a repeat");
        };
        assert_eq!(again.seq, first.seq);
        for (body, thread) in [("other", None), ("hello", Some(first.seq))] {
            assert!(matches!(
                post(&mut store, &key, "one", body, thread),
                Err(ThreadAppendError::Store(
                    RoomStoreError::MessageIdTaken { .. }
                ))
            ));
        }
        assert_eq!(store.transcript(&key, None).unwrap().len(), 2);

        // Unique in one room, not in all of them.
        let other = RoomKey::new("other");
        store.create(other.clone(), "O", None, Utc::now()).unwrap();
        assert!(matches!(
            post(&mut store, &other, "one", "hello", None),
            Ok(PostedOnce::New(_))
        ));
    }

    #[test]
    fn a_refused_reply_leaves_its_id_free() {
        let (mut store, key) = store_with_room();
        assert!(matches!(
            post(&mut store, &key, "one", "hello", Some(9)),
            Err(ThreadAppendError::InvalidThreadParent { .. })
        ));
        assert!(matches!(
            post(&mut store, &key, "one", "hello", None),
            Ok(PostedOnce::New(_))
        ));
    }

    #[test]
    fn a_shared_room_knows_a_repeat_before_and_after_the_message_is_confirmed() {
        let (mut store, key) = store_with_room();
        store
            .update_room_access_safe(&key, None, None, None)
            .unwrap();
        let send = |store: &mut SqliteRoomStore, body: &str| {
            store.enqueue_message_once(&key, "ann", "one", body, vec![])
        };
        assert!(send(&mut store, "hello").unwrap());
        assert!(!send(&mut store, "hello").unwrap());
        assert!(matches!(
            send(&mut store, "other"),
            Err(RoomStoreError::MessageIdTaken { .. })
        ));
        let sent = store.pending_outbox(&key).unwrap().remove(0);

        // Another member's message has the same id, and is confirmed first.
        for (sequence, source_id, author, body) in [
            (1, "someone else".to_owned(), "bob", "from bob"),
            (2, sent.source_id, "ann", "hello"),
        ] {
            let event = ConfirmedEvent {
                ledger_event_id: format!("ledger-{sequence}"),
                global_sequence: sequence,
                source_id,
                source_sequence: 1,
                client_event_id: "one".into(),
                origin_principal_id: "principal".into(),
                origin_member_id: author.into(),
                author_id: author.into(),
                author_kind: HUMAN,
                author_kind_verified: true,
                kind: RoomMessageKind::Message,
                body: body.into(),
                mention_member_ids: vec![],
                trigger_targets: vec![],
            };
            assert!(matches!(
                store.ingest_confirmed_event(&key, &event, Utc::now()),
                Ok(IngestOutcome::Ingested(_))
            ));
        }

        assert!(store.pending_outbox(&key).unwrap().is_empty());
        assert!(!send(&mut store, "hello").unwrap());
        assert!(matches!(
            send(&mut store, "from bob"),
            Err(RoomStoreError::MessageIdTaken { .. })
        ));
        assert!(store.pending_outbox(&key).unwrap().is_empty());
    }
}

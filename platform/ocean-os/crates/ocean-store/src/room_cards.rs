//! The messages of a room that a board is made of.
//!
//! A card is an ordinary message whose body carries the tag of `ocean-board`. An
//! index holds just those messages, so a board costs the same in a room of ten
//! messages and in one of a hundred thousand. SQLite keeps the index itself, also
//! for messages that an older Ocean writes to the same file.

use ocean_board::ENVELOPE_KIND;
use ocean_core::{RoomKey, RoomMessage};
use rusqlite::params;

use super::{RawMessageRow, Result, RoomReader, RoomStoreError, MESSAGE_ROW_COLUMNS};

/// What a board starts from.
#[derive(Debug)]
pub struct RoomCards {
    /// The messages that name the tag of a card, oldest first. A sentence that
    /// quotes the tag is among them; `ocean_board` tells the two apart.
    pub messages: Vec<RoomMessage>,
    /// The number of the room's newest message: a board follows the room from here.
    pub last_seq: Option<u64>,
}

/// The first thing `ocean_board::decode` asks of a body, in SQL.
fn names_a_card() -> String {
    format!("instr(body, '{ENVELOPE_KIND}') > 0")
}

/// The index of the cards. The index it drops held what the primary key holds.
pub(super) fn ddl() -> String {
    format!(
        "DROP INDEX IF EXISTS idx_messages_room_seq;
         CREATE INDEX IF NOT EXISTS idx_messages_card ON messages(room_id, seq) WHERE {};",
        names_a_card()
    )
}

impl RoomReader {
    /// The cards of a room, open or closed.
    pub fn room_cards(&self, key: &RoomKey) -> Result<RoomCards> {
        if !self.room_exists(key)? {
            return Err(RoomStoreError::UnknownRoom(key.clone()));
        }
        let last_seq = self.conn.query_row(
            "SELECT MAX(seq) FROM messages WHERE room_id = ?1",
            params![key.as_str()],
            |row| row.get(0),
        )?;
        // `INDEXED BY` makes the read fail rather than go through the whole room.
        let mut statement = self.conn.prepare(&format!(
            "SELECT {MESSAGE_ROW_COLUMNS} FROM messages INDEXED BY idx_messages_card
              WHERE room_id = ?1 AND {} ORDER BY seq",
            names_a_card()
        ))?;
        let rows = statement.query_map(params![key.as_str()], RawMessageRow::read)?;
        let mut messages = Vec::new();
        for row in rows {
            messages.push(row?.decode()?);
        }
        Ok(RoomCards { messages, last_seq })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RoomStore, SqliteRoomStore};
    use chrono::Utc;
    use ocean_board::{CardEnvelope, CardOp};
    use ocean_core::{RoomMessageKind, RoomParticipantKind};

    fn card(id: &str) -> String {
        let op = CardOp::Create {
            title: "Ship it".into(),
            column: "next".into(),
        };
        CardEnvelope::new(id, op).encode().unwrap()
    }

    fn post(store: &mut SqliteRoomStore, key: &RoomKey, body: &str) -> u64 {
        let (human, message) = (RoomParticipantKind::Human, RoomMessageKind::Message);
        store
            .append_message(key, "ann", human, message, body, Utc::now())
            .unwrap()
            .seq
    }

    fn room(store: &mut SqliteRoomStore) -> RoomKey {
        let key = RoomKey::new("r");
        store.create(key.clone(), "R", None, Utc::now()).unwrap();
        key
    }

    fn index_names(store: &SqliteRoomStore) -> Vec<String> {
        store
            .conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'messages'",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn a_board_reads_its_cards_and_none_of_the_talk() {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let key = room(&mut store);
        assert_eq!(store.room_cards(&key).unwrap().last_seq, None);
        let first = post(&mut store, &key, &card("c1"));
        store
            .conn
            .execute(
                "WITH RECURSIVE n(seq) AS (SELECT 1 UNION ALL SELECT seq + 1 FROM n WHERE seq < 100000)
                 INSERT INTO messages (room_id, seq, author_id, author_kind, kind, body, created_at)
                 SELECT 'r', seq, 'ann', 'a kind that no Ocean can read', 'message', 'talk', '' FROM n",
                [],
            )
            .unwrap();
        let last = post(&mut store, &key, &card("c2"));

        let cards = store.room_cards(&key).unwrap();

        let seqs: Vec<u64> = cards.messages.iter().map(|message| message.seq).collect();
        assert_eq!((first, last), (0, 100_001));
        assert_eq!(seqs, [first, last]);
        assert_eq!(cards.last_seq, Some(last));
    }

    #[test]
    fn cards_from_before_the_index_are_found_and_the_double_index_goes() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("rooms.db");
        let mut store = SqliteRoomStore::open(&path).unwrap();
        let key = room(&mut store);
        store
            .conn
            .execute_batch(
                "DROP INDEX idx_messages_card;
                 CREATE INDEX idx_messages_room_seq ON messages(room_id, seq);",
            )
            .unwrap();
        post(&mut store, &key, "talk");
        let seq = post(&mut store, &key, &card("c1"));
        drop(store);

        let store = SqliteRoomStore::open(&path).unwrap();

        let cards = store.room_cards(&key).unwrap();
        assert_eq!(cards.messages.len(), 1);
        assert_eq!(cards.messages[0].seq, seq);
        let names = index_names(&store);
        assert!(names.iter().any(|name| name == "idx_messages_card"));
        assert!(!names.iter().any(|name| name == "idx_messages_room_seq"));
    }

    #[test]
    fn a_closed_room_keeps_its_cards_and_an_unknown_one_is_refused() {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let key = room(&mut store);
        post(&mut store, &key, &card("c1"));
        store.close(&key).unwrap();
        assert_eq!(store.room_cards(&key).unwrap().messages.len(), 1);
        assert!(matches!(
            store.room_cards(&RoomKey::new("absent")),
            Err(RoomStoreError::UnknownRoom(_))
        ));
    }
}

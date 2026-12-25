//! Rooms whose agents and summaries use only models on the owner's own computers.
//!
//! A table of its own: an Ocean before it refuses preferences with a field that it does
//! not know.

use ocean_core::RoomKey;
use rusqlite::{params, OptionalExtension};

use super::{Result, RoomReader, RoomStoreError, RoomWriter};

pub(super) const ROOM_LOCAL_ONLY_DDL: &str = r#"
    CREATE TABLE IF NOT EXISTS room_local_only (
        room_id TEXT PRIMARY KEY REFERENCES rooms(id) ON DELETE CASCADE
    );
"#;

impl RoomReader {
    /// Whether what this open room sends to a model stays on the owner's computers.
    pub fn room_local_only(&self, key: &RoomKey) -> Result<bool> {
        if !self.room_is_open(key)? {
            return Err(RoomStoreError::UnknownRoom(key.clone()));
        }
        let marked = self
            .conn
            .query_row(
                "SELECT 1 FROM room_local_only WHERE room_id = ?1",
                params![key.as_str()],
                |_| Ok(()),
            )
            .optional()?;
        Ok(marked.is_some())
    }
}

impl RoomWriter {
    pub fn set_room_local_only(&mut self, key: &RoomKey, local_only: bool) -> Result<()> {
        if !self.room_is_open(key)? {
            return Err(RoomStoreError::UnknownRoom(key.clone()));
        }
        let change = if local_only {
            "INSERT OR IGNORE INTO room_local_only (room_id) VALUES (?1)"
        } else {
            "DELETE FROM room_local_only WHERE room_id = ?1"
        };
        self.conn.execute(change, params![key.as_str()])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RoomStore as _, SqliteRoomStore};
    use chrono::Utc;

    #[test]
    fn a_room_keeps_its_mark_until_it_is_taken_away() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("rooms.db");
        let key = RoomKey::new("den");
        let mut store = SqliteRoomStore::open(&path).unwrap();
        assert!(store.room_local_only(&key).is_err());
        store.create(key.clone(), "Den", None, Utc::now()).unwrap();
        assert!(!store.room_local_only(&key).unwrap());
        store.set_room_local_only(&key, true).unwrap();
        store.set_room_local_only(&key, true).unwrap();
        // The preferences are what an earlier Ocean can read.
        assert_eq!(store.room_prefs(&key).unwrap(), Default::default());
        drop(store);

        let mut store = SqliteRoomStore::open(&path).unwrap();
        assert!(store.room_local_only(&key).unwrap());
        store.set_room_local_only(&key, false).unwrap();
        assert!(!store.room_local_only(&key).unwrap());
    }
}

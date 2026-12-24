//! The number in a database that says which Ocean can read it: `user_version`.

use std::path::Path;

use anyhow::{ensure, Result};
use rusqlite::{Connection, OpenFlags};

/// The number of `rooms.db`. Raise it only when an older Ocean cannot read the
/// data: that Ocean then refuses to start.
pub const SCHEMA_VERSION: i64 = 1;

/// The number of the database at `path`, which is not created.
pub fn database_version(path: &Path) -> rusqlite::Result<i64> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(path, flags)?
        .pragma_query_value(None, "user_version", |row| row.get(0))
}

/// Refuses a database with a number above `supported`, the one this Ocean writes.
/// Passes one that is missing or cannot be read, because opening it for use says
/// what is wrong.
pub fn refuse_newer(database: &Path, supported: i64) -> Result<()> {
    if let Ok(found) = database_version(database) {
        ensure!(
            found <= supported,
            "{} is from a newer Ocean (version {found}, this one reads up to {supported}): \
             start the newer Ocean, or put back a copy from before the update",
            database.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteRoomStore;

    #[test]
    fn opening_gives_a_database_its_number_and_never_lowers_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("rooms.db");
        for (left_by_another_ocean, expected) in [
            (0, SCHEMA_VERSION),
            (SCHEMA_VERSION + 1, SCHEMA_VERSION + 1),
        ] {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", left_by_another_ocean)
                .unwrap();
            drop(SqliteRoomStore::open(&path).unwrap());
            let version: i64 = conn
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert_eq!(version, expected);
        }
    }

    #[test]
    fn only_a_newer_database_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("rooms.db");
        refuse_newer(&path, 1).unwrap();
        assert!(!path.exists(), "a missing database must not be created");
        std::fs::write(&path, "not a database").unwrap();
        refuse_newer(&path, 1).unwrap();
        std::fs::remove_file(&path).unwrap();

        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        refuse_newer(&path, 1).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        let error = refuse_newer(&path, 1).unwrap_err().to_string();
        assert!(error.contains("rooms.db is from a newer Ocean"), "{error}");
        assert!(!error.contains('\n'), "one sentence: {error}");
    }
}

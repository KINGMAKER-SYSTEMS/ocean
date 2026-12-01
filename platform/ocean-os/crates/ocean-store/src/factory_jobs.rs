//! Tailnet enrollment and factory jobs. The daemon is the factory, so these
//! rows live in `rooms.db` beside the room they belong to.

use rusqlite::{params, OptionalExtension, TransactionBehavior};

use super::{fmt_ts, Result, RoomStoreError, SqliteRoomStore};
use chrono::Utc;

pub(crate) const FACTORY_DDL: &str = "
    CREATE TABLE IF NOT EXISTS tailnet_nodes (
        node_key   TEXT PRIMARY KEY,
        member_id  TEXT NOT NULL,
        user_login TEXT NOT NULL,
        free_gb    INTEGER NOT NULL,
        slots      INTEGER NOT NULL,
        doctor_ok  INTEGER NOT NULL,
        harnesses  TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS factory_jobs (
        id               TEXT PRIMARY KEY,
        room_id          TEXT NOT NULL,
        author_member_id TEXT NOT NULL,
        prompt           TEXT NOT NULL,
        harness          TEXT NOT NULL,
        state            TEXT NOT NULL,
        node_key         TEXT,
        head_sha         TEXT,
        created_at       TEXT NOT NULL
    );
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailnetNodeRow {
    pub node_key: String,
    pub member_id: String,
    pub user_login: String,
    pub free_gb: u32,
    pub slots: u32,
    pub doctor_ok: bool,
    pub harnesses: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryJobRow {
    pub id: String,
    pub room_id: String,
    pub author_member_id: String,
    pub prompt: String,
    pub harness: String,
    pub state: String,
    pub node_key: Option<String>,
    pub head_sha: Option<String>,
}

impl SqliteRoomStore {
    pub fn tailnet_nodes(&self) -> Result<Vec<TailnetNodeRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT node_key, member_id, user_login, free_gb, slots, doctor_ok, harnesses
             FROM tailnet_nodes ORDER BY node_key",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TailnetNodeRow {
                node_key: row.get(0)?,
                member_id: row.get(1)?,
                user_login: row.get(2)?,
                free_gb: row.get(3)?,
                slots: row.get(4)?,
                doctor_ok: row.get::<_, i64>(5)? != 0,
                harnesses: row.get(6)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| RoomStoreError::Encode(error.to_string()))
    }

    pub fn upsert_tailnet_node(&mut self, node: &TailnetNodeRow) -> Result<()> {
        if node.user_login.trim().is_empty() || node.user_login.len() > 80 {
            return Err(RoomStoreError::Encode("invalid tailnet user".into()));
        }
        self.conn.execute(
            "INSERT INTO tailnet_nodes
                (node_key, member_id, user_login, free_gb, slots, doctor_ok, harnesses)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(node_key) DO UPDATE SET
                member_id = excluded.member_id,
                user_login = excluded.user_login,
                free_gb = excluded.free_gb,
                slots = excluded.slots,
                doctor_ok = excluded.doctor_ok,
                harnesses = excluded.harnesses",
            params![
                node.node_key,
                node.member_id,
                node.user_login,
                node.free_gb,
                node.slots,
                i64::from(node.doctor_ok),
                node.harnesses,
            ],
        )?;
        Ok(())
    }

    pub fn insert_factory_job(&mut self, job: &FactoryJobRow) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO factory_jobs
                (id, room_id, author_member_id, prompt, harness, state, node_key, head_sha, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                job.id,
                job.room_id,
                job.author_member_id,
                job.prompt,
                job.harness,
                job.state,
                job.node_key,
                job.head_sha,
                fmt_ts(Utc::now()),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn factory_jobs(&self, room_id: &str) -> Result<Vec<FactoryJobRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, room_id, author_member_id, prompt, harness, state, node_key, head_sha
             FROM factory_jobs WHERE room_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map(params![room_id], factory_job_from_row)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| RoomStoreError::Encode(error.to_string()))
    }

    pub fn factory_job(&self, room_id: &str, job_id: &str) -> Result<Option<FactoryJobRow>> {
        self.conn
            .query_row(
                "SELECT id, room_id, author_member_id, prompt, harness, state, node_key, head_sha
                 FROM factory_jobs WHERE room_id = ?1 AND id = ?2",
                params![room_id, job_id],
                factory_job_from_row,
            )
            .optional()
            .map_err(|error| RoomStoreError::Encode(error.to_string()))
    }

    pub fn set_factory_job_outcome(
        &mut self,
        room_id: &str,
        job_id: &str,
        state: &str,
        head_sha: &str,
    ) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE factory_jobs SET state = ?1, head_sha = ?2 WHERE room_id = ?3 AND id = ?4",
            params![state, head_sha, room_id, job_id],
        )?;
        Ok(changed == 1)
    }
}

fn factory_job_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FactoryJobRow> {
    Ok(FactoryJobRow {
        id: row.get(0)?,
        room_id: row.get(1)?,
        author_member_id: row.get(2)?,
        prompt: row.get(3)?,
        harness: row.get(4)?,
        state: row.get(5)?,
        node_key: row.get(6)?,
        head_sha: row.get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteRoomStore;

    #[test]
    fn enrollment_and_job_round_trip() {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        store.migrate().unwrap();
        assert!(store.tailnet_nodes().unwrap().is_empty());
        store
            .upsert_tailnet_node(&TailnetNodeRow {
                node_key: "node-a".into(),
                member_id: "ada".into(),
                user_login: "ada".into(),
                free_gb: 40,
                slots: 1,
                doctor_ok: true,
                harnesses: "ocean,cursor".into(),
            })
            .unwrap();
        store
            .insert_factory_job(&FactoryJobRow {
                id: "job-1".into(),
                room_id: "launch".into(),
                author_member_id: "ada".into(),
                prompt: "fix the map".into(),
                harness: "ocean".into(),
                state: "assigned".into(),
                node_key: Some("node-a".into()),
                head_sha: None,
            })
            .unwrap();
        let job = store.factory_job("launch", "job-1").unwrap().unwrap();
        assert_eq!(job.state, "assigned");
        assert!(store
            .set_factory_job_outcome("launch", "job-1", "merged", "abc")
            .unwrap());
        assert_eq!(
            store.factory_jobs("launch").unwrap()[0].head_sha.as_deref(),
            Some("abc")
        );
    }
}

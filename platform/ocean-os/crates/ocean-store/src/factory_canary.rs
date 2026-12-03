//! Durable one-shot canary push reservations tied to factory jobs.
use super::{Result, RoomStoreError, SqliteRoomStore};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

pub(crate) const FACTORY_CANARY_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS factory_canary_receipts (
 job_id TEXT PRIMARY KEY REFERENCES factory_jobs(id) ON DELETE CASCADE, repo TEXT NOT NULL,
 base_ref TEXT NOT NULL, candidate_ref TEXT NOT NULL, old_oid TEXT NOT NULL,
 head_oid TEXT NOT NULL, required_json TEXT NOT NULL, actor TEXT NOT NULL,
 inspector TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN ('uncertain','confirmed')),
 resulting_oid TEXT
);
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactoryCanaryReceipt {
    pub job_id: String,
    pub repo: String,
    pub base_ref: String,
    pub candidate_ref: String,
    pub old_oid: String,
    pub head_oid: String,
    pub required_json: String,
    pub actor: String,
    pub inspector: String,
    pub state: String,
    pub resulting_oid: Option<String>,
}

impl SqliteRoomStore {
    /// Persist a single-use uncertain reservation before initiating any push.
    /// The host must authenticate policy and validate every field separately.
    /// Any existing row, even an exact retry, refuses a second push.
    pub fn reserve_factory_canary(&mut self, r: &FactoryCanaryReceipt) -> Result<bool> {
        if r.state != "uncertain"
            || r.resulting_oid.is_some()
            || [
                &r.job_id,
                &r.repo,
                &r.base_ref,
                &r.candidate_ref,
                &r.old_oid,
                &r.head_oid,
                &r.required_json,
                &r.actor,
                &r.inspector,
            ]
            .iter()
            .any(|s| s.is_empty() || s.len() > 16384)
        {
            return Err(RoomStoreError::Encode("invalid canary reservation".into()));
        }
        if self.conn.path().is_none_or(str::is_empty) {
            return Err(RoomStoreError::Encode(
                "canary reservation requires a file-backed store".into(),
            ));
        }
        // A push is an irreversible external effect. Unlike ordinary room WAL
        // writes, its reservation must survive a power loss before the push.
        self.conn.pragma_update(None, "synchronous", "FULL")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "INSERT OR IGNORE INTO factory_canary_receipts(job_id,repo,base_ref,candidate_ref,old_oid,head_oid,required_json,actor,inspector,state) SELECT id,?2,?3,?4,?5,?6,?7,?8,?9,'uncertain' FROM factory_jobs WHERE id=?1 AND repo=?2 AND state='running' AND EXISTS (SELECT 1 FROM rooms WHERE rooms.id=factory_jobs.room_id AND rooms.closed_at IS NULL)",
            params![r.job_id,r.repo,r.base_ref,r.candidate_ref,r.old_oid,r.head_oid,r.required_json,r.actor,r.inspector],
        )?;
        tx.commit()?;
        Ok(changed == 1)
    }

    /// Confirm only the reserved head after an authenticated remote ref readback.
    pub fn confirm_factory_canary(&mut self, job_id: &str, observed: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE factory_canary_receipts SET state='confirmed', resulting_oid=?2 WHERE job_id=?1 AND state='uncertain' AND head_oid=?2",
            params![job_id, observed],
        )?;
        Ok(changed == 1)
    }

    pub fn factory_canary_receipt(&self, job_id: &str) -> Result<Option<FactoryCanaryReceipt>> {
        self.conn.query_row(
            "SELECT job_id,repo,base_ref,candidate_ref,old_oid,head_oid,required_json,actor,inspector,state,resulting_oid FROM factory_canary_receipts WHERE job_id=?1", [job_id],
            |r| Ok(FactoryCanaryReceipt { job_id:r.get(0)?,repo:r.get(1)?,base_ref:r.get(2)?,candidate_ref:r.get(3)?,old_oid:r.get(4)?,head_oid:r.get(5)?,required_json:r.get(6)?,actor:r.get(7)?,inspector:r.get(8)?,state:r.get(9)?,resulting_oid:r.get(10)? })
        ).optional().map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewFactoryJob, RoomStore};
    use chrono::Utc;
    use ocean_core::{RoomKey, RoomMessageKind, RoomParticipantKind};

    fn prepare(db: &mut SqliteRoomStore) {
        let room = RoomKey::new("room");
        db.create(room.clone(), "room", None, Utc::now()).unwrap();
        let message = db
            .append_message(
                &room,
                "alice",
                RoomParticipantKind::Human,
                RoomMessageKind::Message,
                "canary",
                Utc::now(),
            )
            .unwrap();
        db.create_factory_job(&NewFactoryJob {
            id: "job".into(),
            room_id: "room".into(),
            message_seq: message.seq as i64,
            repo: "owner/canary".into(),
            harness: "ocean".into(),
        })
        .unwrap();
        assert!(db.claim_factory_job("job", "node").unwrap());
    }
    fn receipt() -> FactoryCanaryReceipt {
        FactoryCanaryReceipt {
            job_id: "job".into(),
            repo: "owner/canary".into(),
            base_ref: "main".into(),
            candidate_ref: "candidate".into(),
            old_oid: "b".repeat(40),
            head_oid: "a".repeat(40),
            required_json: "{\"build\":8}".into(),
            actor: "factory".into(),
            inspector: "inspector".into(),
            state: "uncertain".into(),
            resulting_oid: None,
        }
    }
    #[test]
    fn reservation_survives_reopen_and_requires_exact_confirmed_head() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let mut db = SqliteRoomStore::open(&path).unwrap();
        prepare(&mut db);
        let r = receipt();
        assert!(db.reserve_factory_canary(&r).unwrap());
        drop(db);
        let mut db = SqliteRoomStore::open(&path).unwrap();
        assert_eq!(db.factory_canary_receipt("job").unwrap(), Some(r.clone()));
        assert!(!db.reserve_factory_canary(&r).unwrap());
        assert!(!db.confirm_factory_canary("job", &"c".repeat(40)).unwrap());
        assert!(db.confirm_factory_canary("job", &r.head_oid).unwrap());
        drop(db);
        let db = SqliteRoomStore::open(&path).unwrap();
        let confirmed = db.factory_canary_receipt("job").unwrap().unwrap();
        assert_eq!(confirmed.state, "confirmed");
        assert_eq!(confirmed.base_ref, "main");
        assert_eq!(confirmed.resulting_oid, Some(r.head_oid));
        assert_eq!(confirmed.required_json, "{\"build\":8}");
    }
    #[test]
    fn in_memory_store_cannot_reserve_an_external_push() {
        let mut db = SqliteRoomStore::open_in_memory().unwrap();
        prepare(&mut db);
        assert!(db.reserve_factory_canary(&receipt()).is_err());
    }
}

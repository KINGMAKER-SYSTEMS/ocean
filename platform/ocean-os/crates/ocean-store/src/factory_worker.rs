//! Worker-side single-use execution journal. It does not authorize a network
//! caller or prove current ordering-node policy; the daemon must do both.
use super::{
    room_authority, AuthorityEnrollment, Result, RoomKey, RoomStoreError, SqliteRoomStore,
};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) const FACTORY_WORKER_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS factory_worker_receipts (
 room_id TEXT NOT NULL, ordering_node TEXT NOT NULL, job_id TEXT NOT NULL,
 ordering_user TEXT NOT NULL, ordering_member TEXT NOT NULL, local_node TEXT NOT NULL,
 local_user TEXT NOT NULL, local_member TEXT NOT NULL, request_hash TEXT NOT NULL, receipt_json TEXT NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('reserved','done','failed')), result TEXT,
 PRIMARY KEY(room_id,ordering_node,job_id), FOREIGN KEY(room_id) REFERENCES rooms(id) ON DELETE CASCADE
);
"#;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactoryWorkerRequest {
    pub job_id: String,
    pub attempt: u64,
    pub repo: String,
    pub harness: String,
    pub prompt: String,
}

impl std::fmt::Debug for FactoryWorkerRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FactoryWorkerRequest")
            .field("job_id", &self.job_id)
            .field("attempt", &self.attempt)
            .field("repo", &self.repo)
            .field("harness", &self.harness)
            .field("prompt", &"[redacted]")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactoryWorkerReceipt {
    pub job_id: String,
    pub attempt: u64,
    pub accepted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactoryWorkerReservation {
    /// Only true on the one call that committed the reservation. A host may
    /// launch once only after its other authentication and confinement checks.
    pub newly_reserved: bool,
    /// Immutable original acceptance, including on retries after completion.
    pub receipt: FactoryWorkerReceipt,
}

/// Stored execution state, separate from the immutable acceptance receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FactoryWorkerStatus {
    Reserved,
    Done(String),
    Failed(String),
}

fn valid_request(r: &FactoryWorkerRequest) -> bool {
    let parts: Vec<_> = r.repo.split('/').collect();
    let valid_repo = parts.len() == 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        });
    !r.job_id.is_empty()
        && r.job_id.len() <= 128
        && r.job_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        && r.attempt > 0
        && r.repo.len() <= 256
        && valid_repo
        && matches!(
            r.harness.as_str(),
            "ocean" | "claude-cli" | "codex-cli" | "cursor"
        )
        && !r.prompt.is_empty()
        && r.prompt.len() <= 16 * 1024
}

impl SqliteRoomStore {
    /// Records one job reservation under the configured ordering node and the
    /// current local replica bindings. The caller must separately establish
    /// live ordering authority, exact assignment, TLS identity, repository
    /// policy, checkout isolation and execution capacity. In particular, a
    /// successful return is not itself network authorization.
    pub fn reserve_factory_worker_bound(
        &mut self,
        room: &RoomKey,
        ordering: &AuthorityEnrollment,
        local: &AuthorityEnrollment,
        request: &FactoryWorkerRequest,
    ) -> Result<FactoryWorkerReservation> {
        if !valid_request(request)
            || room.as_str().is_empty()
            || room.as_str().len() > 256
            || ordering.node_key == local.node_key
        {
            return Err(RoomStoreError::Encode(
                "invalid factory worker request".into(),
            ));
        }
        if self.conn.path().is_none_or(str::is_empty) {
            return Err(RoomStoreError::Encode(
                "worker reservation requires a file-backed store".into(),
            ));
        }
        let request_json =
            serde_json::to_vec(request).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        let request_hash = format!("{:x}", Sha256::digest(&request_json));
        let original = FactoryWorkerReceipt {
            job_id: request.job_id.clone(),
            attempt: request.attempt,
            accepted: true,
        };
        let receipt_json =
            serde_json::to_string(&original).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        self.conn.pragma_update(None, "synchronous", "FULL")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        room_authority::require_current_on(
            &tx,
            ordering,
            &ordering.node_key,
            ordering.user_id,
            &ordering.member_id,
        )?;
        room_authority::require_current_on(
            &tx,
            local,
            &local.node_key,
            local.user_id,
            &local.member_id,
        )?;
        room_authority::require_room_member_on(&tx, room, &ordering.member_id)?;
        room_authority::require_room_member_on(&tx, room, &local.member_id)?;
        let eligible: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication p JOIN rooms r ON r.id=p.room_id JOIN room_replication_import_holds h ON h.room_id=p.room_id WHERE p.room_id=?1 AND p.local_role='replica' AND p.ordering_node=?2 AND r.closed_at IS NULL AND h.active=0 AND NOT EXISTS(SELECT 1 FROM room_pending_close WHERE room_id=p.room_id) AND NOT EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=p.room_id))", params![room.as_str(),ordering.node_key], |r| r.get(0))?;
        if !eligible {
            return Err(RoomStoreError::Encode(
                "replica authority unavailable".into(),
            ));
        }
        let existing: Option<(String,String,String,String,String,String,String)> = tx.query_row("SELECT ordering_user,ordering_member,local_node,local_user,local_member,request_hash,receipt_json FROM factory_worker_receipts WHERE room_id=?1 AND ordering_node=?2 AND job_id=?3", params![room.as_str(),ordering.node_key,request.job_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional()?;
        if let Some((ou, om, ln, lu, lm, hash, receipt)) = existing {
            if ou != ordering.user_id.to_string()
                || om != ordering.member_id
                || ln != local.node_key
                || lu != local.user_id.to_string()
                || lm != local.member_id
                || hash != request_hash
                || receipt != receipt_json
            {
                return Err(RoomStoreError::Encode(
                    "conflicting worker job, attempt or principal".into(),
                ));
            }
            tx.commit()?;
            return Ok(FactoryWorkerReservation {
                newly_reserved: false,
                receipt: original,
            });
        }
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM factory_worker_receipts WHERE room_id=?1",
            [room.as_str()],
            |r| r.get(0),
        )?;
        if count >= 4096 {
            return Err(RoomStoreError::Encode(
                "worker receipt capacity reached".into(),
            ));
        }
        tx.execute("INSERT INTO factory_worker_receipts(room_id,ordering_node,job_id,ordering_user,ordering_member,local_node,local_user,local_member,request_hash,receipt_json,state) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'reserved')", params![room.as_str(),ordering.node_key,request.job_id,ordering.user_id.to_string(),ordering.member_id,local.node_key,local.user_id.to_string(),local.member_id,request_hash,receipt_json])?;
        tx.commit()?;
        Ok(FactoryWorkerReservation {
            newly_reserved: true,
            receipt: original,
        })
    }

    /// Local recovery lookup for the exact request. This does not authorize
    /// disclosing a result to a peer; a host must establish fresh authority.
    pub fn factory_worker_status(
        &self,
        room: &RoomKey,
        ordering_node: &str,
        request: &FactoryWorkerRequest,
    ) -> Result<Option<FactoryWorkerStatus>> {
        if !valid_request(request) {
            return Err(RoomStoreError::Encode("invalid worker request".into()));
        }
        let encoded =
            serde_json::to_vec(request).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        let hash = format!("{:x}", Sha256::digest(&encoded));
        let row: Option<(String,Option<String>)> = self.conn.query_row(
            "SELECT state,result FROM factory_worker_receipts WHERE room_id=?1 AND ordering_node=?2 AND job_id=?3 AND request_hash=?4",
            params![room.as_str(),ordering_node,request.job_id,hash], |r| Ok((r.get(0)?,r.get(1)?))
        ).optional()?;
        row.map(|(state, result)| match (state.as_str(), result) {
            ("reserved", None) => Ok(FactoryWorkerStatus::Reserved),
            ("done", Some(s)) if s.len() <= super::MAX_FACTORY_RESULT_BYTES => {
                Ok(FactoryWorkerStatus::Done(s))
            }
            ("failed", Some(s)) if s.len() <= super::MAX_FACTORY_RESULT_BYTES => {
                Ok(FactoryWorkerStatus::Failed(s))
            }
            _ => Err(RoomStoreError::Encode(
                "invalid worker result receipt".into(),
            )),
        })
        .transpose()
    }

    /// Finish a previously reserved exact request. No retry follows uncertainty.
    pub fn finish_factory_worker(
        &mut self,
        room: &RoomKey,
        ordering_node: &str,
        request: &FactoryWorkerRequest,
        outcome: &str,
        result: &str,
    ) -> Result<bool> {
        if !valid_request(request)
            || !matches!(outcome, "done" | "failed")
            || result.len() > super::MAX_FACTORY_RESULT_BYTES
        {
            return Err(RoomStoreError::Encode("invalid worker result".into()));
        }
        let request_json =
            serde_json::to_vec(request).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        let request_hash = format!("{:x}", Sha256::digest(&request_json));
        let n = self.conn.execute("UPDATE factory_worker_receipts SET state=?5,result=?6 WHERE room_id=?1 AND ordering_node=?2 AND job_id=?3 AND request_hash=?4 AND state='reserved'", params![room.as_str(),ordering_node,request.job_id,request_hash,outcome,result])?;
        Ok(n == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use ocean_core::{RoomParticipant, RoomParticipantKind};

    fn request() -> FactoryWorkerRequest {
        FactoryWorkerRequest {
            job_id: "job-1".into(),
            attempt: 1,
            repo: "owner/repo".into(),
            harness: "ocean".into(),
            prompt: "work".into(),
        }
    }
    fn setup(db: &mut SqliteRoomStore) -> (RoomKey, AuthorityEnrollment, AuthorityEnrollment) {
        let room = RoomKey::new("room");
        let ordering = db
            .authority_enroll([1; 32], "nodekey:ordering", 1, "alice")
            .unwrap();
        let local = db
            .authority_enroll([2; 32], "nodekey:worker", 2, "bob")
            .unwrap();
        let roster = ["alice", "bob"]
            .into_iter()
            .map(|id| RoomParticipant {
                id: id.into(),
                kind: RoomParticipantKind::Human,
                display_name: id.into(),
            })
            .collect::<Vec<_>>();
        db.provision_room_replica_bound(
            &room,
            "Room",
            "nodekey:ordering",
            &roster,
            Utc::now(),
            &ordering,
        )
        .unwrap();
        let generation = db.begin_replica_import_bound(&room, &ordering).unwrap();
        assert!(db
            .finish_replica_import_bound(&room, generation, &ordering)
            .unwrap());
        (room, ordering, local)
    }
    #[test]
    fn reserve_once_exact_receipt_survives_completion_restart_and_revoke() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let mut db = SqliteRoomStore::open(&path).unwrap();
        let (room, ordering, local) = setup(&mut db);
        let req = request();
        let first = db
            .reserve_factory_worker_bound(&room, &ordering, &local, &req)
            .unwrap();
        assert!(first.newly_reserved);
        assert_eq!(
            db.factory_worker_status(&room, &ordering.node_key, &req)
                .unwrap(),
            Some(FactoryWorkerStatus::Reserved)
        );
        drop(db);
        let mut db = SqliteRoomStore::open(&path).unwrap();
        assert!(db
            .reserve_factory_worker_bound(&room, &ordering, &local, &req)
            .is_err());
        let generation = db.begin_replica_import_bound(&room, &ordering).unwrap();
        assert!(db
            .finish_replica_import_bound(&room, generation, &ordering)
            .unwrap());
        let replay = db
            .reserve_factory_worker_bound(&room, &ordering, &local, &req)
            .unwrap();
        assert!(!replay.newly_reserved);
        assert_eq!(replay.receipt, first.receipt);
        let mut altered = req.clone();
        altered.attempt = 2;
        assert!(db
            .reserve_factory_worker_bound(&room, &ordering, &local, &altered)
            .is_err());
        altered = req.clone();
        altered.prompt = "different".into();
        assert!(db
            .reserve_factory_worker_bound(&room, &ordering, &local, &altered)
            .is_err());
        assert!(!db
            .finish_factory_worker(&room, &ordering.node_key, &altered, "done", "result")
            .unwrap());
        assert!(db
            .finish_factory_worker(&room, &ordering.node_key, &req, "done", "result")
            .unwrap());
        assert!(!db
            .finish_factory_worker(&room, &ordering.node_key, &req, "done", "result")
            .unwrap());
        drop(db);
        let mut db = SqliteRoomStore::open(&path).unwrap();
        assert!(db
            .reserve_factory_worker_bound(&room, &ordering, &local, &req)
            .is_err());
        let generation = db.begin_replica_import_bound(&room, &ordering).unwrap();
        assert!(db
            .finish_replica_import_bound(&room, generation, &ordering)
            .unwrap());
        let replay = db
            .reserve_factory_worker_bound(&room, &ordering, &local, &req)
            .unwrap();
        assert!(!replay.newly_reserved);
        assert_eq!(replay.receipt, first.receipt);
        assert_eq!(
            db.factory_worker_status(&room, &ordering.node_key, &req)
                .unwrap(),
            Some(FactoryWorkerStatus::Done("result".into()))
        );
        db.authority_begin_roster_revoke(&room, "bob").unwrap();
        assert!(db
            .reserve_factory_worker_bound(&room, &ordering, &local, &req)
            .is_err());
    }
    #[test]
    fn request_debug_redacts_prompt() {
        let mut req = request();
        req.prompt = "sensitive prompt sentinel".into();
        let rendered = format!("{req:?}");
        assert!(!rendered.contains(&req.prompt));
        assert!(rendered.contains("[redacted]"));
    }
    #[test]
    fn bounded_inputs_and_in_memory_store_fail_closed() {
        let mut db = SqliteRoomStore::open_in_memory().unwrap();
        let (room, ordering, local) = setup(&mut db);
        assert!(db
            .reserve_factory_worker_bound(&room, &ordering, &local, &request())
            .is_err());
        let mut req = request();
        req.prompt = "x".repeat(16385);
        assert!(!valid_request(&req));
        req = request();
        req.repo = "../secret".into();
        assert!(!valid_request(&req));
        req = request();
        req.attempt = 0;
        assert!(!valid_request(&req));
    }
}

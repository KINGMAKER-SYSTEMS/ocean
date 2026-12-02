//! Durable certificate enrollment for a connection-bound room principal.
//!
//! This table alone does not authorize a request. The daemon must verify the
//! certificate against the live TLS connection, and must check enrollment and
//! the room roster in the same critical section as the protected operation.
use super::*;

pub(super) const ROOM_AUTHORITY_DDL: &str = r#"
    CREATE TABLE IF NOT EXISTS room_authority_enrollments (
        generation INTEGER PRIMARY KEY AUTOINCREMENT,
        certificate_sha256 BLOB NOT NULL UNIQUE CHECK(length(certificate_sha256) = 32),
        node_key TEXT NOT NULL UNIQUE,
        user_id TEXT NOT NULL,
        member_id TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS room_factory_policy (
        room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
        repo TEXT NOT NULL,
        harness TEXT NOT NULL,
        PRIMARY KEY(room_id, repo, harness)
    );
    CREATE TABLE IF NOT EXISTS room_authority_pending_revocation (
        certificate_sha256 BLOB PRIMARY KEY REFERENCES room_authority_enrollments(certificate_sha256) ON DELETE CASCADE
    );
    CREATE TABLE IF NOT EXISTS room_factory_pending_revocation (
        room_id TEXT NOT NULL,
        repo TEXT NOT NULL,
        harness TEXT NOT NULL,
        PRIMARY KEY(room_id, repo, harness),
        FOREIGN KEY(room_id, repo, harness) REFERENCES room_factory_policy(room_id, repo, harness) ON DELETE CASCADE
    );
"#;

/// A certificate pin explicitly assigned to one tailnet node and room member.
/// A new enrollment always receives a new generation, including after revocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorityEnrollment {
    pub certificate_sha256: [u8; 32],
    pub node_key: String,
    pub user_id: u64,
    pub member_id: String,
    pub generation: i64,
}

impl SqliteRoomStore {
    /// Persist a deny before a potentially interrupted connection drain.
    pub fn authority_begin_revoke(&mut self, pin: &[u8; 32]) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_authority_enrollments WHERE certificate_sha256=?1)",
            params![pin.as_slice()],
            |r| r.get(0),
        )?;
        if exists {
            tx.execute("INSERT OR IGNORE INTO room_authority_pending_revocation(certificate_sha256) VALUES(?1)", params![pin.as_slice()])?;
        }
        tx.commit()?;
        Ok(exists)
    }

    /// Persist a rule deny before draining potentially active operations.
    pub fn authority_begin_factory_rule_revoke(
        &mut self,
        room: &RoomKey,
        repo: &str,
        harness: &str,
    ) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_factory_policy WHERE room_id=?1 AND repo=?2 AND harness=?3)", params![room.as_str(), repo, harness], |r| r.get(0))?;
        if exists {
            tx.execute("INSERT OR IGNORE INTO room_factory_pending_revocation(room_id,repo,harness) VALUES(?1,?2,?3)", params![room.as_str(), repo, harness])?;
        }
        tx.commit()?;
        Ok(exists)
    }

    /// Set a factory allow rule. Operator authentication belongs to the daemon.
    pub fn authority_set_factory_rule(
        &mut self,
        room: &RoomKey,
        repo: &str,
        harness: &str,
        allow: bool,
    ) -> Result<bool> {
        let valid_repo_part = |part: &str| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        let mut parts = repo.split('/');
        if room.as_str().trim() != room.as_str()
            || room.as_str().is_empty()
            || room.as_str().len() > 256
            || repo.len() > 512
            || !matches!((parts.next(), parts.next(), parts.next()), (Some(owner), Some(name), None) if valid_repo_part(owner) && valid_repo_part(name))
            || !matches!(harness, "ocean" | "claude-cli" | "codex-cli" | "cursor")
        {
            return Err(RoomStoreError::Encode("invalid factory rule".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        if allow {
            let pending: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_factory_pending_revocation WHERE room_id=?1 AND repo=?2 AND harness=?3)", params![room.as_str(), repo, harness], |r| r.get(0))?;
            if pending {
                return Err(RoomStoreError::Encode(
                    "factory rule revocation pending".into(),
                ));
            }
        }
        let changed = if allow {
            tx.execute(
                "INSERT OR IGNORE INTO room_factory_policy(room_id,repo,harness) VALUES(?1,?2,?3)",
                params![room.as_str(), repo, harness],
            )?
        } else {
            tx.execute(
                "DELETE FROM room_factory_policy WHERE room_id=?1 AND repo=?2 AND harness=?3",
                params![room.as_str(), repo, harness],
            )?
        };
        tx.commit()?;
        Ok(changed == 1)
    }

    /// Enroll an exact connection certificate and principal. An exact retry is
    /// idempotent; a conflicting certificate or node binding is refused.
    pub fn authority_enroll(
        &mut self,
        certificate_sha256: [u8; 32],
        node_key: &str,
        user_id: u64,
        member_id: &str,
    ) -> Result<AuthorityEnrollment> {
        if !node_key.starts_with("nodekey:")
            || node_key.len() <= 8
            || node_key.len() > 256
            || node_key.trim() != node_key
            || user_id == 0
            || member_id.is_empty()
            || member_id.len() > 256
            || member_id.trim() != member_id
        {
            return Err(RoomStoreError::Encode(
                "invalid authority enrollment".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pending: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_authority_pending_revocation WHERE certificate_sha256=?1)", params![certificate_sha256.as_slice()], |r| r.get(0))?;
        if pending {
            return Err(RoomStoreError::Encode(
                "certificate revocation pending".into(),
            ));
        }
        let existing = lookup_on(&tx, &certificate_sha256)?;
        if let Some(existing) = existing {
            if existing.node_key != node_key
                || existing.user_id != user_id
                || existing.member_id != member_id
            {
                return Err(RoomStoreError::Encode(
                    "conflicting authority enrollment".into(),
                ));
            }
            tx.commit()?;
            return Ok(existing);
        }
        let node_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_authority_enrollments WHERE node_key=?1)",
            params![node_key],
            |row| row.get(0),
        )?;
        if node_exists {
            return Err(RoomStoreError::Encode("node already enrolled".into()));
        }
        tx.execute(
            "INSERT INTO room_authority_enrollments(certificate_sha256,node_key,user_id,member_id) VALUES(?1,?2,?3,?4)",
            params![certificate_sha256.as_slice(), node_key, user_id.to_string(), member_id],
        )?;
        let generation = tx.last_insert_rowid();
        tx.commit()?;
        Ok(AuthorityEnrollment {
            certificate_sha256,
            node_key: node_key.into(),
            user_id,
            member_id: member_id.into(),
            generation,
        })
    }

    /// Revoke this exact certificate. A later re-enrollment gets a new
    /// generation so a live operation cannot survive revoke-and-readmit.
    pub fn authority_revoke(&mut self, certificate_sha256: &[u8; 32]) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count = tx.execute(
            "DELETE FROM room_authority_enrollments WHERE certificate_sha256=?1",
            params![certificate_sha256.as_slice()],
        )?;
        tx.commit()?;
        Ok(count == 1)
    }

    /// Resolve a verified live TLS pin. A cached result is not authority.
    pub fn authority_lookup(
        &self,
        certificate_sha256: &[u8; 32],
    ) -> Result<Option<AuthorityEnrollment>> {
        lookup_on(&self.conn, certificate_sha256)
    }

    /// Resolve the unique currently enrolled certificate for a configured node.
    pub fn authority_lookup_node(&self, node_key: &str) -> Result<Option<AuthorityEnrollment>> {
        let pin: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT certificate_sha256 FROM room_authority_enrollments WHERE node_key=?1",
                params![node_key],
                |row| row.get(0),
            )
            .optional()?;
        let Some(pin) = pin else { return Ok(None) };
        let pin: [u8; 32] = pin
            .try_into()
            .map_err(|_| RoomStoreError::Encode("invalid certificate pin".into()))?;
        Ok(lookup_on(&self.conn, &pin)?.filter(|entry| entry.node_key == node_key))
    }
}

/// Both enrollment and the caller-supplied identity are checked while the
/// transaction committing the protected operation is held.
pub(super) fn require_current_on(
    conn: &Connection,
    expected: &AuthorityEnrollment,
    node: &str,
    user: u64,
    member: &str,
) -> Result<()> {
    if expected.node_key != node
        || expected.user_id != user
        || expected.member_id != member
        || lookup_on(conn, &expected.certificate_sha256)?.as_ref() != Some(expected)
    {
        return Err(RoomStoreError::Encode(
            "room authority revoked or changed".into(),
        ));
    }
    Ok(())
}

pub(super) fn factory_rule_on(
    conn: &Connection,
    room: &RoomKey,
    repo: &str,
    harness: &str,
) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM room_factory_policy p WHERE p.room_id=?1 AND p.repo=?2 AND p.harness=?3 AND NOT EXISTS(SELECT 1 FROM room_factory_pending_revocation r WHERE r.room_id=p.room_id AND r.repo=p.repo AND r.harness=p.harness))", params![room.as_str(), repo, harness], |row| row.get(0))?)
}

pub(super) fn lookup_on(conn: &Connection, pin: &[u8; 32]) -> Result<Option<AuthorityEnrollment>> {
    let row: Option<(String, String, String, i64)> = conn.query_row(
        "SELECT node_key,user_id,member_id,generation FROM room_authority_enrollments e WHERE certificate_sha256=?1 AND NOT EXISTS(SELECT 1 FROM room_authority_pending_revocation r WHERE r.certificate_sha256=e.certificate_sha256)",
        params![pin.as_slice()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).optional()?;
    row.map(|(node_key, user, member_id, generation)| {
        let user_id: u64 = user
            .parse()
            .map_err(|_| RoomStoreError::Encode("invalid authority user id".into()))?;
        if user_id == 0
            || user != user_id.to_string()
            || generation <= 0
            || !node_key.starts_with("nodekey:")
            || node_key.len() <= 8
            || node_key.trim() != node_key
            || member_id.is_empty()
            || member_id.trim() != member_id
        {
            return Err(RoomStoreError::Encode(
                "invalid persisted authority enrollment".into(),
            ));
        }
        Ok(AuthorityEnrollment {
            certificate_sha256: *pin,
            node_key,
            user_id,
            member_id,
            generation,
        })
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ordering_store(path: &Path) -> (SqliteRoomStore, AuthorityEnrollment, RoomKey) {
        let mut store = SqliteRoomStore::open(path).unwrap();
        let room = RoomKey::new("shared");
        store
            .create_with_human(
                room.clone(),
                "Shared",
                None,
                None,
                RoomParticipant {
                    id: "alice".into(),
                    display_name: "Alice".into(),
                    kind: RoomParticipantKind::Human,
                },
                Utc::now(),
            )
            .unwrap();
        store
            .configure_room_replication(&room, "nodekey:one", true)
            .unwrap();
        let enrollment = store
            .authority_enroll([1; 32], "nodekey:one", 1, "alice")
            .unwrap();
        (store, enrollment, room)
    }

    #[test]
    fn bound_ordering_operations_recheck_enrollment_and_policy_after_revocation() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let (mut store, enrollment, room) = ordering_store(&path);
        let mut operator = SqliteRoomStore::open(&path).unwrap();
        assert!(store
            .authorized_replication_snapshot_bound(&room, &enrollment, None)
            .is_ok());
        assert!(store
            .submit_replicated_human_message_bound(
                &room,
                "nodekey:one",
                "alice",
                1,
                "event",
                "hello",
                Utc::now(),
                &enrollment
            )
            .is_ok());
        assert!(store
            .submit_factory_message_bound(
                &room,
                "nodekey:one",
                "alice",
                1,
                "work",
                "fix",
                "job",
                "owner/repo",
                "ocean",
                Utc::now(),
                &enrollment
            )
            .is_err());
        assert!(operator
            .authority_set_factory_rule(&room, "owner/repo", "ocean", true)
            .unwrap());
        let (_, original) = store
            .submit_factory_message_bound(
                &room,
                "nodekey:one",
                "alice",
                1,
                "work",
                "fix",
                "job",
                "owner/repo",
                "ocean",
                Utc::now(),
                &enrollment,
            )
            .unwrap();
        assert!(operator
            .authority_set_factory_rule(&room, "owner/repo", "ocean", false)
            .unwrap());
        // An accepted request can still retrieve its exact original receipt.
        let (_, retried) = store
            .submit_factory_message_bound(
                &room,
                "nodekey:one",
                "alice",
                1,
                "work",
                "fix",
                "job",
                "owner/repo",
                "ocean",
                Utc::now(),
                &enrollment,
            )
            .unwrap();
        assert_eq!(retried, original);
        let rejected = ReplicationWorkPending {
            event_id: "denied".into(),
            source_node: "nodekey:one".into(),
            author_id: "alice".into(),
            user_id: 1,
            body: "fix".into(),
            job_id: "job2".into(),
            repo: "owner/repo".into(),
            harness: "ocean".into(),
        };
        assert_eq!(
            store
                .reject_ordering_work_bound(&room, &rejected, &enrollment)
                .unwrap(),
            OrderingRejection::Rejected
        );
        assert!(operator
            .authority_set_factory_rule(&room, "owner/repo", "ocean", true)
            .unwrap());
        assert_eq!(
            store
                .reject_ordering_work_bound(&room, &rejected, &enrollment)
                .unwrap(),
            OrderingRejection::Rejected
        );
        let mut newly_allowed = rejected.clone();
        newly_allowed.event_id = "newly-allowed".into();
        assert!(store
            .reject_ordering_work_bound(&room, &newly_allowed, &enrollment)
            .is_err());
        operator.authority_revoke(&[1; 32]).unwrap();
        assert!(store
            .authorized_replication_snapshot_bound(&room, &enrollment, None)
            .is_err());
        assert!(store
            .submit_replicated_human_message_bound(
                &room,
                "nodekey:one",
                "alice",
                1,
                "new",
                "no",
                Utc::now(),
                &enrollment
            )
            .is_err());
        assert!(store
            .submit_factory_message_bound(
                &room,
                "nodekey:one",
                "alice",
                1,
                "work",
                "fix",
                "job",
                "owner/repo",
                "ocean",
                Utc::now(),
                &enrollment
            )
            .is_err());
        assert!(store
            .reject_ordering_work_bound(&room, &rejected, &enrollment)
            .is_err());
        let newer = operator
            .authority_enroll([1; 32], "nodekey:one", 1, "alice")
            .unwrap();
        assert!(store
            .authorized_replication_snapshot_bound(&room, &enrollment, None)
            .is_err());
        assert!(store
            .authorized_replication_snapshot_bound(&room, &newer, None)
            .is_ok());
    }

    #[test]
    fn concurrent_policy_revoke_wins_before_waiting_job_commit() {
        use std::sync::mpsc;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let (mut operator, enrollment, room) = ordering_store(&path);
        operator
            .authority_set_factory_rule(&room, "owner/repo", "ocean", true)
            .unwrap();
        let mut worker = SqliteRoomStore::open(&path).unwrap();
        let tx = operator
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        tx.execute(
            "DELETE FROM room_factory_policy WHERE room_id=?1 AND repo=?2 AND harness=?3",
            params![room.as_str(), "owner/repo", "ocean"],
        )
        .unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let job_room = room.clone();
        let handle = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let result = worker.submit_factory_message_bound(
                &job_room,
                "nodekey:one",
                "alice",
                1,
                "event",
                "fix",
                "job",
                "owner/repo",
                "ocean",
                Utc::now(),
                &enrollment,
            );
            done_tx.send(result.is_err()).unwrap();
        });
        started_rx.recv().unwrap();
        assert!(done_rx
            .recv_timeout(std::time::Duration::from_millis(100))
            .is_err());
        tx.commit().unwrap();
        assert!(done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap());
        handle.join().unwrap();
        assert!(operator.factory_job("job").unwrap().is_none());
    }

    #[test]
    fn closed_room_retention_removes_factory_rules() {
        let temp = tempfile::tempdir().unwrap();
        let (mut store, _, room) = ordering_store(&temp.path().join("rooms.db"));
        store
            .authority_set_factory_rule(&room, "owner/repo", "ocean", true)
            .unwrap();
        store.close(&room).unwrap();
        store.cut_closed_room(&room).unwrap();
        assert!(!factory_rule_on(&store.conn, &room, "owner/repo", "ocean").unwrap());
    }

    #[test]
    fn pending_certificate_and_rule_revocations_survive_restart_and_can_finish() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let (mut store, enrollment, room) = ordering_store(&path);
        store
            .authority_set_factory_rule(&room, "owner/repo", "ocean", true)
            .unwrap();
        assert!(store
            .authority_begin_factory_rule_revoke(&room, "owner/repo", "ocean")
            .unwrap());
        assert!(store
            .authority_begin_revoke(&enrollment.certificate_sha256)
            .unwrap());
        drop(store);
        let mut store = SqliteRoomStore::open(&path).unwrap();
        assert!(store
            .authority_lookup(&enrollment.certificate_sha256)
            .unwrap()
            .is_none());
        assert!(store
            .authority_lookup_node("nodekey:one")
            .unwrap()
            .is_none());
        assert!(store
            .authority_enroll(enrollment.certificate_sha256, "nodekey:one", 1, "alice")
            .is_err());
        assert!(store
            .authorized_replication_snapshot_bound(&room, &enrollment, None)
            .is_err());
        assert!(!factory_rule_on(&store.conn, &room, "owner/repo", "ocean").unwrap());
        assert!(store
            .authority_set_factory_rule(&room, "owner/repo", "ocean", true)
            .is_err());
        assert!(store
            .authority_begin_revoke(&enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .authority_begin_factory_rule_revoke(&room, "owner/repo", "ocean")
            .unwrap());
        assert!(store
            .authority_revoke(&enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .authority_set_factory_rule(&room, "owner/repo", "ocean", false)
            .unwrap());
        assert!(
            store
                .authority_enroll(enrollment.certificate_sha256, "nodekey:one", 1, "alice")
                .unwrap()
                .generation
                > enrollment.generation
        );
        assert!(store
            .authority_set_factory_rule(&room, "owner/repo", "ocean", true)
            .unwrap());
    }

    #[test]
    fn enrollment_is_unique_and_reenrollment_changes_generation() {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let pin = [1; 32];
        let first = store
            .authority_enroll(pin, "nodekey:one", u64::MAX, "alice")
            .unwrap();
        assert_eq!(
            store
                .authority_enroll(pin, "nodekey:one", u64::MAX, "alice")
                .unwrap(),
            first
        );
        assert!(store
            .authority_enroll(pin, "nodekey:two", 2, "bob")
            .is_err());
        assert!(store
            .authority_enroll([2; 32], "nodekey:one", 2, "bob")
            .is_err());
        assert!(store.authority_revoke(&pin).unwrap());
        assert_eq!(store.authority_lookup(&pin).unwrap(), None);
        assert!(!store.authority_revoke(&pin).unwrap());
        let next = store
            .authority_enroll(pin, "nodekey:one", u64::MAX, "alice")
            .unwrap();
        assert!(next.generation > first.generation);
    }

    #[test]
    fn revocation_survives_restart_and_never_reuses_generation() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rooms.db");
        let pin = [3; 32];
        let old_generation = {
            let mut store = SqliteRoomStore::open(&path).unwrap();
            let enrolled = store
                .authority_enroll(pin, "nodekey:one", 1, "alice")
                .unwrap();
            assert!(store.authority_revoke(&pin).unwrap());
            enrolled.generation
        };
        let mut store = SqliteRoomStore::open(&path).unwrap();
        assert_eq!(store.authority_lookup(&pin).unwrap(), None);
        assert!(
            store
                .authority_enroll(pin, "nodekey:one", 1, "alice")
                .unwrap()
                .generation
                > old_generation
        );
    }
}

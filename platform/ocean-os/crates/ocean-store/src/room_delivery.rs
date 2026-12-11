//! Durable ordering-node delivery reservations.
//!
//! A response that can outlive the ordering process must retain a durable
//! reservation until the authenticated replica confirms its downstream has
//! stopped producing protected bytes. A disconnect, timeout, or restart is
//! never itself an acknowledgement. This store module does not authenticate
//! sockets or prove a replica's acknowledgement is truthful.
use super::*;

pub(super) const ROOM_DELIVERY_DDL: &str = r#"
BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS room_delivery_reservations (
 token TEXT PRIMARY KEY,
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 certificate_sha256 BLOB NOT NULL CHECK(length(certificate_sha256)=32),
 node_key TEXT NOT NULL,
 user_id TEXT NOT NULL,
 member_id TEXT NOT NULL,
 generation INTEGER NOT NULL,
 released INTEGER NOT NULL DEFAULT 0 CHECK(released IN (0,1))
);
CREATE INDEX IF NOT EXISTS room_delivery_active_room ON room_delivery_reservations(room_id,member_id,released);
CREATE INDEX IF NOT EXISTS room_delivery_active_pin ON room_delivery_reservations(certificate_sha256,released);
-- The replica records the token before contacting ordering. Rows survive a
-- crash until a verified ordering release has been received and recorded.
CREATE TABLE IF NOT EXISTS room_delivery_replica_outbox (
 token TEXT PRIMARY KEY,
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 local_certificate BLOB NOT NULL CHECK(length(local_certificate)=32),
 local_generation INTEGER NOT NULL CHECK(local_generation > 0),
 ordering_certificate BLOB NOT NULL CHECK(length(ordering_certificate)=32),
 ordering_generation INTEGER NOT NULL CHECK(ordering_generation > 0),
 ordering_node TEXT NOT NULL,
 member_id TEXT NOT NULL,
 released INTEGER NOT NULL DEFAULT 0 CHECK(released IN (0,1))
);
CREATE INDEX IF NOT EXISTS room_delivery_replica_active ON room_delivery_replica_outbox(room_id,released);
-- A reservation is a durable response-delivery obligation. Enforce its
-- drain at the database boundary so generic RoomStore paths cannot bypass it.
-- Recreate old trigger definitions atomically when an existing DB is opened.
DROP TRIGGER IF EXISTS room_delivery_no_enrollment_delete;
DROP TRIGGER IF EXISTS room_delivery_no_enrollment_update;
DROP TRIGGER IF EXISTS room_delivery_no_participant_delete;
DROP TRIGGER IF EXISTS room_delivery_no_participant_identity_update;
DROP TRIGGER IF EXISTS room_delivery_no_close;
DROP TRIGGER IF EXISTS room_delivery_no_room_delete;
DROP TRIGGER IF EXISTS room_delivery_no_policy_delete;
DROP TRIGGER IF EXISTS room_delivery_no_policy_update;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_enrollment_delete
BEFORE DELETE ON room_authority_enrollments
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.certificate_sha256=OLD.certificate_sha256 AND d.released=0)
 OR EXISTS (SELECT 1 FROM room_delivery_replica_outbox d WHERE d.released=0 AND (d.local_certificate=OLD.certificate_sha256 OR d.ordering_certificate=OLD.certificate_sha256))
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_enrollment_update
BEFORE UPDATE ON room_authority_enrollments
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.certificate_sha256=OLD.certificate_sha256 AND d.released=0)
 OR EXISTS (SELECT 1 FROM room_delivery_replica_outbox d WHERE d.released=0 AND (d.local_certificate=OLD.certificate_sha256 OR d.ordering_certificate=OLD.certificate_sha256))
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_participant_delete
BEFORE DELETE ON participants
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.room_id AND d.member_id=OLD.id AND d.released=0)
 OR EXISTS (SELECT 1 FROM room_delivery_replica_outbox d WHERE d.room_id=OLD.room_id AND d.member_id=OLD.id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_participant_identity_update
BEFORE UPDATE OF room_id,id,kind ON participants
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.room_id AND d.member_id=OLD.id AND d.released=0)
 OR EXISTS (SELECT 1 FROM room_delivery_replica_outbox d WHERE d.room_id=OLD.room_id AND d.member_id=OLD.id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_close
BEFORE UPDATE OF closed_at ON rooms
WHEN OLD.closed_at IS NULL AND NEW.closed_at IS NOT NULL AND (EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.id AND d.released=0) OR EXISTS (SELECT 1 FROM room_delivery_replica_outbox d WHERE d.room_id=OLD.id AND d.released=0))
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_room_delete
BEFORE DELETE ON rooms
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.id AND d.released=0)
 OR EXISTS (SELECT 1 FROM room_delivery_replica_outbox d WHERE d.room_id=OLD.id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
-- Factory response reservations share the room fence. A policy revocation
-- cannot claim completion while any room delivery remains unacknowledged.
CREATE TRIGGER IF NOT EXISTS room_delivery_no_policy_delete
BEFORE DELETE ON room_factory_policy
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.room_id AND d.released=0)
 OR EXISTS (SELECT 1 FROM room_delivery_replica_outbox d WHERE d.room_id=OLD.room_id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_policy_update
BEFORE UPDATE ON room_factory_policy
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.room_id AND d.released=0)
 OR EXISTS (SELECT 1 FROM room_delivery_replica_outbox d WHERE d.room_id=OLD.room_id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
COMMIT;
"#;

const MAX_ACTIVE_PER_PRINCIPAL: i64 = 128;
// Unknown-token releases are durable so delayed reserve requests cannot race
// past recovery. Bound this anti-replay ledger per room and certificate; when
// exhausted, recovery fails closed instead of allowing unbounded storage.
const MAX_EARLY_RELEASES_PER_ROOM_PRINCIPAL: i64 = 1024;

/// Persisted replica-side obligation. Certificates and generations are
/// metadata only; private keys never enter the database or the room log.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingReplicaDelivery {
    pub token: String,
    pub room: RoomKey,
    pub local_certificate: [u8; 32],
    pub local_generation: i64,
    pub ordering_certificate: [u8; 32],
    pub ordering_generation: i64,
    pub ordering_node: String,
    pub member_id: String,
}

impl std::fmt::Debug for PendingReplicaDelivery {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingReplicaDelivery")
            .field("token", &"[redacted]")
            .field("room", &self.room)
            .field("ordering_node", &self.ordering_node)
            .field("member_id", &self.member_id)
            .finish_non_exhaustive()
    }
}

fn valid_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl SqliteRoomStore {
    /// Match an active obligation to the exact enrolled generation and room.
    /// This query is not authorization by itself: the caller must hold the
    /// shared connection fence, check live room authority, and serialize release
    /// with that fence while owning the multiplayer store exclusively.
    pub fn ordering_delivery_active(
        &self,
        room: &RoomKey,
        token: &str,
        enrollment: &AuthorityEnrollment,
    ) -> Result<bool> {
        if !valid_token(token) {
            return Ok(false);
        }
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_delivery_reservations WHERE token=?1 AND room_id=?2 AND certificate_sha256=?3 AND node_key=?4 AND user_id=?5 AND member_id=?6 AND generation=?7 AND released=0)",
            params![token, room.as_str(), enrollment.certificate_sha256.as_slice(), enrollment.node_key, enrollment.user_id.to_string(), enrollment.member_id, enrollment.generation],
            |row| row.get(0),
        )?)
    }

    /// Persist a single-use release obligation before sending a reserve
    /// request. This is not ordering authorization and does not permit a read.
    pub fn begin_replica_delivery(
        &mut self,
        room: &RoomKey,
        token: &str,
        local: &AuthorityEnrollment,
        ordering: &AuthorityEnrollment,
    ) -> Result<()> {
        if !valid_token(token) {
            return Err(RoomStoreError::Encode(
                "invalid delivery reservation".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        room_authority::require_current_on(
            &tx,
            local,
            &local.node_key,
            local.user_id,
            &local.member_id,
        )?;
        room_authority::require_current_on(
            &tx,
            ordering,
            &ordering.node_key,
            ordering.user_id,
            &ordering.member_id,
        )?;
        let ready: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_replication p JOIN room_replication_import_holds h ON h.room_id=p.room_id JOIN rooms r ON r.id=p.room_id WHERE p.room_id=?1 AND p.local_role='replica' AND p.ordering_node=?2 AND h.active=0 AND r.closed_at IS NULL) AND NOT EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=?1) AND NOT EXISTS(SELECT 1 FROM room_pending_close WHERE room_id=?1)",
            params![room.as_str(), ordering.node_key], |row| row.get(0),
        )?;
        if !ready
            || local.node_key == ordering.node_key
            || !room_authority::room_member_on(&tx, room, &local.member_id)?
        {
            return Err(RoomStoreError::Encode(
                "replica delivery authority unavailable".into(),
            ));
        }
        let active: i64 = tx.query_row(
            "SELECT count(*) FROM room_delivery_replica_outbox WHERE released=0",
            [],
            |row| row.get(0),
        )?;
        if active >= MAX_ACTIVE_PER_PRINCIPAL {
            return Err(RoomStoreError::Encode(
                "replica delivery capacity exhausted".into(),
            ));
        }
        let changed = tx.execute(
            "INSERT OR IGNORE INTO room_delivery_replica_outbox(token,room_id,local_certificate,local_generation,ordering_certificate,ordering_generation,ordering_node,member_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![token,room.as_str(),local.certificate_sha256.as_slice(),local.generation,ordering.certificate_sha256.as_slice(),ordering.generation,ordering.node_key,local.member_id],
        )?;
        if changed != 1 {
            return Err(RoomStoreError::Encode(
                "replica delivery reservation already used".into(),
            ));
        }
        tx.commit()?;
        Ok(())
    }

    /// Recovery inventory is available even during pending revocation or an
    /// import hold. The caller must authenticate the exact ordering peer before
    /// treating any remote release response as authoritative.
    pub fn pending_replica_deliveries(&self) -> Result<Vec<PendingReplicaDelivery>> {
        let mut statement = self.conn.prepare("SELECT token,room_id,local_certificate,local_generation,ordering_certificate,ordering_generation,ordering_node,member_id FROM room_delivery_replica_outbox WHERE released=0 ORDER BY rowid LIMIT 129")?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if rows.len() > 128 {
            return Err(RoomStoreError::Encode(
                "replica delivery inventory exceeds bound".into(),
            ));
        }
        rows.into_iter()
            .map(
                |(
                    token,
                    room,
                    local,
                    local_generation,
                    ordering,
                    ordering_generation,
                    ordering_node,
                    member_id,
                )| {
                    let local_certificate = local.try_into().map_err(|_| {
                        RoomStoreError::Encode("invalid local delivery certificate".into())
                    })?;
                    let ordering_certificate = ordering.try_into().map_err(|_| {
                        RoomStoreError::Encode("invalid ordering delivery certificate".into())
                    })?;
                    if !valid_token(&token)
                        || room.is_empty()
                        || room.trim() != room
                        || local_generation <= 0
                        || ordering_generation <= 0
                        || !ordering_node.starts_with("nodekey:")
                        || ordering_node.len() <= 8
                        || ordering_node.trim() != ordering_node
                        || member_id.is_empty()
                        || member_id.trim() != member_id
                    {
                        return Err(RoomStoreError::Encode(
                            "invalid replica delivery obligation".into(),
                        ));
                    }
                    Ok(PendingReplicaDelivery {
                        token,
                        room: RoomKey::new(room),
                        local_certificate,
                        local_generation,
                        ordering_certificate,
                        ordering_generation,
                        ordering_node,
                        member_id,
                    })
                },
            )
            .collect()
    }

    /// Mark one exact obligation released only after the daemon receives an
    /// authenticated ordering response. Store parameters are not that proof.
    pub fn finish_replica_delivery(&mut self, item: &PendingReplicaDelivery) -> Result<bool> {
        if !valid_token(&item.token) {
            return Err(RoomStoreError::Encode(
                "invalid delivery reservation".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute("UPDATE room_delivery_replica_outbox SET released=1 WHERE token=?1 AND room_id=?2 AND local_certificate=?3 AND local_generation=?4 AND ordering_certificate=?5 AND ordering_generation=?6 AND ordering_node=?7 AND member_id=?8",params![item.token,item.room.as_str(),item.local_certificate.as_slice(),item.local_generation,item.ordering_certificate.as_slice(),item.ordering_generation,item.ordering_node,item.member_id])?;
        tx.commit()?;
        Ok(changed == 1)
    }

    /// Reserve one single-use response for the exact ordering-room principal.
    /// Even an exact token replay is refused: one reservation cannot authorize
    /// two concurrent response bodies, because one release could then free both.
    pub fn reserve_ordering_delivery(
        &mut self,
        room: &RoomKey,
        token: &str,
        enrollment: &AuthorityEnrollment,
    ) -> Result<()> {
        if !valid_token(token) {
            return Err(RoomStoreError::Encode(
                "invalid delivery reservation".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        room_authority::require_current_on(
            &tx,
            enrollment,
            &enrollment.node_key,
            enrollment.user_id,
            &enrollment.member_id,
        )?;
        let ordering: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_replication WHERE room_id=?1 AND local_role='ordering')",
            [room.as_str()], |row| row.get(0),
        )?;
        if !ordering || !room_authority::room_member_on(&tx, room, &enrollment.member_id)? {
            return Err(RoomStoreError::Encode(
                "ordering room authority unavailable".into(),
            ));
        }
        let active: i64 = tx.query_row(
            "SELECT count(*) FROM room_delivery_reservations WHERE certificate_sha256=?1 AND released=0",
            [enrollment.certificate_sha256.as_slice()], |row| row.get(0),
        )?;
        if active >= MAX_ACTIVE_PER_PRINCIPAL {
            return Err(RoomStoreError::Encode(
                "delivery reservation capacity exhausted".into(),
            ));
        }
        let changed = tx.execute(
            "INSERT OR IGNORE INTO room_delivery_reservations(token,room_id,certificate_sha256,node_key,user_id,member_id,generation) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![token,room.as_str(),enrollment.certificate_sha256.as_slice(),enrollment.node_key,enrollment.user_id.to_string(),enrollment.member_id,enrollment.generation],
        )?;
        if changed != 1 {
            return Err(RoomStoreError::Encode(
                "delivery reservation already used".into(),
            ));
        }
        tx.commit()?;
        Ok(())
    }

    /// Release only the exact reservation authenticated by the live TLS leaf.
    /// This intentionally works after enrollment enters pending revocation so
    /// a disconnected replica can acknowledge its downstream drain on return.
    /// An unknown release creates an already-released tombstone while the
    /// certificate is still enrolled (including pending revocation). This
    /// prevents a delayed reserve from arriving after a recovery release.
    pub fn release_ordering_delivery(
        &mut self,
        room: &RoomKey,
        token: &str,
        pin: &[u8; 32],
    ) -> Result<bool> {
        if !valid_token(token) {
            return Err(RoomStoreError::Encode(
                "invalid delivery reservation".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<(String, Vec<u8>)> = tx
            .query_row(
                "SELECT room_id,certificate_sha256 FROM room_delivery_reservations WHERE token=?1",
                [token],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let changed = if let Some((prior_room, prior_pin)) = prior {
            if prior_room != room.as_str() || prior_pin != pin.as_slice() {
                return Ok(false);
            }
            tx.execute(
                "UPDATE room_delivery_reservations SET released=1 WHERE token=?1",
                [token],
            )?
        } else {
            let enrollment: Option<(String, String, String, i64)> = tx.query_row(
                "SELECT node_key,user_id,member_id,generation FROM room_authority_enrollments WHERE certificate_sha256=?1",
                [pin.as_slice()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
            ).optional()?;
            let ordering: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM room_replication WHERE room_id=?1 AND local_role='ordering')",
                [room.as_str()], |row| row.get(0),
            )?;
            let Some((node, user, member, generation)) = enrollment.filter(|_| ordering) else {
                return Ok(false);
            };
            // Pending revocation is deliberately allowed, but a foreign member
            // must not learn that this ordering room exists or fill its ledger.
            let member_present: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM participants p JOIN rooms r ON r.id=p.room_id WHERE p.room_id=?1 AND p.id=?2 AND p.kind='human' AND r.closed_at IS NULL)",
                params![room.as_str(),member], |row| row.get(0),
            )?;
            if !member_present {
                return Ok(false);
            }
            let early: i64 = tx.query_row(
                "SELECT count(*) FROM room_delivery_reservations WHERE room_id=?1 AND certificate_sha256=?2 AND released=1 AND generation<0",
                params![room.as_str(),pin.as_slice()], |row| row.get(0),
            )?;
            if early >= MAX_EARLY_RELEASES_PER_ROOM_PRINCIPAL {
                return Err(RoomStoreError::Encode(
                    "early delivery release capacity exhausted".into(),
                ));
            }
            // Negative generation marks an early tombstone without altering
            // the schema that shipped at 21f298c4. Existing real reservations
            // always record positive AUTOINCREMENT enrollment generations.
            let generation = generation
                .checked_neg()
                .filter(|value| *value < 0)
                .ok_or_else(|| RoomStoreError::Encode("invalid enrollment generation".into()))?;
            tx.execute(
                "INSERT INTO room_delivery_reservations(token,room_id,certificate_sha256,node_key,user_id,member_id,generation,released) VALUES(?1,?2,?3,?4,?5,?6,?7,1)",
                params![token,room.as_str(),pin.as_slice(),node,user,member,generation],
            )?
        };
        tx.commit()?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use ocean_core::{RoomParticipant, RoomParticipantKind};

    // Exact delivery DDL shipped at 21f298c4, embedded so migration tests do not require Git.
    const PRE_REPLICA_OUTBOX_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS room_delivery_reservations (
 token TEXT PRIMARY KEY,
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
 certificate_sha256 BLOB NOT NULL CHECK(length(certificate_sha256)=32),
 node_key TEXT NOT NULL,
 user_id TEXT NOT NULL,
 member_id TEXT NOT NULL,
 generation INTEGER NOT NULL,
 released INTEGER NOT NULL DEFAULT 0 CHECK(released IN (0,1))
);
CREATE INDEX IF NOT EXISTS room_delivery_active_room ON room_delivery_reservations(room_id,member_id,released);
CREATE INDEX IF NOT EXISTS room_delivery_active_pin ON room_delivery_reservations(certificate_sha256,released);
-- A reservation is a durable response-delivery obligation. Enforce its
-- drain at the database boundary so generic RoomStore paths cannot bypass it.
CREATE TRIGGER IF NOT EXISTS room_delivery_no_enrollment_delete
BEFORE DELETE ON room_authority_enrollments
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.certificate_sha256=OLD.certificate_sha256 AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_enrollment_update
BEFORE UPDATE ON room_authority_enrollments
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.certificate_sha256=OLD.certificate_sha256 AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_participant_delete
BEFORE DELETE ON participants
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.room_id AND d.member_id=OLD.id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_participant_identity_update
BEFORE UPDATE OF room_id,id,kind ON participants
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.room_id AND d.member_id=OLD.id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_close
BEFORE UPDATE OF closed_at ON rooms
WHEN OLD.closed_at IS NULL AND NEW.closed_at IS NOT NULL AND EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_room_delete
BEFORE DELETE ON rooms
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
-- Factory response reservations share the room fence. A policy revocation
-- cannot claim completion while any room delivery remains unacknowledged.
CREATE TRIGGER IF NOT EXISTS room_delivery_no_policy_delete
BEFORE DELETE ON room_factory_policy
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.room_id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
CREATE TRIGGER IF NOT EXISTS room_delivery_no_policy_update
BEFORE UPDATE ON room_factory_policy
WHEN EXISTS (SELECT 1 FROM room_delivery_reservations d WHERE d.room_id=OLD.room_id AND d.released=0)
BEGIN SELECT RAISE(ABORT, 'replica delivery acknowledgement pending'); END;
"#;

    fn setup(path: &std::path::Path) -> (SqliteRoomStore, RoomKey, AuthorityEnrollment) {
        let mut store = SqliteRoomStore::open(path).unwrap();
        let room = RoomKey::new("shared");
        store
            .create(room.clone(), "Shared", None, Utc::now())
            .unwrap();
        store
            .add_participant(
                &room,
                RoomParticipant {
                    id: "bob".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Bob".into(),
                },
                Utc::now(),
            )
            .unwrap();
        store
            .configure_room_replication(&room, "nodekey:ordering", true)
            .unwrap();
        let enrollment = store
            .authority_enroll([7; 32], "nodekey:bob", 2, "bob")
            .unwrap();
        (store, room, enrollment)
    }

    #[test]
    fn unacknowledged_delivery_blocks_revocation_through_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let (mut store, room, enrollment) = setup(&path);
        let token = "ab".repeat(32);
        store
            .reserve_ordering_delivery(&room, &token, &enrollment)
            .unwrap();
        assert!(store
            .ordering_delivery_active(&room, &token, &enrollment)
            .unwrap());
        let mut wrong_generation = enrollment.clone();
        wrong_generation.generation += 1;
        assert!(!store
            .ordering_delivery_active(&room, &token, &wrong_generation)
            .unwrap());
        assert!(!store
            .ordering_delivery_active(&RoomKey::new("other"), &token, &enrollment)
            .unwrap());
        assert!(store
            .reserve_ordering_delivery(&room, &token, &enrollment)
            .is_err());
        assert!(store
            .authority_begin_revoke(&enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .authority_revoke(&enrollment.certificate_sha256)
            .is_err());
        assert!(store
            .reserve_ordering_delivery(&room, &"cd".repeat(32), &enrollment)
            .is_err());
        drop(store);
        let mut store = SqliteRoomStore::open(&path).unwrap();
        assert!(store
            .ordering_delivery_active(&room, &token, &enrollment)
            .unwrap());
        assert!(store
            .authority_lookup(&enrollment.certificate_sha256)
            .unwrap()
            .is_none());
        assert!(store
            .authority_revoke(&enrollment.certificate_sha256)
            .is_err());
        assert!(!store
            .release_ordering_delivery(&room, &token, &[8; 32])
            .unwrap());
        assert!(store
            .release_ordering_delivery(&room, &token, &enrollment.certificate_sha256)
            .unwrap());
        assert!(!store
            .ordering_delivery_active(&room, &token, &enrollment)
            .unwrap());
        assert!(store
            .release_ordering_delivery(&room, &token, &enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .authority_revoke(&enrollment.certificate_sha256)
            .unwrap());
        let readmitted = store
            .authority_enroll([9; 32], "nodekey:bob", 2, "bob")
            .unwrap();
        assert!(readmitted.generation > enrollment.generation);
        assert!(store
            .reserve_ordering_delivery(&room, &token, &readmitted)
            .is_err());
    }

    #[test]
    fn delivery_blocks_roster_and_close_until_exact_release() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, room, enrollment) = setup(&dir.path().join("rooms.db"));
        let token = "12".repeat(32);
        store
            .reserve_ordering_delivery(&room, &token, &enrollment)
            .unwrap();
        store
            .authority_set_factory_rule(&room, "owner/repo", "ocean", true)
            .unwrap();
        assert!(store
            .authority_begin_factory_rule_revoke(&room, "owner/repo", "ocean")
            .unwrap());
        assert!(store
            .authority_set_factory_rule(&room, "owner/repo", "ocean", false)
            .is_err());
        assert!(store.close(&room).is_err());
        assert!(store.remove_participant(&room, "bob", Utc::now()).is_err());
        assert!(store
            .add_participant(
                &room,
                RoomParticipant {
                    id: "bob".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Replacement".into()
                },
                Utc::now()
            )
            .is_err());
        assert!(store.authority_begin_roster_revoke(&room, "bob").unwrap());
        assert!(store
            .authority_finish_roster_revoke(&room, "bob", Utc::now())
            .is_err());
        assert!(store
            .release_ordering_delivery(&room, &token, &enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .authority_set_factory_rule(&room, "owner/repo", "ocean", false)
            .unwrap());
        assert!(store
            .authority_finish_roster_revoke(&room, "bob", Utc::now())
            .unwrap()
            .is_some());
        assert!(!store.authority_room_member(&room, "bob").unwrap());
    }

    #[test]
    fn reservation_refuses_ambiguous_ids_and_unenrolled_members() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, room, enrollment) = setup(&dir.path().join("rooms.db"));
        for token in ["short".to_string(), "A".repeat(64), "z".repeat(64)] {
            assert!(store
                .reserve_ordering_delivery(&room, &token, &enrollment)
                .is_err());
        }
        assert!(store.authority_begin_roster_revoke(&room, "bob").unwrap());
        assert!(store
            .reserve_ordering_delivery(&room, &"12".repeat(32), &enrollment)
            .is_err());
    }

    #[test]
    fn recovery_release_before_delayed_reserve_is_a_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let (mut store, room, enrollment) = setup(&path);
        let token = "ab".repeat(32);
        assert!(!store
            .release_ordering_delivery(&room, &token, &[8; 32])
            .unwrap());
        assert!(store
            .release_ordering_delivery(&room, &token, &enrollment.certificate_sha256)
            .unwrap());
        drop(store);
        let mut store = SqliteRoomStore::open(&path).unwrap();
        assert!(store
            .reserve_ordering_delivery(&room, &token, &enrollment)
            .is_err());
        assert!(store
            .release_ordering_delivery(&room, &token, &enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .authority_revoke(&enrollment.certificate_sha256)
            .unwrap());
    }

    #[test]
    fn unknown_release_requires_room_membership_even_during_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, room, enrollment) = setup(&dir.path().join("rooms.db"));
        let other = RoomKey::new("foreign");
        store
            .create(other.clone(), "Foreign", None, Utc::now())
            .unwrap();
        store
            .add_participant(
                &other,
                RoomParticipant {
                    id: "carol".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Carol".into(),
                },
                Utc::now(),
            )
            .unwrap();
        store
            .configure_room_replication(&other, "nodekey:ordering", true)
            .unwrap();
        let token = "ab".repeat(32);
        assert!(!store
            .release_ordering_delivery(&other, &token, &enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .authority_begin_revoke(&enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .release_ordering_delivery(&room, &token, &enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .reserve_ordering_delivery(&room, &token, &enrollment)
            .is_err());
    }

    #[test]
    fn early_release_quota_preserves_release_of_real_reservations() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, room, enrollment) = setup(&dir.path().join("rooms.db"));
        let active = "ff".repeat(32);
        store
            .reserve_ordering_delivery(&room, &active, &enrollment)
            .unwrap();
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<1023) INSERT INTO room_delivery_reservations(token,room_id,certificate_sha256,node_key,user_id,member_id,generation,released) SELECT printf('%064x',x),?1,?2,'nodekey:bob','2','bob',-1,1 FROM n",
            params![room.as_str(),enrollment.certificate_sha256.as_slice()],
        ).unwrap();
        assert!(store
            .release_ordering_delivery(&room, &"ee".repeat(32), &enrollment.certificate_sha256)
            .is_err());
        assert!(store
            .authority_revoke(&enrollment.certificate_sha256)
            .is_err());
        assert!(store
            .release_ordering_delivery(&room, &active, &enrollment.certificate_sha256)
            .unwrap());
        assert!(store
            .authority_revoke(&enrollment.certificate_sha256)
            .unwrap());
    }

    #[test]
    fn replica_obligation_survives_restart_and_requires_exact_ack() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replica.db");
        let room = RoomKey::new("replica");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut store = SqliteRoomStore::open(&path).unwrap();
        store
            .provision_room_replica(&room, "Replica", "nodekey:owner", &[bob], Utc::now())
            .unwrap();
        let local = store
            .authority_enroll([1; 32], "nodekey:bob", 2, "bob")
            .unwrap();
        let ordering = store
            .authority_enroll([2; 32], "nodekey:owner", 1, "alice")
            .unwrap();
        let generation = store.begin_replica_import(&room).unwrap();
        assert!(store.finish_replica_import(&room, generation).unwrap());
        let token = "ab".repeat(32);
        store
            .begin_replica_delivery(&room, &token, &local, &ordering)
            .unwrap();
        assert!(store
            .begin_replica_delivery(&room, &token, &local, &ordering)
            .is_err());
        let item = store.pending_replica_deliveries().unwrap().pop().unwrap();
        assert!(!format!("{item:?}").contains(&token));
        assert!(store
            .authority_begin_revoke(&local.certificate_sha256)
            .unwrap());
        assert!(store.authority_revoke(&local.certificate_sha256).is_err());
        assert!(store.close(&room).is_err());
        drop(store);
        let mut reopened = SqliteRoomStore::open(&path).unwrap();
        assert_eq!(
            reopened.pending_replica_deliveries().unwrap(),
            vec![item.clone()]
        );
        let mut wrong = item.clone();
        wrong.ordering_generation += 1;
        assert!(!reopened.finish_replica_delivery(&wrong).unwrap());
        assert!(reopened
            .authority_revoke(&local.certificate_sha256)
            .is_err());
        assert!(reopened.finish_replica_delivery(&item).unwrap());
        assert!(reopened.pending_replica_deliveries().unwrap().is_empty());
        assert!(reopened
            .authority_revoke(&local.certificate_sha256)
            .unwrap());
    }

    #[test]
    fn disconnected_replica_keeps_ordering_revoke_pending_until_recovery_ack() {
        let dir = tempfile::tempdir().unwrap();
        let ordering_path = dir.path().join("ordering.db");
        let replica_path = dir.path().join("replica.db");
        let (mut ordering_store, room, ordering_peer) = setup(&ordering_path);
        let mut replica_store = SqliteRoomStore::open(&replica_path).unwrap();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        replica_store
            .provision_room_replica(&room, "Shared", "nodekey:ordering", &[bob], Utc::now())
            .unwrap();
        let local = replica_store
            .authority_enroll([7; 32], "nodekey:bob", 2, "bob")
            .unwrap();
        let ordering = replica_store
            .authority_enroll([8; 32], "nodekey:ordering", 1, "alice")
            .unwrap();
        let generation = replica_store.begin_replica_import(&room).unwrap();
        assert!(replica_store
            .finish_replica_import(&room, generation)
            .unwrap());
        let token = "ab".repeat(32);
        replica_store
            .begin_replica_delivery(&room, &token, &local, &ordering)
            .unwrap();
        ordering_store
            .reserve_ordering_delivery(&room, &token, &ordering_peer)
            .unwrap();
        assert!(ordering_store
            .authority_begin_revoke(&ordering_peer.certificate_sha256)
            .unwrap());
        assert!(ordering_store
            .authority_revoke(&ordering_peer.certificate_sha256)
            .is_err());
        // No disconnect, crash, or ordering restart constitutes a release.
        drop(replica_store);
        drop(ordering_store);
        let mut ordering_store = SqliteRoomStore::open(&ordering_path).unwrap();
        let mut replica_store = SqliteRoomStore::open(&replica_path).unwrap();
        assert!(ordering_store
            .authority_revoke(&ordering_peer.certificate_sha256)
            .is_err());
        let obligation = replica_store
            .pending_replica_deliveries()
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(obligation.token, token);
        // This models a verified cooperative release response; the store API
        // cannot itself authenticate the network or attest honest draining.
        assert!(ordering_store
            .release_ordering_delivery(&room, &token, &local.certificate_sha256)
            .unwrap());
        assert!(replica_store.finish_replica_delivery(&obligation).unwrap());
        assert!(ordering_store
            .authority_revoke(&ordering_peer.certificate_sha256)
            .unwrap());
        assert!(ordering_store
            .authority_enroll([7; 32], "nodekey:bob", 2, "bob")
            .is_err());
    }

    #[test]
    fn upgrade_replaces_21f_trigger_definitions_without_losing_reservations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upgrade.db");
        let (mut store, ordering_room, local) = setup(&path);
        let old_token = "aa".repeat(32);
        store
            .reserve_ordering_delivery(&ordering_room, &old_token, &local)
            .unwrap();
        let replica = RoomKey::new("replica");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        store
            .provision_room_replica(&replica, "Replica", "nodekey:owner", &[bob], Utc::now())
            .unwrap();
        let owner = store
            .authority_enroll([8; 32], "nodekey:owner", 1, "alice")
            .unwrap();
        // Reconstruct the exact previously shipped delivery schema. Existing
        // ordering reservations must survive the subsequent migration.
        store.conn.execute_batch("DROP TRIGGER room_delivery_no_enrollment_delete; DROP TRIGGER room_delivery_no_enrollment_update; DROP TRIGGER room_delivery_no_participant_delete; DROP TRIGGER room_delivery_no_participant_identity_update; DROP TRIGGER room_delivery_no_close; DROP TRIGGER room_delivery_no_room_delete; DROP TRIGGER room_delivery_no_policy_delete; DROP TRIGGER room_delivery_no_policy_update; DROP TABLE room_delivery_replica_outbox;").unwrap();
        store.conn.execute_batch(PRE_REPLICA_OUTBOX_DDL).unwrap();
        drop(store);
        let mut upgraded = SqliteRoomStore::open(&path).unwrap();
        let generation = upgraded.begin_replica_import(&replica).unwrap();
        assert!(upgraded
            .finish_replica_import(&replica, generation)
            .unwrap());
        upgraded
            .begin_replica_delivery(&replica, &"bb".repeat(32), &local, &owner)
            .unwrap();
        assert!(upgraded
            .authority_begin_revoke(&owner.certificate_sha256)
            .unwrap());
        assert!(upgraded
            .authority_revoke(&owner.certificate_sha256)
            .is_err());
        assert!(upgraded.close(&replica).is_err());
        assert!(upgraded
            .authority_begin_revoke(&local.certificate_sha256)
            .unwrap());
        assert!(upgraded
            .authority_revoke(&local.certificate_sha256)
            .is_err());
        let item = upgraded
            .pending_replica_deliveries()
            .unwrap()
            .pop()
            .unwrap();
        assert!(upgraded.finish_replica_delivery(&item).unwrap());
        assert!(upgraded
            .authority_revoke(&owner.certificate_sha256)
            .unwrap());
        // The pre-upgrade ordering reservation still independently blocks bob.
        assert!(upgraded
            .authority_revoke(&local.certificate_sha256)
            .is_err());
        assert!(upgraded
            .release_ordering_delivery(&ordering_room, &old_token, &local.certificate_sha256)
            .unwrap());
        assert!(upgraded
            .authority_revoke(&local.certificate_sha256)
            .unwrap());
    }
}

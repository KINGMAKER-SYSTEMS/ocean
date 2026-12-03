//! Durable ordering-node delivery reservations.
//!
//! A response that can outlive the ordering process must retain a durable
//! reservation until the authenticated replica confirms its downstream has
//! stopped producing protected bytes. A disconnect, timeout, or restart is
//! never itself an acknowledgement. This store module does not authenticate
//! sockets or prove a replica's acknowledgement is truthful.
use super::*;

pub(super) const ROOM_DELIVERY_DDL: &str = r#"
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

const MAX_ACTIVE_PER_PRINCIPAL: i64 = 128;

fn valid_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl SqliteRoomStore {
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
}

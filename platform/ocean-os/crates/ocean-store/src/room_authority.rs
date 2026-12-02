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
        lookup_on(&self.conn, &pin)
    }
}

pub(super) fn lookup_on(conn: &Connection, pin: &[u8; 32]) -> Result<Option<AuthorityEnrollment>> {
    let row: Option<(String, String, String, i64)> = conn.query_row(
        "SELECT node_key,user_id,member_id,generation FROM room_authority_enrollments WHERE certificate_sha256=?1",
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

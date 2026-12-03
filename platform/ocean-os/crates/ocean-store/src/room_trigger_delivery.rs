//! Durable, at-most-once scheduling claims for replicated human messages.
//!
//! Claim precedes any external effect. A crash after claim leaves the item
//! uncertain, and neither reopen nor an exact submission retry requeues it.
use super::*;

pub(crate) const DDL: &str = "CREATE TABLE IF NOT EXISTS room_ordering_trigger_delivery (\
 room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,\
 message_seq INTEGER NOT NULL, snapshot TEXT NOT NULL,\
 state TEXT NOT NULL CHECK(state IN ('pending','claimed','settled','held')),\
 PRIMARY KEY(room_id,message_seq))";
const MAX_SNAPSHOT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OrderingMessageTrigger {
    pub message: RoomMessage,
    pub policy: Option<RoomTriggerPolicy>,
    pub roster: Vec<RoomParticipant>,
}

fn invalid() -> RoomStoreError {
    RoomStoreError::Encode("ordering message trigger unavailable".into())
}

/// Must be called in the same transaction as a new accepted message.
pub(super) fn enqueue_on(
    tx: &rusqlite::Transaction<'_>,
    room: &RoomKey,
    message: &RoomMessage,
) -> Result<()> {
    let encoding: String = tx.query_row("PRAGMA encoding", [], |r| r.get(0))?;
    if !encoding.eq_ignore_ascii_case("UTF-8") {
        return Err(invalid());
    }
    let policy_bytes: Option<i64> = tx.query_row(
        "SELECT octet_length(trigger_policy) FROM rooms WHERE id=?1",
        [room.as_str()],
        |r| r.get(0),
    )?;
    if policy_bytes.is_some_and(|n| !(0..=65536).contains(&n)) {
        return Err(invalid());
    }
    let (count, bytes): (i64, i64) = tx.query_row(
        "SELECT count(*),COALESCE(sum(n),0) FROM (SELECT COALESCE(octet_length(id),0)+COALESCE(octet_length(kind),0)+COALESCE(octet_length(display_name),0) n FROM participants WHERE room_id=?1 LIMIT 129)",
        [room.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if count > 128 || bytes > 65536 {
        return Err(invalid());
    }
    let policy_json: Option<String> = tx.query_row(
        "SELECT trigger_policy FROM rooms WHERE id=?1",
        [room.as_str()],
        |r| r.get(0),
    )?;
    let policy = decode_policy(policy_json.as_deref())?;
    let mut statement = tx.prepare("SELECT id,kind,display_name FROM participants WHERE room_id=?1 ORDER BY position LIMIT 129")?;
    let rows = statement.query_map([room.as_str()], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut roster = Vec::with_capacity(count as usize);
    for row in rows {
        let (id, kind, display_name) = row?;
        roster.push(RoomParticipant {
            id,
            kind: decode_participant_kind(&kind)?,
            display_name,
        });
    }
    drop(statement);
    let snapshot = serde_json::to_string(&OrderingMessageTrigger {
        message: message.clone(),
        policy,
        roster,
    })
    .map_err(|_| invalid())?;
    if snapshot.len() > MAX_SNAPSHOT_BYTES {
        return Err(invalid());
    }
    let seq = i64::try_from(message.seq).map_err(|_| invalid())?;
    tx.execute("INSERT INTO room_ordering_trigger_delivery(room_id,message_seq,snapshot,state) VALUES(?1,?2,?3,'pending')", params![room.as_str(),seq,snapshot])?;
    Ok(())
}

impl SqliteRoomStore {
    /// Enumerate a bounded global page of pending work for startup recovery.
    /// Claimed/held items and closed rooms are never eligible for replay.
    pub fn pending_ordering_message_triggers_global(
        &self,
        limit: usize,
    ) -> Result<Vec<(RoomKey, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT q.room_id,q.message_seq,octet_length(q.room_id) FROM room_ordering_trigger_delivery q \
             JOIN rooms r ON r.id=q.room_id JOIN room_replication p ON p.room_id=r.id \
             WHERE q.state='pending' AND r.closed_at IS NULL AND p.local_role='ordering' \
             AND COALESCE((SELECT state FROM room_access WHERE room_id=r.id),'local')='local' \
             AND NOT EXISTS(SELECT 1 FROM room_federation WHERE room_id=r.id) \
             AND NOT EXISTS(SELECT 1 FROM messages WHERE room_id=r.id AND federated IS NOT NULL) \
             AND NOT EXISTS(SELECT 1 FROM room_ordering_legacy_quarantine WHERE room_id=r.id) \
             AND NOT EXISTS(SELECT 1 FROM room_pending_close WHERE room_id=r.id) \
             AND NOT EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=r.id) \
             ORDER BY q.room_id,q.message_seq LIMIT ?1"
        )?;
        let mut rows = stmt.query([limit.clamp(1, 128) as i64])?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next()? {
            let length: i64 = row.get(2)?;
            if !(1..=256).contains(&length) {
                return Err(invalid());
            }
            let room: String = row.get(0)?;
            let seq: i64 = row.get(1)?;
            pending.push((
                RoomKey::new(room),
                u64::try_from(seq).map_err(|_| invalid())?,
            ));
        }
        Ok(pending)
    }

    /// Bounded inventory of unclaimed sequences; claimed and held work is never returned.
    pub fn pending_ordering_message_triggers(
        &self,
        room: &RoomKey,
        limit: usize,
    ) -> Result<Vec<u64>> {
        let mut stmt = self.conn.prepare("SELECT message_seq FROM room_ordering_trigger_delivery WHERE room_id=?1 AND state='pending' ORDER BY message_seq LIMIT ?2")?;
        let rows = stmt.query_map(params![room.as_str(), limit.clamp(1, 128) as i64], |r| {
            r.get::<_, i64>(0)
        })?;
        rows.map(|r| u64::try_from(r?).map_err(|_| invalid()))
            .collect()
    }

    /// Atomically consume a pending item before any turn or other side effect.
    pub fn claim_ordering_message_trigger(
        &mut self,
        room: &RoomKey,
        seq: u64,
    ) -> Result<Option<OrderingMessageTrigger>> {
        let seq = i64::try_from(seq).map_err(|_| invalid())?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pending_authority: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_pending_close WHERE room_id=?1) OR EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=?1)",
            [room.as_str()], |row| row.get(0),
        )?;
        if pending_authority || !room_ordering_open::ordering_local_eligible_on(&tx, room)? {
            tx.commit()?;
            return Ok(None);
        }
        let length: Option<i64> = tx.query_row("SELECT octet_length(q.snapshot) FROM room_ordering_trigger_delivery q JOIN rooms r ON r.id=q.room_id WHERE q.room_id=?1 AND q.message_seq=?2 AND q.state='pending' AND r.closed_at IS NULL", params![room.as_str(),seq], |r| r.get(0)).optional()?;
        let Some(length) = length else {
            tx.commit()?;
            return Ok(None);
        };
        if length < 0 || length as usize > MAX_SNAPSHOT_BYTES {
            return Err(invalid());
        }
        let snapshot: String = tx.query_row("SELECT snapshot FROM room_ordering_trigger_delivery WHERE room_id=?1 AND message_seq=?2 AND state='pending'",params![room.as_str(),seq], |r| r.get(0))?;
        let item: OrderingMessageTrigger =
            serde_json::from_str(&snapshot).map_err(|_| invalid())?;
        if item.message.seq != seq as u64
            || item.message.author_kind != RoomParticipantKind::Human
            || item.message.kind != RoomMessageKind::Message
        {
            return Err(invalid());
        }
        if tx.execute("UPDATE room_ordering_trigger_delivery SET state='claimed' WHERE room_id=?1 AND message_seq=?2 AND state='pending'",params![room.as_str(),seq])? != 1 { return Err(invalid()); }
        tx.commit()?;
        Ok(Some(item))
    }

    fn finish_ordering_message_trigger(
        &mut self,
        room: &RoomKey,
        seq: u64,
        state: &str,
    ) -> Result<bool> {
        let seq = i64::try_from(seq).map_err(|_| invalid())?;
        Ok(self.conn.execute("UPDATE room_ordering_trigger_delivery SET state=?3 WHERE room_id=?1 AND message_seq=?2 AND state='claimed'",params![room.as_str(),seq,state])? == 1)
    }
    /// Settle only after the caller knows evaluation has completed.
    pub fn settle_ordering_message_trigger(&mut self, room: &RoomKey, seq: u64) -> Result<bool> {
        self.finish_ordering_message_trigger(room, seq, "settled")
    }
    /// Persist an uncertain or refused evaluation for explicit recovery.
    pub fn hold_ordering_message_trigger(&mut self, room: &RoomKey, seq: u64) -> Result<bool> {
        self.finish_ordering_message_trigger(room, seq, "held")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(path: &std::path::Path) -> (SqliteRoomStore, RoomKey, AuthorityEnrollment) {
        let mut store = SqliteRoomStore::open(path).unwrap();
        let room = RoomKey::new("shared");
        store
            .create(
                room.clone(),
                "Shared",
                Some(RoomTriggerPolicy {
                    on_mention: true,
                    ..Default::default()
                }),
                Utc::now(),
            )
            .unwrap();
        store
            .add_participant(
                &room,
                RoomParticipant {
                    id: "alice".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Alice".into(),
                },
                Utc::now(),
            )
            .unwrap();
        store
            .add_participant(
                &room,
                RoomParticipant {
                    id: "agent".into(),
                    kind: RoomParticipantKind::Agent,
                    display_name: "Agent".into(),
                },
                Utc::now(),
            )
            .unwrap();
        store
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let enrollment = store
            .authority_enroll([8; 32], "nodekey:alice", 8, "alice")
            .unwrap();
        (store, room, enrollment)
    }
    fn submit(
        store: &mut SqliteRoomStore,
        room: &RoomKey,
        enrollment: &AuthorityEnrollment,
        event: &str,
    ) -> RoomMessage {
        store
            .submit_replicated_human_message_bound(
                room,
                &enrollment.node_key,
                &enrollment.member_id,
                enrollment.user_id,
                event,
                "@agent hello",
                Utc::now(),
                enrollment,
            )
            .unwrap()
    }
    #[test]
    fn lost_reply_exact_retry_preserves_single_snapshot_and_never_replays_claim() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let (mut store, room, enrollment) = setup(&path);
        let event = "ab".repeat(32);
        let first = submit(&mut store, &room, &enrollment, &event);
        // Simulate a lost POST reply and a retry after the room changed.
        store
            .update(&room, None, Some(None), None, Utc::now())
            .unwrap();
        store
            .remove_participant(&room, "agent", Utc::now())
            .unwrap();
        let retry = submit(&mut store, &room, &enrollment, &event);
        assert_eq!(first, retry);
        assert_eq!(
            store.pending_ordering_message_triggers(&room, 128).unwrap(),
            vec![first.seq]
        );
        assert_eq!(
            store.pending_ordering_message_triggers_global(128).unwrap(),
            vec![(room.clone(), first.seq)]
        );
        let claimed = store
            .claim_ordering_message_trigger(&room, first.seq)
            .unwrap()
            .unwrap();
        assert_eq!(claimed.message, first);
        assert!(claimed.policy.unwrap().on_mention);
        assert!(claimed.roster.iter().any(|p| p.id == "agent"));
        drop(store);
        let mut reopened = SqliteRoomStore::open(&path).unwrap();
        assert!(reopened
            .pending_ordering_message_triggers(&room, 128)
            .unwrap()
            .is_empty());
        assert!(reopened
            .pending_ordering_message_triggers_global(128)
            .unwrap()
            .is_empty());
        assert!(reopened
            .claim_ordering_message_trigger(&room, first.seq)
            .unwrap()
            .is_none());
        assert_eq!(submit(&mut reopened, &room, &enrollment, &event), first);
        assert!(reopened
            .hold_ordering_message_trigger(&room, first.seq)
            .unwrap());
        assert!(!reopened
            .settle_ordering_message_trigger(&room, first.seq)
            .unwrap());
        drop(reopened);
        let reopened = SqliteRoomStore::open(&path).unwrap();
        assert!(reopened
            .pending_ordering_message_triggers(&room, 128)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn concurrent_claim_is_single_and_settle_is_terminal() {
        use std::sync::{Arc, Barrier};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let (mut store, room, enrollment) = setup(&path);
        let message = submit(&mut store, &room, &enrollment, &"cd".repeat(32));
        drop(store);
        let barrier = Arc::new(Barrier::new(2));
        let mut threads = Vec::new();
        for _ in 0..2 {
            let path = path.clone();
            let room = room.clone();
            let barrier = barrier.clone();
            let seq = message.seq;
            threads.push(std::thread::spawn(move || {
                let mut s = SqliteRoomStore::open(&path).unwrap();
                barrier.wait();
                s.claim_ordering_message_trigger(&room, seq)
                    .unwrap()
                    .is_some()
            }));
        }
        assert_eq!(
            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .filter(|won| *won)
                .count(),
            1
        );
        let mut reopened = SqliteRoomStore::open(&path).unwrap();
        assert!(reopened
            .settle_ordering_message_trigger(&room, message.seq)
            .unwrap());
        assert!(reopened
            .claim_ordering_message_trigger(&room, message.seq)
            .unwrap()
            .is_none());
    }

    #[test]
    fn closed_room_is_not_claimed_even_after_prior_inventory() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let (mut store, room, enrollment) = setup(&path);
        let message = submit(&mut store, &room, &enrollment, &"12".repeat(32));
        assert_eq!(
            store.pending_ordering_message_triggers_global(128).unwrap(),
            vec![(room.clone(), message.seq)]
        );
        store.close(&room).unwrap();
        assert!(store
            .pending_ordering_message_triggers_global(128)
            .unwrap()
            .is_empty());
        assert!(store
            .claim_ordering_message_trigger(&room, message.seq)
            .unwrap()
            .is_none());
    }

    #[test]
    fn quarantined_or_roster_pending_room_is_not_claimed_or_recovered() {
        let temp = tempfile::tempdir().unwrap();
        let (mut store, room, enrollment) = setup(&temp.path().join("rooms.db"));
        let message = submit(&mut store, &room, &enrollment, &"34".repeat(32));
        store
            .conn
            .execute(
                "INSERT INTO room_ordering_legacy_quarantine(room_id) VALUES(?1)",
                [room.as_str()],
            )
            .unwrap();
        assert!(store
            .pending_ordering_message_triggers_global(128)
            .unwrap()
            .is_empty());
        assert!(store
            .claim_ordering_message_trigger(&room, message.seq)
            .unwrap()
            .is_none());
        assert_eq!(
            store.pending_ordering_message_triggers(&room, 128).unwrap(),
            vec![message.seq]
        );
        // Only a test fixture clears the durable quarantine; production has no
        // automatic recovery path for a legacy federation conflict.
        store
            .conn
            .execute(
                "DELETE FROM room_ordering_legacy_quarantine WHERE room_id=?1",
                [room.as_str()],
            )
            .unwrap();
        store.authority_begin_roster_revoke(&room, "alice").unwrap();
        assert!(store
            .pending_ordering_message_triggers_global(128)
            .unwrap()
            .is_empty());
        assert!(store
            .claim_ordering_message_trigger(&room, message.seq)
            .unwrap()
            .is_none());
    }

    #[test]
    fn oversized_snapshot_rolls_back_acceptance() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let (mut store, room, enrollment) = setup(&path);
        store
            .conn
            .execute(
                "UPDATE rooms SET trigger_policy=?1 WHERE id=?2",
                params!["x".repeat(65537), room.as_str()],
            )
            .unwrap();
        assert!(store
            .submit_replicated_human_message_bound(
                &room,
                &enrollment.node_key,
                &enrollment.member_id,
                enrollment.user_id,
                &"ef".repeat(32),
                "hello",
                Utc::now(),
                &enrollment
            )
            .is_err());
        assert!(store
            .pending_ordering_message_triggers(&room, 128)
            .unwrap()
            .is_empty());
        assert!(!store
            .transcript(&room, None)
            .unwrap()
            .iter()
            .any(|m| m.body == "hello"));
    }
}

//! Durable status of an exact replica-originated human message.
//!
//! This is a store primitive, not read authorization. A caller must hold a
//! live ordering-node authority permit for the same principal through delivery.
//! Cached replica enrollment, a successful earlier sync and this status alone
//! cannot establish fresh access.
use super::*;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplicaClientStatus {
    Pending,
    Accepted { message_seq: u64 },
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicaClientReceipt {
    pub status: ReplicaClientStatus,
    pub body_sha256: String,
}

fn body_digest(body: &str) -> String {
    Sha256::digest(body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl SqliteRoomStore {
    /// Look up an exact client-generated message id for its original principal.
    /// A receipt is accepted only if the matching human message is already
    /// durable on this replica. Unknown, work-kind and other principals' ids
    /// return None; an active import/revocation hold is an error.
    pub fn replica_client_message_status(
        &mut self,
        room: &RoomKey,
        event: &str,
        node: &str,
        member: &str,
        user: u64,
    ) -> Result<Option<ReplicaClientReceipt>> {
        if event.len() != 64
            || !event
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || node.is_empty()
            || member.is_empty()
            || user == 0
        {
            return Err(RoomStoreError::Encode(
                "invalid client message identity".into(),
            ));
        }
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred)?;
        if self.replica_import_held(room)? || !self.authority_room_member(room, member)? {
            return Err(RoomStoreError::Encode(
                "replica client authority unavailable".into(),
            ));
        }
        let pending: Option<String> = tx.query_row(
            "SELECT o.body FROM room_replication_outbox o JOIN room_replication_principals p ON p.room_id=o.room_id AND p.event_id=o.event_id AND p.scope='replica' WHERE o.room_id=?1 AND o.event_id=?2 AND o.source_node=?3 AND o.author_id=?4 AND p.user_id=?5",
            params![room.as_str(),event,node,member,user.to_string()], |row| row.get(0),
        ).optional()?;
        let accepted: Option<(i64, String)> = tx.query_row(
            "SELECT x.seq,d.body FROM room_replication_receipts x JOIN room_replication_outbox_done d ON d.room_id=x.room_id AND d.event_id=x.event_id JOIN room_replication_principals p ON p.room_id=x.room_id AND p.event_id=x.event_id AND p.scope='replica' JOIN messages m ON m.room_id=x.room_id AND m.seq=x.seq WHERE x.room_id=?1 AND x.event_id=?2 AND x.scope='replica' AND x.job_json IS NULL AND d.kind='message' AND d.source_node=?3 AND d.author_id=?4 AND p.user_id=?5 AND m.author_id=d.author_id AND m.author_kind='human' AND m.kind='message' AND m.body=d.body",
            params![room.as_str(),event,node,member,user.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let rejected_json: Option<String> = tx.query_row(
            "SELECT x.item_json FROM room_replication_rejections x JOIN room_replication_principals p ON p.room_id=x.room_id AND p.event_id=x.event_id AND p.scope='replica' WHERE x.room_id=?1 AND x.event_id=?2 AND x.scope='replica' AND x.reason='cancelled_by_submitter' AND p.user_id=?3",
            params![room.as_str(),event,user.to_string()], |row| row.get(0),
        ).optional()?;
        let rejected = match rejected_json {
            Some(json) => {
                let item: ReplicationPending = serde_json::from_str(&json).map_err(|_| {
                    RoomStoreError::Encode("invalid message rejection receipt".into())
                })?;
                if item.event_id == event
                    && item.source_node == node
                    && item.author_id == member
                    && item.user_id == user
                {
                    Some(item.body)
                } else {
                    None
                }
            }
            None => None,
        };
        let status = match (pending, accepted, rejected) {
            (Some(body), None, None) => Some((ReplicaClientStatus::Pending, body)),
            (None, Some((seq, body)), None) => Some((
                ReplicaClientStatus::Accepted {
                    message_seq: u64::try_from(seq)
                        .map_err(|_| RoomStoreError::Encode("invalid receipt sequence".into()))?,
                },
                body,
            )),
            (None, None, Some(body)) => Some((ReplicaClientStatus::Rejected, body)),
            (None, None, None) => None,
            _ => {
                return Err(RoomStoreError::Encode(
                    "conflicting replica receipt state".into(),
                ))
            }
        };
        tx.commit()?;
        Ok(status.map(|(status, body)| ReplicaClientReceipt {
            status,
            body_sha256: body_digest(&body),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use ocean_core::{RoomParticipant, RoomParticipantKind};

    #[test]
    fn message_status_requires_exact_principal_and_durable_import() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("replica.db");
        let room = RoomKey::new("shared");
        let event = "ab".repeat(32);
        let now = Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut owner = SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner.add_participant(&room, bob.clone(), now).unwrap();
        owner
            .configure_room_replication(&room, "node-a", true)
            .unwrap();
        let mut replica = SqliteRoomStore::open(&path).unwrap();
        replica
            .provision_room_replica(&room, "Shared", "node-a", &[bob], now)
            .unwrap();
        let start = replica.begin_replica_import(&room).unwrap();
        replica.finish_replica_import(&room, start).unwrap();
        replica
            .enqueue_replica_message(&room, "node-b", "bob", 2, &event, "hello")
            .unwrap();
        assert_eq!(
            replica
                .replica_client_message_status(&room, &event, "node-b", "bob", 2)
                .unwrap(),
            Some(ReplicaClientReceipt {
                status: ReplicaClientStatus::Pending,
                body_sha256: body_digest("hello")
            })
        );
        assert_eq!(
            replica
                .replica_client_message_status(&room, &event, "node-other", "bob", 2)
                .unwrap(),
            None
        );
        assert_eq!(
            replica
                .replica_client_message_status(&room, &event, "node-b", "bob", 3)
                .unwrap(),
            None
        );
        assert!(replica
            .enqueue_replica_message(&room, "node-b", "bob", 2, &event, "different")
            .is_err());
        let pending = replica
            .pending_replica_messages(&room)
            .unwrap()
            .pop()
            .unwrap();
        let message = owner
            .submit_replicated_human_message(&room, "node-b", "bob", 2, &event, "hello", now)
            .unwrap();
        let import = replica.begin_replica_import(&room).unwrap();
        assert!(replica
            .replica_client_message_status(&room, &event, "node-b", "bob", 2)
            .is_err());
        for message in owner.transcript(&room, None).unwrap() {
            replica
                .ingest_replicated_room_message(&room, "node-a", &message)
                .unwrap();
        }
        assert!(replica
            .confirm_replica_message(&room, &pending, message.seq)
            .unwrap());
        assert!(replica
            .replica_client_message_status(&room, &event, "node-b", "bob", 2)
            .is_err());
        assert!(replica.finish_replica_import(&room, import).unwrap());
        drop(replica);
        let mut replica = SqliteRoomStore::open(&path).unwrap();
        // Startup restores the import hold until the ordering link is
        // revalidated. This fixture only exercises the store transition.
        assert!(replica
            .replica_client_message_status(&room, &event, "node-b", "bob", 2)
            .is_err());
        let restart = replica.begin_replica_import(&room).unwrap();
        assert!(replica.finish_replica_import(&room, restart).unwrap());
        assert_eq!(
            replica
                .replica_client_message_status(&room, &event, "node-b", "bob", 2)
                .unwrap(),
            Some(ReplicaClientReceipt {
                status: ReplicaClientStatus::Accepted {
                    message_seq: message.seq
                },
                body_sha256: body_digest("hello")
            })
        );
        assert_eq!(
            replica
                .replica_client_message_status(&room, &event, "node-b", "bob", 3)
                .unwrap(),
            None
        );
        assert!(replica
            .replica_client_message_status(&room, "not-a-client-id", "node-b", "bob", 2)
            .is_err());
        let cancelled = "cd".repeat(32);
        replica
            .enqueue_replica_message(&room, "node-b", "bob", 2, &cancelled, "cancel me")
            .unwrap();
        let item = replica
            .pending_replica_messages(&room)
            .unwrap()
            .into_iter()
            .find(|item| item.event_id == cancelled)
            .unwrap();
        let receipt = ReplicationMessageRejection {
            item,
            reason: "cancelled_by_submitter".into(),
        };
        assert!(replica.reject_replica_message(&room, &receipt).unwrap());
        assert_eq!(
            replica
                .replica_client_message_status(&room, &cancelled, "node-b", "bob", 2)
                .unwrap(),
            Some(ReplicaClientReceipt {
                status: ReplicaClientStatus::Rejected,
                body_sha256: body_digest("cancel me")
            })
        );
        assert_eq!(
            replica
                .replica_client_message_status(&room, &cancelled, "node-other", "bob", 2)
                .unwrap(),
            None
        );
        assert!(replica.authority_begin_roster_revoke(&room, "bob").unwrap());
        assert!(replica
            .replica_client_message_status(&room, &event, "node-b", "bob", 2)
            .is_err());
    }
}

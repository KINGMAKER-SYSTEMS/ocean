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
    /// Read an ordering-node receipt under the exact current certificate and
    /// room roster. The caller must retain a connection-bound delivery permit.
    /// Unknown ids return None; only exact message receipts can be returned.
    pub fn ordering_client_message_status_bound(
        &mut self,
        room: &RoomKey,
        event: &str,
        enrollment: &AuthorityEnrollment,
    ) -> Result<Option<ReplicaClientReceipt>> {
        if event.len() != 64
            || !event
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(RoomStoreError::Encode(
                "invalid client message identity".into(),
            ));
        }
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        room_authority::require_current_on(
            &tx,
            enrollment,
            &enrollment.node_key,
            enrollment.user_id,
            &enrollment.member_id,
        )?;
        room_authority::require_room_member_on(&tx, room, &enrollment.member_id)?;
        let ordering: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_replication p JOIN rooms r ON r.id=p.room_id WHERE p.room_id=?1 AND p.local_role='ordering' AND r.closed_at IS NULL)",
            [room.as_str()], |row| row.get(0),
        )?;
        if !ordering {
            return Err(RoomStoreError::Encode(
                "ordering authority unavailable".into(),
            ));
        }
        let accepted: Option<(i64, String)> = tx.query_row(
            "SELECT s.seq,s.body FROM room_replication_submissions s JOIN room_replication_submission_types t ON t.room_id=s.room_id AND t.event_id=s.event_id JOIN room_replication_principals p ON p.room_id=s.room_id AND p.event_id=s.event_id AND p.scope='ordering' JOIN messages m ON m.room_id=s.room_id AND m.seq=s.seq WHERE s.room_id=?1 AND s.event_id=?2 AND s.source_node=?3 AND s.author_id=?4 AND p.user_id=?5 AND t.kind='message' AND m.author_id=s.author_id AND m.author_kind='human' AND m.kind='message' AND m.body=s.body",
            params![room.as_str(), event, enrollment.node_key, enrollment.member_id, enrollment.user_id.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let rejected_json: Option<String> = tx.query_row(
            "SELECT x.item_json FROM room_replication_rejections x JOIN room_replication_principals p ON p.room_id=x.room_id AND p.event_id=x.event_id AND p.scope='ordering' WHERE x.room_id=?1 AND x.event_id=?2 AND x.scope='ordering' AND x.reason='cancelled_by_submitter' AND p.user_id=?3",
            params![room.as_str(), event, enrollment.user_id.to_string()], |row| row.get(0),
        ).optional()?;
        let rejected = match rejected_json {
            Some(json) => {
                let item: ReplicationPending = serde_json::from_str(&json).map_err(|_| {
                    RoomStoreError::Encode("invalid message rejection receipt".into())
                })?;
                if item.event_id == event
                    && item.source_node == enrollment.node_key
                    && item.author_id == enrollment.member_id
                    && item.user_id == enrollment.user_id
                {
                    Some(item.body)
                } else {
                    None
                }
            }
            None => None,
        };
        let result = match (accepted, rejected) {
            (Some((seq, body)), None) => Some((
                ReplicaClientStatus::Accepted {
                    message_seq: u64::try_from(seq)
                        .map_err(|_| RoomStoreError::Encode("invalid receipt sequence".into()))?,
                },
                body,
            )),
            (None, Some(body)) => Some((ReplicaClientStatus::Rejected, body)),
            (None, None) => None,
            _ => {
                return Err(RoomStoreError::Encode(
                    "conflicting ordering receipt state".into(),
                ))
            }
        };
        tx.commit()?;
        Ok(result.map(|(status, body)| ReplicaClientReceipt {
            status,
            body_sha256: body_digest(&body),
        }))
    }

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

    #[test]
    fn ordering_receipts_bind_exact_principal_body_and_survive_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("owner.db");
        let room = RoomKey::new("shared");
        let event = "ab".repeat(32);
        let cancelled = "cd".repeat(32);
        let now = Utc::now();
        let mut owner = SqliteRoomStore::open(&path).unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        for name in ["alice", "bob"] {
            owner
                .add_participant(
                    &room,
                    RoomParticipant {
                        id: name.into(),
                        kind: RoomParticipantKind::Human,
                        display_name: name.into(),
                    },
                    now,
                )
                .unwrap();
        }
        owner
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let alice = owner
            .authority_enroll([1; 32], "nodekey:alice", 1, "alice")
            .unwrap();
        let bob = owner
            .authority_enroll([2; 32], "nodekey:bob", 2, "bob")
            .unwrap();
        let accepted = owner
            .submit_replicated_human_message_bound(
                &room,
                &alice.node_key,
                &alice.member_id,
                alice.user_id,
                &event,
                "hello",
                now,
                &alice,
            )
            .unwrap();
        let pending = ReplicationPending {
            event_id: cancelled.clone(),
            source_node: alice.node_key.clone(),
            author_id: alice.member_id.clone(),
            user_id: alice.user_id,
            body: "cancel me".into(),
        };
        assert_eq!(
            owner
                .cancel_ordering_message_bound(&room, &pending, &alice)
                .unwrap(),
            OrderingRejection::Rejected
        );
        drop(owner);
        let mut owner = SqliteRoomStore::open(&path).unwrap();
        let receipt = owner
            .ordering_client_message_status_bound(&room, &event, &alice)
            .unwrap()
            .unwrap();
        assert_eq!(
            receipt.status,
            ReplicaClientStatus::Accepted {
                message_seq: accepted.seq
            }
        );
        assert_eq!(
            receipt.body_sha256,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(
            owner
                .ordering_client_message_status_bound(&room, &event, &bob)
                .unwrap(),
            None
        );
        let cancelled_receipt = owner
            .ordering_client_message_status_bound(&room, &cancelled, &alice)
            .unwrap()
            .unwrap();
        assert_eq!(cancelled_receipt.status, ReplicaClientStatus::Rejected);
        assert_eq!(cancelled_receipt.body_sha256, body_digest("cancel me"));
        assert!(owner
            .authority_begin_revoke(&alice.certificate_sha256)
            .unwrap());
        assert!(owner
            .ordering_client_message_status_bound(&room, &event, &alice)
            .is_err());
    }
}

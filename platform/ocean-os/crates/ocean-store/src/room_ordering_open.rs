//! Bounded, certificate-authorized ordering-room pages.
//!
//! This is a storage boundary, not peer authentication or a delivery fence.
//! The daemon must authenticate the live connection, project human-safe audit
//! messages, and hold authority until the protected response is delivered.
use super::*;

const MAX_PAGE_ROWS: usize = 32;
const MAX_PAGE_STRING_BYTES: i64 = 512 * 1024;
const MAX_ROSTER_ROWS: i64 = 128;
const MAX_ROSTER_STRING_BYTES: i64 = 64 * 1024;
const MAX_ROOM_NAME_BYTES: i64 = 4096;
const MAX_TIMESTAMP_BYTES: i64 = 128;

/// A bounded contiguous page from an ordering room. The caller must project
/// the raw messages for its audience before returning them to a human client.
pub struct OrderingRoomPage {
    pub room: Room,
    pub messages: Vec<RoomMessage>,
    pub has_more: bool,
    pub next_seq: Option<u64>,
}

fn invalid() -> RoomStoreError {
    RoomStoreError::Encode("ordering room page unavailable".into())
}

/// Shared eligibility fence for an ordering room, evaluated inside the caller's
/// immediate transaction so history and quarantine cannot race authorization.
pub(super) fn ordering_local_eligible_on(
    tx: &rusqlite::Transaction<'_>,
    room: &RoomKey,
) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM room_replication p JOIN rooms r ON r.id=p.room_id \
         WHERE p.room_id=?1 AND p.local_role='ordering' AND r.closed_at IS NULL \
         AND COALESCE((SELECT a.state FROM room_access a WHERE a.room_id=r.id),'local')='local' \
         AND NOT EXISTS(SELECT 1 FROM room_federation f WHERE f.room_id=r.id) \
         AND NOT EXISTS(SELECT 1 FROM messages m WHERE m.room_id=r.id AND m.federated IS NOT NULL) \
         AND NOT EXISTS(SELECT 1 FROM room_ordering_legacy_quarantine q WHERE q.room_id=r.id))",
        [room.as_str()],
        |row| row.get(0),
    )?)
}

impl SqliteRoomStore {
    /// Read current ordering authority, safe room metadata and the next
    /// contiguous bounded page in one SQLite transaction. SQL reads only byte
    /// lengths before hydrating any untrusted string. A single oversized row
    /// is an error, never silently skipped.
    pub fn ordering_room_page_bound(
        &mut self,
        room: &RoomKey,
        enrollment: &AuthorityEnrollment,
        after_seq: Option<u64>,
    ) -> Result<OrderingRoomPage> {
        if room.as_str().is_empty()
            || room.as_str().trim() != room.as_str()
            || room.as_str().len() > 256
        {
            return Err(invalid());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // octet_length reports bytes in the database encoding. Do not let a
        // legacy UTF-16 DB undercount its UTF-8 Rust/HTTP representation.
        let encoding: String = tx.query_row("PRAGMA encoding", [], |row| row.get(0))?;
        if !encoding.eq_ignore_ascii_case("UTF-8") {
            return Err(invalid());
        }
        room_authority::require_current_on(
            &tx,
            enrollment,
            &enrollment.node_key,
            enrollment.user_id,
            &enrollment.member_id,
        )?;
        room_authority::require_room_member_on(&tx, room, &enrollment.member_id)?;

        if !ordering_local_eligible_on(&tx, room)? {
            return Err(invalid());
        }
        let lengths: Option<(i64, i64, i64)> = tx
            .query_row(
                "SELECT octet_length(name), octet_length(created_at), octet_length(updated_at) \
                 FROM rooms WHERE id=?1",
                [room.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (name_bytes, created_bytes, updated_bytes) = lengths.ok_or_else(invalid)?;
        if !(0..=MAX_ROOM_NAME_BYTES).contains(&name_bytes)
            || !(0..=MAX_TIMESTAMP_BYTES).contains(&created_bytes)
            || !(0..=MAX_TIMESTAMP_BYTES).contains(&updated_bytes)
        {
            return Err(invalid());
        }

        // Read at most MAX_ROSTER_ROWS + 1 length records before allocating
        // any roster strings. octet_length reads text byte counts in SQLite.
        let (count, roster_bytes, largest): (i64, i64, i64) = tx.query_row(
            "SELECT count(*), COALESCE(sum(n),0), COALESCE(max(n),0) FROM \
             (SELECT COALESCE(octet_length(id),0)+COALESCE(octet_length(kind),0)+\
                     COALESCE(octet_length(display_name),0) AS n \
              FROM participants WHERE room_id=?1 ORDER BY position LIMIT 129)",
            [room.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if count > MAX_ROSTER_ROWS
            || roster_bytes > MAX_ROSTER_STRING_BYTES
            || largest > MAX_ROSTER_STRING_BYTES
        {
            return Err(invalid());
        }
        let mut total = i64::try_from(room.as_str().len()).map_err(|_| invalid())?
            + name_bytes
            + created_bytes
            + updated_bytes
            + roster_bytes;
        if total > MAX_PAGE_STRING_BYTES {
            return Err(invalid());
        }

        let (name, created, updated): (String, String, String) = tx.query_row(
            "SELECT name,created_at,updated_at FROM rooms WHERE id=?1",
            [room.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let participants = {
            let mut statement = tx.prepare(
                "SELECT id,kind,display_name FROM participants WHERE room_id=?1 ORDER BY position LIMIT 129",
            )?;
            let rows = statement.query_map([room.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            let mut participants = Vec::with_capacity(count as usize);
            for row in rows {
                let (id, kind, display_name) = row?;
                participants.push(RoomParticipant {
                    id,
                    kind: decode_participant_kind(&kind)?,
                    display_name,
                });
            }
            participants
        };

        let after = match after_seq {
            None => Some(-1_i64),
            Some(value) => i64::try_from(value).ok(),
        };
        let mut selected = Vec::new();
        let mut has_more = false;
        if let Some(after) = after {
            let mut statement = tx.prepare(
                "SELECT seq, COALESCE(octet_length(author_id),0)+COALESCE(octet_length(author_kind),0)+\
                    COALESCE(octet_length(kind),0)+COALESCE(octet_length(body),0)+\
                    COALESCE(octet_length(created_at),0)+COALESCE(octet_length(federated),0)+\
                    COALESCE(octet_length(session_id),0)+COALESCE(octet_length(attachment_id),0) \
                 FROM messages WHERE room_id=?1 AND seq>?2 ORDER BY seq LIMIT 33",
            )?;
            let mut rows = statement.query(params![room.as_str(), after])?;
            while let Some(row) = rows.next()? {
                if selected.len() == MAX_PAGE_ROWS {
                    has_more = true;
                    break;
                }
                let seq: i64 = row.get(0)?;
                let bytes: i64 = row.get(1)?;
                if bytes < 0 || bytes > MAX_PAGE_STRING_BYTES {
                    return Err(invalid());
                }
                if total.checked_add(bytes).ok_or_else(invalid)? > MAX_PAGE_STRING_BYTES {
                    if selected.is_empty() {
                        return Err(invalid());
                    }
                    has_more = true;
                    break;
                }
                total += bytes;
                selected.push(seq);
            }
        }
        let mut messages = Vec::with_capacity(selected.len());
        let mut statement = tx.prepare(&format!(
            "SELECT {MESSAGE_ROW_COLUMNS} FROM messages WHERE room_id=?1 AND seq=?2"
        ))?;
        for seq in selected {
            messages.push(
                statement
                    .query_row(params![room.as_str(), seq], RawMessageRow::read)?
                    .decode()?,
            );
        }
        drop(statement);
        let next_seq = if has_more {
            Some(messages.last().ok_or_else(invalid)?.seq)
        } else {
            None
        };
        let result = OrderingRoomPage {
            room: Room {
                id: room.clone(),
                name,
                participants,
                created_at: parse_ts(&created)?,
                updated_at: parse_ts(&updated)?,
                trigger_policy: None,
                workspace_root: None,
            },
            messages,
            has_more,
            next_seq,
        };
        tx.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (SqliteRoomStore, RoomKey, AuthorityEnrollment) {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let room = RoomKey::new("shared");
        store
            .create_in_workspace(
                room.clone(),
                "Shared",
                Some("/private/host/workspace".into()),
                None,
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
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let enrollment = store
            .authority_enroll([7; 32], "nodekey:alice", 7, "alice")
            .unwrap();
        (store, room, enrollment)
    }

    #[test]
    fn pages_are_contiguous_bounded_and_omit_private_room_metadata() {
        let (mut store, room, enrollment) = fixture();
        for n in 0..70 {
            store
                .append_message(
                    &room,
                    "alice",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    &format!("message {n}"),
                    Utc::now(),
                )
                .unwrap();
        }
        let expected = store.transcript(&room, None).unwrap();
        let mut cursor = None;
        let mut obtained = Vec::new();
        loop {
            let page = store
                .ordering_room_page_bound(&room, &enrollment, cursor)
                .unwrap();
            assert!(page.messages.len() <= MAX_PAGE_ROWS);
            assert_eq!(page.room.name, "Shared");
            assert_eq!(page.room.workspace_root, None);
            assert_eq!(page.room.trigger_policy, None);
            if page.has_more {
                assert_eq!(page.next_seq, page.messages.last().map(|m| m.seq));
                assert_ne!(page.next_seq, cursor);
            } else {
                assert_eq!(page.next_seq, None);
            }
            obtained.extend(page.messages);
            if !page.has_more {
                break;
            }
            cursor = page.next_seq;
        }
        assert_eq!(obtained, expected);
        let beyond = store
            .ordering_room_page_bound(&room, &enrollment, Some(u64::MAX))
            .unwrap();
        assert!(beyond.messages.is_empty());
        assert!(!beyond.has_more);
    }

    #[test]
    fn page_stops_at_byte_budget_and_rejects_one_oversized_row() {
        let (mut store, room, enrollment) = fixture();
        let body = "\u{1f30a}".repeat(25_000);
        for _ in 0..7 {
            store
                .append_message(
                    &room,
                    "alice",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    &body,
                    Utc::now(),
                )
                .unwrap();
        }
        let first = store
            .ordering_room_page_bound(&room, &enrollment, None)
            .unwrap();
        assert!(first.has_more);
        assert!(first.messages.len() < MAX_PAGE_ROWS);
        assert!(first.messages.iter().map(|m| m.body.len()).sum::<usize>() < 512 * 1024);
        let second = store
            .ordering_room_page_bound(&room, &enrollment, first.next_seq)
            .unwrap();
        assert!(!second.has_more);
        assert_eq!(first.messages.len() + second.messages.len(), 8);

        let first_seq = first.messages[0].seq as i64;
        store
            .conn
            .execute(
                "UPDATE messages SET body=?1 WHERE room_id=?2 AND seq=?3",
                params![
                    "x".repeat(MAX_PAGE_STRING_BYTES as usize + 1),
                    room.as_str(),
                    first_seq
                ],
            )
            .unwrap();
        assert!(store
            .ordering_room_page_bound(&room, &enrollment, None)
            .is_err());
    }

    #[test]
    fn refuses_legacy_federated_history_and_persisted_quarantine() {
        let (mut store, room, enrollment) = fixture();
        assert!(store
            .ordering_room_page_bound(&room, &enrollment, None)
            .is_ok());
        // Simulate history written by a version predating the guard trigger.
        store
            .conn
            .execute_batch("DROP TRIGGER ordering_no_federated_message_update")
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE messages SET federated='{}' WHERE room_id=?1",
                [room.as_str()],
            )
            .unwrap();
        assert!(store
            .ordering_room_page_bound(&room, &enrollment, None)
            .is_err());
        store.migrate_room_replication().unwrap();
        store
            .conn
            .execute(
                "UPDATE messages SET federated=NULL WHERE room_id=?1",
                [room.as_str()],
            )
            .unwrap();
        assert!(store
            .ordering_room_page_bound(&room, &enrollment, None)
            .is_err());
    }

    #[test]
    fn refuses_excessive_roster_name_and_missing_authority() {
        let (mut store, room, enrollment) = fixture();
        store
            .conn
            .execute(
                "UPDATE rooms SET name=?1 WHERE id=?2",
                params!["x".repeat(MAX_ROOM_NAME_BYTES as usize + 1), room.as_str()],
            )
            .unwrap();
        assert!(store
            .ordering_room_page_bound(&room, &enrollment, None)
            .is_err());
        store
            .conn
            .execute(
                "UPDATE rooms SET name='Shared' WHERE id=?1",
                [room.as_str()],
            )
            .unwrap();
        for n in 0..128 {
            store.conn.execute("INSERT INTO participants(room_id,id,kind,display_name,position) VALUES(?1,?2,'human','Member',?3)", params![room.as_str(),format!("extra-{n}"),n + 2]).unwrap();
        }
        assert!(store
            .ordering_room_page_bound(&room, &enrollment, None)
            .is_err());
        store
            .conn
            .execute(
                "DELETE FROM participants WHERE room_id=?1 AND id LIKE 'extra-%'",
                [room.as_str()],
            )
            .unwrap();
        let mut foreign = enrollment.clone();
        foreign.user_id += 1;
        assert!(store
            .ordering_room_page_bound(&room, &foreign, None)
            .is_err());
        assert!(store.authority_begin_roster_revoke(&room, "alice").unwrap());
        assert!(store
            .ordering_room_page_bound(&room, &enrollment, None)
            .is_err());
    }

    #[test]
    fn other_connection_pending_revoke_serializes_before_page() {
        use std::sync::mpsc;
        use std::time::Duration;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let room = RoomKey::new("shared");
        let mut store = SqliteRoomStore::open(&path).unwrap();
        store
            .create(room.clone(), "Shared", None, Utc::now())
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
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let enrollment = store
            .authority_enroll([3; 32], "nodekey:alice", 3, "alice")
            .unwrap();
        let other = SqliteRoomStore::open(&path).unwrap();
        other.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        other
            .conn
            .execute(
                "INSERT INTO room_authority_pending_revocation(certificate_sha256) VALUES(?1)",
                [enrollment.certificate_sha256.as_slice()],
            )
            .unwrap();
        let (sender, receiver) = mpsc::channel();
        let task = std::thread::spawn(move || {
            sender
                .send(
                    store
                        .ordering_room_page_bound(&room, &enrollment, None)
                        .is_err(),
                )
                .unwrap();
        });
        assert!(receiver.recv_timeout(Duration::from_millis(50)).is_err());
        other.conn.execute_batch("COMMIT").unwrap();
        assert!(receiver.recv_timeout(Duration::from_secs(3)).unwrap());
        task.join().unwrap();
    }

    #[test]
    fn legacy_utf16_database_is_denied_before_byte_sized_page_read() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("utf16.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA encoding='UTF-16le'; CREATE TABLE encoding_marker(x)")
            .unwrap();
        let encoding: String = db
            .query_row("PRAGMA encoding", [], |row| row.get(0))
            .unwrap();
        assert!(encoding.to_ascii_lowercase().starts_with("utf-16"));
        drop(db);

        let room = RoomKey::new("shared");
        let mut store = SqliteRoomStore::open(&path).unwrap();
        store
            .create(room.clone(), "Shared", None, Utc::now())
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
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let enrollment = store
            .authority_enroll([4; 32], "nodekey:alice", 4, "alice")
            .unwrap();
        assert!(store
            .ordering_room_page_bound(&room, &enrollment, None)
            .is_err());
    }
}

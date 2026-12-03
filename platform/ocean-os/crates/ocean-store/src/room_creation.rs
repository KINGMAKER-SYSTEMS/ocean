//! Atomic creation of a local room and its initial authenticated human.
use super::*;

impl SqliteRoomStore {
    /// Check a human author's current roster membership in the same write
    /// transaction that validates the thread and appends the message. A
    /// concurrent roster change on another connection cannot pass between them.
    pub fn append_authenticated_human_message(
        &mut self,
        key: &RoomKey,
        author: &str,
        body: &str,
        now: DateTime<Utc>,
        parent: Option<u64>,
    ) -> std::result::Result<Option<RoomMessage>, ThreadAppendError> {
        self.append_human_message_checked(key, author, body, now, parent, None)
    }

    /// Bind the certificate enrollment and generation to the same SQLite
    /// transaction that verifies the human roster and appends the message.
    /// A revoked or re-enrolled certificate does not authorize an old request.
    pub fn append_certificate_human_message(
        &mut self,
        key: &RoomKey,
        author: &str,
        body: &str,
        now: DateTime<Utc>,
        parent: Option<u64>,
        enrollment: &AuthorityEnrollment,
    ) -> std::result::Result<Option<RoomMessage>, ThreadAppendError> {
        self.append_human_message_checked(key, author, body, now, parent, Some(enrollment))
    }

    fn append_human_message_checked(
        &mut self,
        key: &RoomKey,
        author: &str,
        body: &str,
        now: DateTime<Utc>,
        parent: Option<u64>,
        enrollment: Option<&AuthorityEnrollment>,
    ) -> std::result::Result<Option<RoomMessage>, ThreadAppendError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = enrollment {
            if expected.member_id != author
                || room_authority::lookup_on(&tx, &expected.certificate_sha256)?.as_ref()
                    != Some(expected)
            {
                return Ok(None);
            }
            if !room_authority::room_member_on(&tx, key, author)? {
                return Ok(None);
            }
        }
        if !Self::room_is_open_on(&tx, key)? {
            return Err(RoomStoreError::UnknownRoom(key.clone()).into());
        }
        let kind: Option<String> = tx
            .query_row(
                "SELECT kind FROM participants WHERE room_id=?1 AND id=?2",
                params![key.as_str(), author],
                |row| row.get(0),
            )
            .optional()?;
        if kind.as_deref() != Some("human") {
            return Ok(None);
        }
        if let Some(seq) = parent {
            Self::validate_thread_parent_on(&tx, key, seq)?;
        }
        let message = Self::insert_message_on(
            &tx,
            key,
            MessageDraft {
                author_id: author,
                author_kind: RoomParticipantKind::Human,
                kind: RoomMessageKind::Message,
                body,
                thread_parent_seq: parent,
                session_id: None,
                attachment_id: None,
            },
            now,
        )?;
        Self::touch_on(&tx, key, now)?;
        tx.commit()?;
        Ok(Some(message))
    }

    pub fn create_with_human(
        &mut self,
        key: RoomKey,
        name: &str,
        workspace_root: Option<String>,
        trigger_policy: Option<RoomTriggerPolicy>,
        creator: RoomParticipant,
        now: DateTime<Utc>,
    ) -> Result<RoomRecord> {
        if key.as_str().trim().is_empty() {
            return Err(RoomStoreError::BadKey(key.0));
        }
        if creator.kind != RoomParticipantKind::Human
            || creator.id.trim().is_empty()
            || creator.id.trim() != creator.id
            || creator.display_name.trim().is_empty()
        {
            return Err(RoomStoreError::Encode("invalid creator".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM rooms WHERE id=?1",
                params![key.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Err(RoomStoreError::AlreadyExists(key));
        }
        tx.execute("INSERT INTO rooms (id,name,trigger_policy,workspace_root,created_at,updated_at,closed_at) VALUES (?1,?2,?3,?4,?5,?5,NULL)", params![key.as_str(),name,encode_policy(trigger_policy.as_ref())?,workspace_root,fmt_ts(now)])?;
        tx.execute("INSERT INTO participants (room_id,id,kind,display_name,position) VALUES (?1,?2,?3,?4,0)", params![key.as_str(),creator.id,encode_participant_kind(creator.kind),creator.display_name])?;
        Self::insert_message_on(
            &tx,
            &key,
            MessageDraft::marker(
                &creator.id,
                creator.kind,
                RoomMessageKind::ParticipantJoined,
                &format!("{} joined", marker_prose(&creator.display_name)),
            ),
            now,
        )?;
        tx.commit()?;
        Ok(self.load_record(&key, false)?.expect("created room"))
    }
    /// Admit a human only if the requesting human is still on the roster at
    /// the exact commit boundary, including across multiple SQLite connections.
    pub fn admit_enrolled_human(
        &mut self,
        key: &RoomKey,
        actor: &str,
        participant: RoomParticipant,
        now: DateTime<Utc>,
    ) -> Result<(RoomRecord, RoomMessage)> {
        self.admit_enrolled_human_inner(key, actor, participant, now, None)
    }

    /// Admit only while the connection's exact actor enrollment, its current
    /// roster membership and the target's non-revoked enrollment are live.
    pub fn admit_enrolled_human_bound(
        &mut self,
        key: &RoomKey,
        participant: RoomParticipant,
        now: DateTime<Utc>,
        enrollment: &AuthorityEnrollment,
    ) -> Result<(RoomRecord, RoomMessage)> {
        self.admit_enrolled_human_inner(
            key,
            &enrollment.member_id,
            participant,
            now,
            Some(enrollment),
        )
    }

    fn admit_enrolled_human_inner(
        &mut self,
        key: &RoomKey,
        actor: &str,
        participant: RoomParticipant,
        now: DateTime<Utc>,
        enrollment: Option<&AuthorityEnrollment>,
    ) -> Result<(RoomRecord, RoomMessage)> {
        if participant.kind != RoomParticipantKind::Human
            || participant.id.trim().is_empty()
            || participant.id.trim() != participant.id
            || participant.display_name.trim().is_empty()
        {
            return Err(RoomStoreError::Encode("invalid participant".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        room_authority::require_roster_add_on(&tx, key, &participant.id)?;
        if let Some(expected) = enrollment {
            room_authority::require_current_on(
                &tx,
                expected,
                &expected.node_key,
                expected.user_id,
                actor,
            )?;
            room_authority::require_room_member_on(&tx, key, actor)?;
            let target: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_authority_enrollments e WHERE e.member_id=?1 AND NOT EXISTS(SELECT 1 FROM room_authority_pending_revocation x WHERE x.certificate_sha256=e.certificate_sha256))", params![participant.id], |r| r.get(0))?;
            let revoking: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_roster_pending_revocation WHERE room_id=?1 AND member_id=?2)", params![key.as_str(), participant.id], |r| r.get(0))?;
            if !target || revoking {
                return Err(RoomStoreError::Encode(
                    "target enrollment missing or revocation pending".into(),
                ));
            }
        }
        if !Self::room_is_open_on(&tx, key)? {
            return Err(RoomStoreError::UnknownRoom(key.clone()));
        }
        let authorized: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM participants WHERE room_id=?1 AND id=?2 AND kind='human')",
            params![key.as_str(), actor],
            |r| r.get(0),
        )?;
        if !authorized {
            return Err(RoomStoreError::Encode("not a room member".into()));
        }
        Self::guard_retired_participant_on(&tx, key, &participant)?;
        Self::guard_participant_kind_on(&tx, key, &participant)?;
        tx.execute(
            "DELETE FROM participants WHERE room_id=?1 AND id=?2",
            params![key.as_str(), participant.id],
        )?;
        let position: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position)+1,0) FROM participants WHERE room_id=?1",
            params![key.as_str()],
            |r| r.get(0),
        )?;
        tx.execute("INSERT INTO participants (room_id,id,kind,display_name,position) VALUES (?1,?2,'human',?3,?4)", params![key.as_str(),participant.id,participant.display_name,position])?;
        let message = Self::insert_message_on(
            &tx,
            key,
            MessageDraft::marker(
                &participant.id,
                participant.kind,
                RoomMessageKind::ParticipantJoined,
                &format!("{} joined", marker_prose(&participant.display_name)),
            ),
            now,
        )?;
        Self::touch_on(&tx, key, now)?;
        tx.commit()?;
        Ok((self.load_record(key, false)?.expect("room exists"), message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn certificate_message_rechecks_enrollment_generation_on_another_connection() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rooms.db");
        let mut writer = SqliteRoomStore::open(&path).unwrap();
        let mut operator = SqliteRoomStore::open(&path).unwrap();
        let key = RoomKey::new("shared");
        writer
            .create_with_human(
                key.clone(),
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
        let pin = [7; 32];
        let original = operator
            .authority_enroll(pin, "nodekey:one", 1, "alice")
            .unwrap();
        assert!(writer
            .append_certificate_human_message(&key, "alice", "first", Utc::now(), None, &original)
            .unwrap()
            .is_some());
        operator.authority_revoke(&pin).unwrap();
        assert!(writer
            .append_certificate_human_message(&key, "alice", "revoked", Utc::now(), None, &original)
            .unwrap()
            .is_none());
        assert!(operator
            .authority_enroll(pin, "nodekey:one", 1, "alice")
            .is_err());
        let replacement = operator
            .authority_enroll([8; 32], "nodekey:one", 1, "alice")
            .unwrap();
        assert!(writer
            .append_certificate_human_message(&key, "alice", "stale", Utc::now(), None, &original)
            .unwrap()
            .is_none());
        assert!(writer
            .append_certificate_human_message(&key, "bob", "forged", Utc::now(), None, &replacement)
            .unwrap()
            .is_none());
        assert!(writer
            .append_certificate_human_message(
                &key,
                "alice",
                "readmitted",
                Utc::now(),
                None,
                &replacement
            )
            .unwrap()
            .is_some());
        assert!(!writer
            .transcript(&key, None)
            .unwrap()
            .iter()
            .any(|m| ["revoked", "stale", "forged"].contains(&m.body.as_str())));
    }

    #[test]
    fn authenticated_message_rechecks_roster_on_a_second_connection() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rooms.db");
        let mut first = SqliteRoomStore::open(&path).unwrap();
        let mut second = SqliteRoomStore::open(&path).unwrap();
        let key = RoomKey::new("shared");
        let participant = RoomParticipant {
            id: "alice".into(),
            display_name: "Alice".into(),
            kind: RoomParticipantKind::Human,
        };
        first
            .create_with_human(key.clone(), "Shared", None, None, participant, Utc::now())
            .unwrap();
        assert!(first
            .append_authenticated_human_message(&key, "alice", "first", Utc::now(), None)
            .unwrap()
            .is_some());
        second
            .remove_participant(&key, "alice", Utc::now())
            .unwrap();
        assert!(first
            .append_authenticated_human_message(&key, "alice", "after removal", Utc::now(), None)
            .unwrap()
            .is_none());
        assert!(!first
            .transcript(&key, None)
            .unwrap()
            .iter()
            .any(|m| m.body == "after removal"));
    }
    #[test]
    fn room_and_creator_are_created_together() {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let key = RoomKey::new("one");
        let creator = RoomParticipant {
            id: "alice".into(),
            display_name: "Alice".into(),
            kind: RoomParticipantKind::Human,
        };
        let room = store
            .create_with_human(key.clone(), "One", None, None, creator.clone(), Utc::now())
            .unwrap();
        assert_eq!(room.room.participants, vec![creator.clone()]);
        assert_eq!(room.transcript.len(), 1);
        assert!(store
            .create_with_human(key.clone(), "Different", None, None, creator, Utc::now())
            .is_err());
        assert_eq!(store.get(&key).unwrap().unwrap().room.name, "One");
    }
}

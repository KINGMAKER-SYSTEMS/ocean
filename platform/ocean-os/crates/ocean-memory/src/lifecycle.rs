//! Local fact lifecycle over the same scoped rows and cursors as legacy memory.

use super::*;
use ocean_context::Anchor;
use serde_json::json;
use uuid::Uuid;

pub const MAX_FACT_CHARS: usize = 4_000;
pub const MAX_FACT_ID_BYTES: usize = 256;

/// A bounded tool-facing projection. Audit metadata stays in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedFact {
    pub id: MemoryId,
    pub revision: u64,
    pub kind: MemoryKind,
    pub seq: u64,
    pub text: String,
    pub truncated: bool,
}

/// Where a note comes from. Ocean fills this in, never the model.
#[derive(Debug, Clone, Default)]
pub struct NoteSource {
    pub session: Uuid,
    pub client: Option<String>,
    pub commit: Option<String>,
    /// The files that the text names, from the root of the working copy.
    pub files: Vec<String>,
    /// See [`NoteReach::for_local_chat`](crate::NoteReach::for_local_chat). The reach
    /// with which a note is saved decides this.
    pub local_only: bool,
}

impl From<Uuid> for NoteSource {
    fn from(session: Uuid) -> Self {
        Self {
            session,
            ..Self::default()
        }
    }
}

impl NoteSource {
    /// What a row holds of the note and of its source.
    fn row(&self, text: &str) -> (serde_json::Value, Provenance) {
        let mut body = json!({ "text": text });
        if let Some(client) = &self.client {
            body["client"] = json!(client);
        }
        if self.local_only {
            body["local_only"] = json!(true);
        }
        let anchors = self.files.iter().map(|file| Anchor {
            file: Some(file.clone()),
            symbol: None,
            lines: Vec::new(),
            sig_hash: None,
        });
        let provenance = Provenance {
            anchors: anchors.collect(),
            tickets: Vec::new(),
            commit_sha: self.commit.clone().unwrap_or_default(),
        };
        (body, provenance)
    }

    /// A new note, whose history begins with `event`.
    pub(crate) fn note(
        &self,
        owner: PrincipalId,
        text: &str,
        kind: MemoryKind,
        event: &str,
        now: i64,
    ) -> Memory {
        let (body, provenance) = self.row(text);
        Memory {
            id: MemoryId::new(),
            scope: MemoryScope::Operator,
            owner,
            kind,
            body,
            provenance,
            trust: ClaimStatus::Asserted,
            seq: 0,
            written_at: now,
            updated_at: now,
            history: vec![ClaimEvent {
                at: now,
                event: event.into(),
                by_session: self.session.to_string(),
            }],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum MemoryEdit<'a> {
    Update(&'a str),
    Invalidate,
    Forget,
}

impl MemoryEdit<'_> {
    pub fn operation(&self) -> &'static str {
        match self {
            Self::Update(_) => "update",
            Self::Invalidate => "invalidate",
            Self::Forget => "forget",
        }
    }
}

impl ScopedMemoryStore<'_> {
    /// Retain text as one more note, whatever others there are.
    pub fn retain_fact(
        &mut self,
        text: &str,
        kind: MemoryKind,
        source: impl Into<NoteSource>,
        now: i64,
    ) -> Result<RetainedFact> {
        self.partition()?;
        let text = validate_text(text)?;
        let note = source
            .into()
            .note(self.owner.clone(), text, kind, "retain", now);
        let stored = self.put(note)?;
        Ok(RetainedFact {
            id: stored.id,
            revision: 1,
            kind: stored.kind,
            seq: stored.seq,
            text: text.into(),
            truncated: false,
        })
    }

    /// Compare and edit under one SQLite write transaction. Keep the insertion
    /// sequence (including on tombstones) so existing cursors remain valid.
    pub fn edit_fact(
        &mut self,
        id: &MemoryId,
        expected_revision: u64,
        edit: MemoryEdit<'_>,
        source: impl Into<NoteSource>,
        now: i64,
    ) -> Result<u64> {
        let partition = self.partition()?.to_owned();
        if id.0.trim().is_empty() || id.0.len() > MAX_FACT_ID_BYTES || expected_revision == 0 {
            return Err(MemoryError::BadInput(
                "invalid memory id or revision".into(),
            ));
        }
        let operation = edit.operation();
        let source = source.into();
        let (body, provenance) = match edit {
            MemoryEdit::Update(text) => {
                let (body, provenance) = source.row(validate_text(text)?);
                (Some(body.to_string()), provenance)
            }
            MemoryEdit::Invalidate => (None, NoteSource::default().row("").1),
            MemoryEdit::Forget => (Some("{}".into()), NoteSource::default().row("").1),
        };
        let tx = self
            .store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (revision, deleted, previous_operation): (u64, bool, Option<String>) = tx
            .query_row(
                "SELECT COALESCE(c.revision, 1), m.deleted_at IS NOT NULL, c.operation
                 FROM memories m LEFT JOIN memory_changes c USING (partition, owner, id)
                 WHERE m.partition = ?1 AND m.owner = ?2 AND m.id = ?3
                       AND json_type(m.body, '$.text') = 'text'",
                params![partition, self.owner.0, id.0],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(MemoryError::NotFound)?;
        if deleted && previous_operation.as_deref() != Some("invalidate") {
            return Err(MemoryError::NotFound);
        }
        if revision != expected_revision {
            return Err(MemoryError::Conflict);
        }
        if deleted && !matches!(edit, MemoryEdit::Forget) {
            return Err(MemoryError::NotFound);
        }
        let next = revision + 1;
        tx.execute(
            "UPDATE memories
             SET body = COALESCE(?4, body),
                 provenance = CASE WHEN ?4 IS NULL THEN provenance ELSE ?5 END,
                 history = CASE WHEN ?6 = 'forget' THEN '[]' ELSE history END,
                 trust = CASE ?6 WHEN 'forget' THEN 'dead' WHEN 'invalidate' THEN 'stale'
                                 ELSE 'asserted' END,
                 updated_at = ?7,
                 deleted_at = CASE WHEN ?6 = 'update' THEN NULL ELSE ?7 END
             WHERE partition = ?1 AND owner = ?2 AND id = ?3",
            params![
                partition,
                self.owner.0,
                id.0,
                body,
                serde_json::to_string(&provenance)?,
                operation,
                now,
            ],
        )?;
        tx.execute(
            "INSERT INTO memory_changes (partition, owner, id, revision, operation, session_id, changed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (partition, owner, id) DO UPDATE SET
                 revision = excluded.revision, operation = excluded.operation,
                 session_id = excluded.session_id, changed_at = excluded.changed_at",
            params![partition, self.owner.0, id.0, next, operation, source.session.to_string(), now],
        )?;
        tx.commit()?;
        Ok(next)
    }
}

pub(crate) fn validate_text(text: &str) -> Result<&str> {
    let text = text.trim();
    if text.is_empty() || text.contains('\0') || text.chars().count() > MAX_FACT_CHARS {
        return Err(MemoryError::BadInput(format!(
            "memory holds durable facts of 1–{MAX_FACT_CHARS} characters"
        )));
    }
    let lower = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    // Freeform prose cannot prove the absence of an arbitrary unlabeled secret.
    // Reject common credential forms and labeled values without echoing the input.
    let is_label = |field: &str| {
        let field =
            field.trim_end_matches(|c: char| matches!(c, '"' | '\'' | '`') || c.is_whitespace());
        [
            "api_key",
            "apikey",
            "api key",
            "password",
            "passwd",
            "token",
            "secret",
            "authorization",
        ]
        .iter()
        .any(|label| {
            field
                .strip_suffix(label)
                .is_some_and(|prefix| !prefix.ends_with(|c: char| c.is_ascii_alphanumeric()))
        })
    };
    let labeled_assignment = lower.char_indices().any(|(i, c)| {
        matches!(c, '=' | ':') && is_label(&lower[..i]) && !lower[i + 1..].trim().is_empty()
    });
    let labeled_value = lower.match_indices(" is ").any(|(i, separator)| {
        let value = lower[i + separator.len()..].trim();
        is_label(&lower[..i])
            && (value.starts_with(['"', '\'', '`']) || value.split_whitespace().count() == 1)
    });
    let credential_token = text
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'))
        .any(ocean_core::speech::looks_like_secret_token);
    let url_credentials = lower.split("://").skip(1).any(|tail| {
        let authority = tail
            .split(|c: char| c == '/' || c.is_whitespace())
            .next()
            .unwrap_or("");
        authority
            .split_once('@')
            .is_some_and(|(userinfo, _)| userinfo.contains(':'))
    });
    if labeled_assignment
        || labeled_value
        || credential_token
        || url_credentials
        || lower.contains("bearer ")
        || (lower.contains("-----begin ") && lower.contains("private key-----"))
    {
        return Err(MemoryError::Credential);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    impl ScopedMemoryStore<'_> {
        fn recall_facts(&mut self, words: &str, limit: usize) -> Result<Vec<RetainedFact>> {
            let words: Vec<_> = words.split(' ').map(str::to_owned).collect();
            let query = NoteQuery {
                words: if words == [""] { &[] } else { &words },
                limit,
                ..NoteQuery::default()
            };
            let reach = NoteReach::from(self.scope.clone());
            let found = self.store.find_notes(&reach, &query, 10)?;
            let found = self.store.take_notes(&found, &Default::default(), 10)?;
            Ok(found.into_iter().map(|note| note.fact).collect())
        }
    }

    #[test]
    fn memory_edit_operation_names_are_stable_and_distinct() {
        let update = MemoryEdit::Update("x").operation();
        let invalidate = MemoryEdit::Invalidate.operation();
        let forget = MemoryEdit::Forget.operation();

        assert_eq!(update, "update");
        assert_eq!(invalidate, "invalidate");
        assert_eq!(forget, "forget");
        assert_ne!(update, invalidate);
        assert_ne!(update, forget);
        assert_ne!(invalidate, forget);
    }

    #[test]
    fn validate_text_enforces_character_boundaries_and_trims() {
        assert!(matches!(
            validate_text(" \t\n "),
            Err(MemoryError::BadInput(_))
        ));
        assert!(matches!(
            validate_text("durable\0fact"),
            Err(MemoryError::BadInput(_))
        ));

        let maximum = "é".repeat(MAX_FACT_CHARS);
        assert_eq!(validate_text(&maximum).unwrap(), maximum);

        let too_long = "🌊".repeat(MAX_FACT_CHARS + 1);
        assert!(matches!(
            validate_text(&too_long),
            Err(MemoryError::BadInput(_))
        ));
        assert_eq!(validate_text("  durable fact  ").unwrap(), "durable fact");
    }

    #[test]
    fn validate_text_rejects_labeled_secret_without_echoing_it() {
        let secret = "abc123";
        let error = validate_text(&format!("api_key = {secret}"))
            .expect_err("a labeled secret must be rejected")
            .to_string();
        assert!(!error.contains(secret));
    }

    #[test]
    fn retain_fact_stores_trimmed_text() {
        let mut store = SqliteMemoryStore::open_in_memory().unwrap();
        let owner = PrincipalId::new("operator");
        let mut scoped = store.scoped(&SessionMemoryScope::Operator, &owner).unwrap();
        let retained = scoped
            .retain_fact("  durable fact  ", MemoryKind::Fact, Uuid::new_v4(), 10)
            .unwrap();

        assert_eq!(retained.text, "durable fact");
    }

    #[test]
    fn scoped_lifecycle_survives_reopen_and_keeps_cursors() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("memory.sqlite");
        let owner = PrincipalId::new("operator");
        let session = Uuid::new_v4();
        let mut first = SqliteMemoryStore::open(&path).unwrap();
        let older = first
            .scoped(&SessionMemoryScope::Operator, &owner)
            .unwrap()
            .retain_fact("old fact", MemoryKind::Fact, session, 10)
            .unwrap();
        let newer = first
            .scoped(&SessionMemoryScope::Operator, &owner)
            .unwrap()
            .retain_fact("newer fact", MemoryKind::Fact, session, 10)
            .unwrap();
        let page = first.list_page(&owner, None, Some(1)).unwrap();
        assert!(page.has_more);
        assert_eq!(page.next_seq, Some(newer.seq));

        let mut second = SqliteMemoryStore::open(&path).unwrap();
        let mut writer = second
            .scoped(&SessionMemoryScope::Operator, &owner)
            .unwrap();
        assert_eq!(
            writer
                .edit_fact(&older.id, 1, MemoryEdit::Update("replacement"), session, 10)
                .unwrap(),
            2
        );
        let mut stale = first.scoped(&SessionMemoryScope::Operator, &owner).unwrap();
        assert!(matches!(
            stale.edit_fact(&older.id, 1, MemoryEdit::Update("losing edit"), session, 10),
            Err(MemoryError::Conflict)
        ));
        let next = first.list_page(&owner, page.next_seq, Some(1)).unwrap();
        assert_eq!(next.memories[0].seq, older.seq);
        assert_eq!(next.memories[0].body["text"], "replacement");
        assert_eq!(next.memories[0].history[0].by_session, session.to_string());
        assert!(writer.recall_facts("old", 1).unwrap().is_empty());
        // Filter before limiting, so the older match is still visible.
        assert_eq!(
            writer.recall_facts("REPLACEMENT", 1).unwrap()[0].revision,
            2
        );
        let invalidated = writer
            .edit_fact(&older.id, 2, MemoryEdit::Invalidate, session, 11)
            .unwrap();
        writer
            .edit_fact(&newer.id, 1, MemoryEdit::Forget, session, 11)
            .unwrap();
        drop((first, second));

        let mut reopened = SqliteMemoryStore::open(path).unwrap();
        assert!(reopened
            .list_page(&owner, None, None)
            .unwrap()
            .memories
            .is_empty());
        let mut scoped = reopened
            .scoped(&SessionMemoryScope::Operator, &owner)
            .unwrap();
        assert!(scoped.recall_facts("", 25).unwrap().is_empty());
        assert_eq!(
            scoped
                .edit_fact(&older.id, invalidated, MemoryEdit::Forget, session, 12)
                .unwrap(),
            4
        );
        let scrubbed: i64 = reopened.conn.query_row(
            "SELECT count(*) FROM memories WHERE body = '{}' AND history = '[]' AND trust = 'dead'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(scrubbed, 2);
        let audit: (i64, String, String, i64) = reopened.conn.query_row(
            "SELECT revision, operation, session_id, changed_at FROM memory_changes WHERE id = ?1",
            [&older.id.0],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).unwrap();
        assert_eq!(audit, (4, "forget".into(), session.to_string(), 12));
        let count: i64 = reopened
            .conn
            .query_row("SELECT count(*) FROM memory_changes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn scoped_lifecycle_rejects_all_cross_partition_and_owner_edits() {
        struct Admission;
        impl RoomMemoryAdmission for Admission {
            fn admitted_room_key(&self) -> &str {
                "room"
            }
        }
        let mut store = SqliteMemoryStore::open_in_memory().unwrap();
        let owner = PrincipalId::new("operator");
        let session = Uuid::new_v4();
        let project = SessionMemoryScope::for_project(Uuid::new_v4());
        let room = store.trusted_room_scope(&Admission).unwrap();
        let scopes = [
            (SessionMemoryScope::Operator, owner.clone()),
            (
                SessionMemoryScope::Operator,
                PrincipalId::new("another operator"),
            ),
            (project, owner.clone()),
            (
                SessionMemoryScope::for_project(Uuid::new_v4()),
                owner.clone(),
            ),
            (room, room_memory_owner()),
        ];
        for (scope, owner) in &scopes {
            let fact = store
                .scoped(scope, owner)
                .unwrap()
                .retain_fact("scoped fact", MemoryKind::Fact, session, 10)
                .unwrap();
            for (other_scope, other_owner) in &scopes {
                if (scope, owner) == (other_scope, other_owner) {
                    continue;
                }
                let mut other = store.scoped(other_scope, other_owner).unwrap();
                for edit in [
                    MemoryEdit::Update("intrusion"),
                    MemoryEdit::Invalidate,
                    MemoryEdit::Forget,
                ] {
                    assert!(matches!(
                        other.edit_fact(&fact.id, 1, edit, session, 11),
                        Err(MemoryError::NotFound)
                    ));
                }
            }
            let mut scoped = store.scoped(scope, owner).unwrap();
            assert_eq!(
                scoped.get(&fact.id).unwrap().unwrap().body["text"],
                "scoped fact"
            );
            assert_eq!(
                scoped
                    .edit_fact(&fact.id, 1, MemoryEdit::Forget, session, 12)
                    .unwrap(),
                2
            );
        }
    }

    #[test]
    fn scoped_lifecycle_rejects_credentials_on_both_write_paths() {
        let mut store = SqliteMemoryStore::open_in_memory().unwrap();
        let owner = PrincipalId::new("operator");
        let session = Uuid::new_v4();
        let mut scoped = store.scoped(&SessionMemoryScope::Operator, &owner).unwrap();
        let fact = scoped
            .retain_fact("Use the credential manager.", MemoryKind::Fact, session, 10)
            .unwrap();
        for text in [
            "Authorization: Bearer fake-fixture-token",
            "Bearer\tfake-fixture-token",
            "OPENAI_API_KEY = 'synthetic fixture'",
            "password is fixture-password",
            "postgres://operator:fixture@example.invalid/db",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "The raw fixture is ghp_0123456789abcdef",
            "The synthetic AWS fixture is AKIAABCDEFGHIJKLMNOP.",
            "The synthetic JWT fixture is eyJfixture.payload.signature.",
        ] {
            assert!(matches!(
                scoped.retain_fact(text, MemoryKind::Fact, session, 11),
                Err(MemoryError::Credential)
            ));
            assert!(matches!(
                scoped.edit_fact(&fact.id, 1, MemoryEdit::Update(text), session, 11),
                Err(MemoryError::Credential)
            ));
        }
        let facts = scoped.recall_facts("", 25).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].revision, 1);
        assert_eq!(facts[0].text, "Use the credential manager.");
        assert!(validate_text("AsiaPacificRegion uses the credential manager.").is_ok());
    }

    #[test]
    fn scoped_lifecycle_bounds_legacy_previews_and_preserves_typed_rows() {
        let mut store = SqliteMemoryStore::open_in_memory().unwrap();
        let mut legacy = super::super::tests::sample_memory("operator", "older typed record");
        let owner = legacy.owner.clone();
        let typed_id = store.put(legacy.clone()).unwrap().id;
        legacy.id = MemoryId::new();
        legacy.body = json!({"text": "é".repeat(MAX_FACT_CHARS + 1)});
        let text_id = store.put(legacy).unwrap().id;
        let mut scoped = store.scoped(&SessionMemoryScope::Operator, &owner).unwrap();
        let facts = scoped.recall_facts("", 25).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].id, text_id);
        assert_eq!(facts[0].text.chars().count(), MAX_FACT_CHARS);
        assert!(facts[0].truncated);
        assert!(matches!(
            scoped.edit_fact(&typed_id, 1, MemoryEdit::Forget, Uuid::nil(), 1),
            Err(MemoryError::NotFound)
        ));
        assert!(scoped.get(&typed_id).unwrap().is_some());
    }
}

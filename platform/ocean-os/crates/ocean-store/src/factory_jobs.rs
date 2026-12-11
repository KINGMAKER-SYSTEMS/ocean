//! Durable factory queue and attempts. The ordering node owns these rows.
use super::{
    room_authority, AuthorityEnrollment, DateTime, MessageDraft, RawMessageRow, Result, RoomKey,
    RoomMessage, RoomMessageKind, RoomParticipantKind, RoomStoreError, SqliteRoomStore, Utc,
    MESSAGE_ROW_COLUMNS,
};
use ocean_board::{CardEnvelope, CardOp};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

/// Maximum UTF-8 byte length of a worker summary stored with a job/attempt.
/// Transports must also bound their response bodies before deserialization.
pub const MAX_FACTORY_RESULT_BYTES: usize = 16 * 1024;

pub(crate) const FACTORY_JOBS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS factory_jobs (
 id TEXT PRIMARY KEY, room_id TEXT NOT NULL, message_seq INTEGER NOT NULL,
 requested_by TEXT NOT NULL, prompt TEXT NOT NULL, repo TEXT NOT NULL,
 harness TEXT NOT NULL, state TEXT NOT NULL, assigned_node TEXT, result TEXT,
 pr INTEGER, expected_head TEXT, expected_base TEXT,
 UNIQUE(room_id, message_seq),
 FOREIGN KEY(room_id, message_seq) REFERENCES messages(room_id, seq) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS factory_attempts (
 id INTEGER PRIMARY KEY AUTOINCREMENT, job_id TEXT NOT NULL REFERENCES factory_jobs(id) ON DELETE CASCADE,
 node TEXT NOT NULL, state TEXT NOT NULL, result TEXT
);
CREATE INDEX IF NOT EXISTS factory_jobs_state ON factory_jobs(state);
"#;

/// The compare-and-swap merge lease a finished git job must still satisfy.
/// `expected_base` is the base commit the gate observed when the worker
/// finished; the push succeeds only while the remote base is still that object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactoryMergeLease {
    pub pr: u64,
    pub expected_head: String,
    pub expected_base: String,
}

fn valid_oid(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewFactoryJob {
    pub id: String,
    pub room_id: String,
    pub message_seq: i64,
    pub repo: String,
    pub harness: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactoryJob {
    pub id: String,
    pub room_id: String,
    pub message_seq: i64,
    pub requested_by: String,
    pub prompt: String,
    pub repo: String,
    pub harness: String,
    pub state: String,
    pub assigned_node: Option<String>,
    pub result: Option<String>,
    /// Present only while a finished git job owes a merge through the gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<FactoryMergeLease>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactoryAttempt {
    pub id: i64,
    pub job_id: String,
    pub node: String,
    pub state: String,
    pub result: Option<String>,
}
fn read_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<FactoryJob> {
    let merge = match (r.get::<_, Option<i64>>(10)?, r.get(11)?, r.get(12)?) {
        (Some(pr), Some(head), Some(base)) => Some(FactoryMergeLease {
            pr: u64::try_from(pr).map_err(|_| {
                rusqlite::Error::InvalidColumnType(10, "pr".into(), rusqlite::types::Type::Integer)
            })?,
            expected_head: head,
            expected_base: base,
        }),
        _ => None,
    };
    Ok(FactoryJob {
        id: r.get(0)?,
        room_id: r.get(1)?,
        message_seq: r.get(2)?,
        requested_by: r.get(3)?,
        prompt: r.get(4)?,
        repo: r.get(5)?,
        harness: r.get(6)?,
        state: r.get(7)?,
        assigned_node: r.get(8)?,
        result: r.get(9)?,
        merge,
    })
}
const SELECT_JOB: &str = "SELECT id,room_id,message_seq,requested_by,prompt,repo,harness,state,assigned_node,result,pr,expected_head,expected_base FROM factory_jobs";

/// Additive columns for stores created before the merge lease existed. A partial
/// lease is never valid, so the gate reads all three columns together.
pub(crate) fn migrate_factory_jobs(conn: &rusqlite::Connection) -> Result<()> {
    let columns: std::collections::BTreeSet<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(factory_jobs)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    for (name, decl) in [
        ("pr", "INTEGER"),
        ("expected_head", "TEXT"),
        ("expected_base", "TEXT"),
    ] {
        if !columns.contains(name) {
            conn.execute(
                &format!("ALTER TABLE factory_jobs ADD COLUMN {name} {decl}"),
                [],
            )?;
        }
    }
    // Legacy tables gain the lease columns before an index can reference them.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS factory_jobs_merge_pending ON factory_jobs(state, pr);",
    )?;
    Ok(())
}

// Board events are committed with the job transition, so replicas can project
// the same ordered transcript without trusting a separate mutable job table.
fn append_board_event(
    tx: &rusqlite::Transaction<'_>,
    room: &RoomKey,
    job_id: &str,
    op: CardOp,
    now: DateTime<Utc>,
) -> Result<()> {
    let body = CardEnvelope::new(format!("factory:{job_id}"), op)
        .encode()
        .map_err(|e| RoomStoreError::Encode(e.to_string()))?;
    SqliteRoomStore::insert_message_on(
        tx,
        room,
        MessageDraft {
            author_id: "ocean-factory",
            author_kind: RoomParticipantKind::Bot,
            kind: RoomMessageKind::Message,
            body: &body,
            thread_parent_seq: None,
            session_id: None,
            attachment_id: None,
        },
        now,
    )?;
    Ok(())
}

fn board_title(prompt: &str) -> String {
    let title: String = prompt
        .trim()
        .chars()
        .take(ocean_board::MAX_TITLE_CHARS)
        .collect();
    if title.is_empty() {
        "Factory work".into()
    } else {
        title
    }
}

impl SqliteRoomStore {
    /// On the configured ordering node, append the human request and its job
    /// atomically. Caller authenticates the node/member binding and validates
    /// repository and harness against operator policy before entering the store.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_factory_message(
        &mut self,
        room: &RoomKey,
        source_node: &str,
        member: &str,
        user_id: u64,
        event_id: &str,
        body: &str,
        job_id: &str,
        repo: &str,
        harness: &str,
        now: DateTime<Utc>,
    ) -> Result<(RoomMessage, FactoryJob)> {
        self.submit_factory_message_inner(
            room,
            source_node,
            member,
            user_id,
            event_id,
            body,
            job_id,
            repo,
            harness,
            now,
            None,
        )
    }

    /// Atomically verify the connection enrollment and current factory rule
    /// before accepting new work. Exact accepted retries return their receipt.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_factory_message_bound(
        &mut self,
        room: &RoomKey,
        source_node: &str,
        member: &str,
        user_id: u64,
        event_id: &str,
        body: &str,
        job_id: &str,
        repo: &str,
        harness: &str,
        now: DateTime<Utc>,
        enrollment: &AuthorityEnrollment,
    ) -> Result<(RoomMessage, FactoryJob)> {
        self.submit_factory_message_inner(
            room,
            source_node,
            member,
            user_id,
            event_id,
            body,
            job_id,
            repo,
            harness,
            now,
            Some(enrollment),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_factory_message_inner(
        &mut self,
        room: &RoomKey,
        source_node: &str,
        member: &str,
        user_id: u64,
        event_id: &str,
        body: &str,
        job_id: &str,
        repo: &str,
        harness: &str,
        now: DateTime<Utc>,
        enrollment: Option<&AuthorityEnrollment>,
    ) -> Result<(RoomMessage, FactoryJob)> {
        if [source_node, member, event_id, job_id, repo, harness]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 512)
            || body.is_empty()
            || body.len() > 65536
        {
            return Err(RoomStoreError::Encode("invalid factory submission".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = enrollment {
            room_authority::require_current_on(&tx, expected, source_node, user_id, member)?;
            room_authority::require_room_member_on(&tx, room, member)?;
        }
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let role: Option<String> = tx
            .query_row(
                "SELECT local_role FROM room_replication WHERE room_id=?1",
                [room.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        if role.as_deref() != Some("ordering") {
            return Err(RoomStoreError::Encode("not room ordering node".into()));
        }
        let rejected: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM room_replication_rejections WHERE room_id=?1 AND event_id=?2 AND scope='ordering')",params![room.as_str(),event_id],|r|r.get(0))?;
        if rejected {
            return Err(RoomStoreError::Encode(
                "event was definitively rejected".into(),
            ));
        }
        let kind: Option<String> = tx
            .query_row(
                "SELECT kind FROM participants WHERE room_id=?1 AND id=?2",
                params![room.as_str(), member],
                |r| r.get(0),
            )
            .optional()?;
        if kind.as_deref() != Some("human") {
            return Err(RoomStoreError::Encode(
                "submission requires current human member".into(),
            ));
        }
        let prior: Option<(String,String,String,i64)> = tx.query_row("SELECT source_node,author_id,body,seq FROM room_replication_submissions WHERE room_id=?1 AND event_id=?2",params![room.as_str(),event_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        if enrollment.is_some()
            && prior.is_none()
            && !room_authority::factory_rule_on(&tx, room, repo, harness)?
        {
            return Err(RoomStoreError::Encode("factory policy denied".into()));
        }
        super::room_replication::check_replication_principal(
            &tx,
            room,
            event_id,
            "ordering",
            user_id,
            prior.is_none(),
        )?;
        if let Some((node, author, old_body, seq)) = prior {
            if node != source_node || author != member || old_body != body {
                return Err(RoomStoreError::Encode(
                    "conflicting factory submission replay".into(),
                ));
            }
            let original: Option<(String, Option<String>, Option<String>, Option<String>)> = tx.query_row(
                "SELECT kind,job_id,repo,harness FROM room_replication_submission_types WHERE room_id=?1 AND event_id=?2",
                params![room.as_str(),event_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
            if original
                .as_ref()
                .map(|(kind, id, r, h)| (kind.as_str(), id.as_deref(), r.as_deref(), h.as_deref()))
                != Some(("work", Some(job_id), Some(repo), Some(harness)))
            {
                return Err(RoomStoreError::Encode(
                    "factory submission type unavailable or conflict".into(),
                ));
            }
            let message = tx
                .query_row(
                    &format!(
                        "SELECT {MESSAGE_ROW_COLUMNS} FROM messages WHERE room_id=?1 AND seq=?2"
                    ),
                    params![room.as_str(), seq],
                    RawMessageRow::read,
                )?
                .decode()?;
            let job = tx
                .query_row(
                    &format!("{SELECT_JOB} WHERE room_id=?1 AND message_seq=?2"),
                    params![room.as_str(), seq],
                    read_job,
                )
                .optional()?
                .ok_or_else(|| RoomStoreError::Encode("submission has no factory job".into()))?;
            if message.author_id != member
                || message.author_kind != RoomParticipantKind::Human
                || message.kind != RoomMessageKind::Message
                || message.body != body
                || job.id != job_id
                || job.repo != repo
                || job.harness != harness
                || job.requested_by != member
                || job.prompt != body
            {
                return Err(RoomStoreError::Encode(
                    "conflicting factory submission replay".into(),
                ));
            }
            let original_json: Option<String> = tx.query_row(
                "SELECT job_json FROM room_replication_receipts WHERE room_id=?1 AND event_id=?2 AND scope='ordering' AND seq=?3",
                params![room.as_str(), event_id, seq], |r| r.get(0)).optional()?.flatten();
            let original: FactoryJob = serde_json::from_str(&original_json.ok_or_else(|| {
                RoomStoreError::Encode("original work receipt unavailable".into())
            })?)
            .map_err(|e| RoomStoreError::Encode(e.to_string()))?;
            if original.id != job.id
                || original.room_id != job.room_id
                || original.message_seq != job.message_seq
                || original.requested_by != job.requested_by
                || original.prompt != job.prompt
                || original.repo != job.repo
                || original.harness != job.harness
            {
                return Err(RoomStoreError::Encode(
                    "original work receipt mismatch".into(),
                ));
            }
            return Ok((message, original));
        }
        let message = Self::insert_message_on(
            &tx,
            room,
            MessageDraft {
                author_id: member,
                author_kind: RoomParticipantKind::Human,
                kind: RoomMessageKind::Message,
                body,
                thread_parent_seq: None,
                session_id: None,
                attachment_id: None,
            },
            now,
        )?;
        let seq = i64::try_from(message.seq)
            .map_err(|_| RoomStoreError::Encode("sequence overflow".into()))?;
        tx.execute("INSERT INTO room_replication_submissions(room_id,event_id,source_node,author_id,body,seq) VALUES(?1,?2,?3,?4,?5,?6)",params![room.as_str(),event_id,source_node,member,body,seq])?;
        tx.execute("INSERT INTO room_replication_submission_types(room_id,event_id,kind,job_id,repo,harness) VALUES(?1,?2,'work',?3,?4,?5)",params![room.as_str(),event_id,job_id,repo,harness])?;
        tx.execute("INSERT INTO factory_jobs(id,room_id,message_seq,requested_by,prompt,repo,harness,state) VALUES(?1,?2,?3,?4,?5,?6,?7,'queued')",params![job_id,room.as_str(),seq,member,body,repo,harness])?;
        append_board_event(
            &tx,
            room,
            job_id,
            CardOp::Create {
                title: board_title(body),
                column: "backlog".into(),
            },
            now,
        )?;
        let job = tx.query_row(&format!("{SELECT_JOB} WHERE id=?1"), [job_id], read_job)?;
        let receipt =
            serde_json::to_string(&job).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        tx.execute("INSERT INTO room_replication_receipts(room_id,event_id,scope,seq,job_json) VALUES(?1,?2,'ordering',?3,?4)", params![room.as_str(),event_id,seq,receipt])?;
        Self::touch_on(&tx, room, now)?;
        tx.commit()?;
        Ok((message, job))
    }

    /// Bind one job to a committed human message. A retry must match exactly.
    pub fn create_factory_job(&mut self, input: &NewFactoryJob) -> Result<FactoryJob> {
        if [&input.id, &input.room_id, &input.repo, &input.harness]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 2048)
            || input.message_seq < 0
        {
            return Err(RoomStoreError::Encode("invalid factory job".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let message: Option<(String,String)> = tx.query_row(
            "SELECT m.author_id,m.body FROM messages m JOIN rooms r ON r.id=m.room_id WHERE m.room_id=?1 AND m.seq=?2 AND m.author_kind='human' AND m.kind='message' AND r.closed_at IS NULL",
            params![input.room_id,input.message_seq], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        let (author, prompt) = message
            .ok_or_else(|| RoomStoreError::Encode("factory job requires a human message".into()))?;
        let existing = tx
            .query_row(
                &format!("{SELECT_JOB} WHERE room_id=?1 AND message_seq=?2"),
                params![input.room_id, input.message_seq],
                read_job,
            )
            .optional()?;
        if let Some(job) = existing {
            if job.id != input.id || job.repo != input.repo || job.harness != input.harness {
                return Err(RoomStoreError::Encode(
                    "conflicting factory job replay".into(),
                ));
            }
            return Ok(job);
        }
        tx.execute("INSERT INTO factory_jobs(id,room_id,message_seq,requested_by,prompt,repo,harness,state) VALUES(?1,?2,?3,?4,?5,?6,?7,'queued')",params![input.id,input.room_id,input.message_seq,author,prompt,input.repo,input.harness])?;
        let room = RoomKey::new(&input.room_id);
        let now = Utc::now();
        append_board_event(
            &tx,
            &room,
            &input.id,
            CardOp::Create {
                title: board_title(&prompt),
                column: "backlog".into(),
            },
            now,
        )?;
        Self::touch_on(&tx, &room, now)?;
        let job = tx.query_row(&format!("{SELECT_JOB} WHERE id=?1"), [&input.id], read_job)?;
        tx.commit()?;
        Ok(job)
    }
    pub fn factory_job(&self, id: &str) -> Result<Option<FactoryJob>> {
        Ok(self
            .conn
            .query_row(&format!("{SELECT_JOB} WHERE id=?1"), [id], read_job)
            .optional()?)
    }
    pub fn queued_factory_jobs(&self) -> Result<Vec<FactoryJob>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{SELECT_JOB} WHERE state='queued' ORDER BY rowid"))?;
        let rows = stmt
            .query_map([], read_job)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
    /// Atomically claim a queued job and record its attempt. Returns false on contention.
    pub fn claim_factory_job(&mut self, id: &str, node: &str) -> Result<bool> {
        if node.trim().is_empty() {
            return Err(RoomStoreError::Encode("empty factory node".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute("UPDATE factory_jobs SET state='running',assigned_node=?2 WHERE id=?1 AND state='queued' AND EXISTS (SELECT 1 FROM rooms WHERE rooms.id=factory_jobs.room_id AND rooms.closed_at IS NULL)",params![id,node])?;
        if changed == 1 {
            tx.execute(
                "INSERT INTO factory_attempts(job_id,node,state) VALUES(?1,?2,'running')",
                params![id, node],
            )?;
            let job = tx.query_row(&format!("{SELECT_JOB} WHERE id=?1"), [id], read_job)?;
            let room = RoomKey::new(&job.room_id);
            let now = Utc::now();
            append_board_event(
                &tx,
                &room,
                id,
                CardOp::Move {
                    column: "doing".into(),
                },
                now,
            )?;
            Self::touch_on(&tx, &room, now)?;
        }
        tx.commit()?;
        Ok(changed == 1)
    }
    /// Only the assigned node can settle. Unavailable returns the job to the queue.
    pub fn settle_factory_job(
        &mut self,
        id: &str,
        node: &str,
        outcome: &str,
        result: &str,
    ) -> Result<bool> {
        self.settle_factory_job_with_merge(id, node, outcome, result, None)
    }

    /// Settle a worker result. A finished git job carries its compare-and-swap
    /// lease into the `merge_pending` state instead of `done`; the job is done
    /// only after the gate pushes the exact tested head. Non-done outcomes and
    /// invalid leases are refused before any durable mutation.
    pub fn settle_factory_job_with_merge(
        &mut self,
        id: &str,
        node: &str,
        outcome: &str,
        result: &str,
        merge: Option<&FactoryMergeLease>,
    ) -> Result<bool> {
        if !matches!(outcome, "done" | "failed" | "unavailable") {
            return Err(RoomStoreError::Encode("invalid factory outcome".into()));
        }
        if result.len() > MAX_FACTORY_RESULT_BYTES {
            // Refuse atomically: never settle or return a claim to the queue
            // after receiving a result whose durable representation is invalid.
            return Err(RoomStoreError::Encode(
                "factory result exceeds byte limit".into(),
            ));
        }
        let merge = match (outcome, merge) {
            ("done", Some(lease)) => Some(lease),
            (_, Some(lease)) => {
                // A lease on a non-done result would let a failed or retried run
                // reach the base branch. Refuse rather than silently drop it.
                let _ = lease;
                return Err(RoomStoreError::Encode(
                    "merge lease requires a finished job".into(),
                ));
            }
            (_, None) => None,
        };
        let lease_pr = merge
            .map(|lease| {
                if lease.pr == 0
                    || !valid_oid(&lease.expected_head)
                    || !valid_oid(&lease.expected_base)
                {
                    return Err(RoomStoreError::Encode("invalid factory merge lease".into()));
                }
                i64::try_from(lease.pr)
                    .map_err(|_| RoomStoreError::Encode("factory merge PR exceeds range".into()))
            })
            .transpose()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state = if outcome == "unavailable" {
            "queued"
        } else if merge.is_some() {
            "merge_pending"
        } else {
            outcome
        };
        let lease_head = merge.as_ref().map(|l| l.expected_head.as_str());
        let lease_base = merge.as_ref().map(|l| l.expected_base.as_str());
        let changed = tx.execute("UPDATE factory_jobs SET state=?3, result=?4, pr=?5, expected_head=?6, expected_base=?7, assigned_node=CASE WHEN ?3='queued' THEN NULL ELSE assigned_node END WHERE id=?1 AND assigned_node=?2 AND state='running' AND EXISTS (SELECT 1 FROM rooms WHERE rooms.id=factory_jobs.room_id AND rooms.closed_at IS NULL)",params![id,node,state,result,lease_pr,lease_head,lease_base])?;
        if changed == 1 {
            tx.execute("UPDATE factory_attempts SET state=?3,result=?4 WHERE id=(SELECT MAX(id) FROM factory_attempts WHERE job_id=?1 AND node=?2 AND state='running')",params![id,node,outcome,result])?;
            let job = tx.query_row(&format!("{SELECT_JOB} WHERE id=?1"), [id], read_job)?;
            let room = RoomKey::new(&job.room_id);
            let now = Utc::now();
            let column = match state {
                "done" => "done",
                "merge_pending" | "failed" => "review",
                _ => "backlog",
            };
            append_board_event(
                &tx,
                &room,
                id,
                CardOp::Move {
                    column: column.into(),
                },
                now,
            )?;
            let comment: String = result
                .trim()
                .chars()
                .take(ocean_board::MAX_COMMENT_CHARS)
                .collect();
            if !comment.is_empty() {
                append_board_event(&tx, &room, id, CardOp::Comment { text: comment }, now)?;
            }
            Self::touch_on(&tx, &room, now)?;
        }
        tx.commit()?;
        Ok(changed == 1)
    }

    /// Finished git jobs that still owe the configured base a compare-and-swap
    /// merge, oldest first.
    pub fn pending_factory_merges(&self) -> Result<Vec<FactoryJob>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SELECT_JOB} WHERE state='merge_pending' AND pr IS NOT NULL AND expected_head IS NOT NULL AND expected_base IS NOT NULL ORDER BY rowid"
        ))?;
        let rows = stmt
            .query_map([], read_job)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Record the gate's terminal answer for one merge-pending job. `merged`
    /// requires the resulting base object; anything else is a refusal reason.
    /// Only a `merge_pending` row can move, so a merge is recorded exactly once.
    pub fn settle_factory_merge(&mut self, id: &str, merged: bool, detail: &str) -> Result<bool> {
        if detail.len() > MAX_FACTORY_RESULT_BYTES {
            return Err(RoomStoreError::Encode(
                "factory merge detail exceeds byte limit".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE factory_jobs SET state=?2, result=?3 WHERE id=?1 AND state='merge_pending'",
            params![id, if merged { "merged" } else { "merge_refused" }, detail],
        )?;
        if changed == 1 {
            let job = tx.query_row(&format!("{SELECT_JOB} WHERE id=?1"), [id], read_job)?;
            let room = RoomKey::new(&job.room_id);
            let now = Utc::now();
            append_board_event(
                &tx,
                &room,
                id,
                CardOp::Move {
                    column: if merged { "done" } else { "review" }.into(),
                },
                now,
            )?;
            let comment: String = detail
                .trim()
                .chars()
                .take(ocean_board::MAX_COMMENT_CHARS)
                .collect();
            if !comment.is_empty() {
                append_board_event(&tx, &room, id, CardOp::Comment { text: comment }, now)?;
            }
            Self::touch_on(&tx, &room, now)?;
        }
        tx.commit()?;
        Ok(changed == 1)
    }
    pub fn factory_attempts(&self, id: &str) -> Result<Vec<FactoryAttempt>> {
        let mut stmt = self.conn.prepare(
            "SELECT id,job_id,node,state,result FROM factory_attempts WHERE job_id=?1 ORDER BY id",
        )?;
        let rows = stmt
            .query_map([id], |r| {
                Ok(FactoryAttempt {
                    id: r.get(0)?,
                    job_id: r.get(1)?,
                    node: r.get(2)?,
                    state: r.get(3)?,
                    result: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> SqliteRoomStore {
        let store = SqliteRoomStore::open_in_memory().unwrap();
        store
            .conn
            .execute(
                "INSERT INTO rooms(id,name,created_at,updated_at) VALUES('r','r','now','now')",
                [],
            )
            .unwrap();
        store.conn.execute("INSERT INTO messages(room_id,seq,author_id,author_kind,kind,body,created_at) VALUES('r',0,'alice','human','message','do work','now')",[]).unwrap();
        store
    }
    fn input() -> NewFactoryJob {
        NewFactoryJob {
            id: "j".into(),
            room_id: "r".into(),
            message_seq: 0,
            repo: "org/repo".into(),
            harness: "ocean".into(),
        }
    }
    #[test]
    fn create_is_exactly_once_and_requires_open_human_message() {
        let mut store = fixture();
        let job = store.create_factory_job(&input()).unwrap();
        assert_eq!(job.prompt, "do work");
        assert_eq!(job.requested_by, "alice");
        assert_eq!(store.create_factory_job(&input()).unwrap(), job);
        let mut conflict = input();
        conflict.repo = "other/repo".into();
        assert!(store.create_factory_job(&conflict).is_err());
        store
            .conn
            .execute("UPDATE rooms SET closed_at='now' WHERE id='r'", [])
            .unwrap();
        assert!(store.create_factory_job(&input()).is_err());
    }
    #[test]
    fn closed_room_rejects_job_transitions() {
        let mut db = fixture();
        db.create_factory_job(&input()).unwrap();
        db.conn
            .execute("UPDATE rooms SET closed_at='now' WHERE id='r'", [])
            .unwrap();
        assert!(!db.claim_factory_job("j", "node").unwrap());
        db.conn
            .execute("UPDATE rooms SET closed_at=NULL WHERE id='r'", [])
            .unwrap();
        assert!(db.claim_factory_job("j", "node").unwrap());
        db.conn
            .execute("UPDATE rooms SET closed_at='now' WHERE id='r'", [])
            .unwrap();
        assert!(!db.settle_factory_job("j", "node", "done", "ok").unwrap());
    }
    #[test]
    fn claims_are_exclusive_and_unavailable_does_not_consume_a_run() {
        let mut store = fixture();
        store.create_factory_job(&input()).unwrap();
        assert!(store.claim_factory_job("j", "peer-a").unwrap());
        assert!(!store.claim_factory_job("j", "peer-b").unwrap());
        assert!(!store
            .settle_factory_job("j", "peer-b", "done", "bad")
            .unwrap());
        assert!(store
            .settle_factory_job("j", "peer-a", "unavailable", "offline")
            .unwrap());
        assert_eq!(store.factory_job("j").unwrap().unwrap().state, "queued");
        assert_eq!(store.factory_attempts("j").unwrap()[0].state, "unavailable");
        assert!(store.claim_factory_job("j", "peer-b").unwrap());
        assert!(store
            .settle_factory_job("j", "peer-b", "done", "ok")
            .unwrap());
        assert!(!store
            .settle_factory_job("j", "peer-b", "done", "twice")
            .unwrap());
    }
    #[test]
    fn oversized_worker_result_preserves_claim_and_emits_no_board_event() {
        let mut store = fixture();
        store.create_factory_job(&input()).unwrap();
        assert!(store.claim_factory_job("j", "peer-a").unwrap());
        let before: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM messages WHERE room_id='r'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let oversized = "é".repeat(MAX_FACTORY_RESULT_BYTES / 2 + 1);
        for outcome in ["done", "failed", "unavailable"] {
            assert!(store
                .settle_factory_job("j", "peer-a", outcome, &oversized)
                .is_err());
        }
        let job = store.factory_job("j").unwrap().unwrap();
        assert_eq!(job.state, "running");
        assert_eq!(job.result, None);
        let attempts = store.factory_attempts("j").unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].state, "running");
        let after: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM messages WHERE room_id='r'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(before, after);
        let at_limit = "é".repeat(MAX_FACTORY_RESULT_BYTES / 2);
        assert!(store
            .settle_factory_job("j", "peer-a", "done", &at_limit)
            .unwrap());
        assert_eq!(
            store.factory_job("j").unwrap().unwrap().result.as_deref(),
            Some(at_limit.as_str())
        );
    }
    #[test]
    fn board_events_follow_only_committed_job_transitions() {
        let mut store = fixture();
        store.create_factory_job(&input()).unwrap();
        store.create_factory_job(&input()).unwrap();
        assert!(store.claim_factory_job("j", "node-a").unwrap());
        assert!(!store.claim_factory_job("j", "node-b").unwrap());
        assert!(!store
            .settle_factory_job("j", "node-b", "done", "wrong")
            .unwrap());
        assert!(store
            .settle_factory_job("j", "node-a", "done", "finished")
            .unwrap());
        let events: Vec<(u64, String, String)> = store.conn.prepare(
            "SELECT seq,author_id,body FROM messages WHERE room_id='r' AND author_kind='bot' ORDER BY seq"
        ).unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap().collect::<std::result::Result<_, _>>().unwrap();
        assert_eq!(events.len(), 4);
        let board = ocean_board::project(events.iter().map(|(seq, author, body)| {
            ocean_board::BoardEvent {
                clock: ocean_board::EventClock::Pending(*seq),
                author_id: author,
                body,
            }
        }));
        let card = board.cards.get("factory:j").unwrap();
        assert_eq!(card.title, "do work");
        assert_eq!(card.column, "done");
        assert_eq!(card.created_by, "ocean-factory");
        assert_eq!(card.comments[0].text, "finished");
    }
    fn setup_atomic(store: &mut SqliteRoomStore) {
        store.conn.execute("INSERT INTO rooms(id,name,created_at,updated_at) VALUES('team','team','now','now')",[]).unwrap();
        store.conn.execute("INSERT INTO participants(room_id,id,kind,display_name,position) VALUES('team','alice','human','Alice',0),('team','bot','bot','Bot',1)",[]).unwrap();
        store
            .configure_room_replication(&RoomKey::new("team"), "orderer", true)
            .unwrap();
    }
    fn submit(
        store: &mut SqliteRoomStore,
        actor: &str,
        event: &str,
        id: &str,
    ) -> Result<(RoomMessage, FactoryJob)> {
        store.submit_factory_message(
            &RoomKey::new("team"),
            "node-a",
            actor,
            2,
            event,
            "work",
            id,
            "org/repo",
            "ocean",
            Utc::now(),
        )
    }
    #[test]
    fn atomic_intake_rejects_non_human_and_rolls_back_failed_job() {
        let mut db = SqliteRoomStore::open_in_memory().unwrap();
        setup_atomic(&mut db);
        assert!(submit(&mut db, "bot", "event-bot", "job-bot").is_err());
        let (message, job) = submit(&mut db, "alice", "event-1", "job-1").unwrap();
        assert_eq!(message.seq, 0);
        assert_eq!(job.message_seq, 0);
        let repeated = submit(&mut db, "alice", "event-1", "job-1").unwrap();
        assert_eq!(repeated.0, message);
        assert_eq!(repeated.1, job);
        db.conn
            .execute(
                "UPDATE factory_jobs SET state='running', assigned_node='node-b' WHERE id='job-1'",
                [],
            )
            .unwrap();
        let repeated_after_claim = submit(&mut db, "alice", "event-1", "job-1").unwrap();
        assert_eq!(repeated_after_claim, (message.clone(), job.clone()));
        assert!(db
            .submit_factory_message(
                &RoomKey::new("team"),
                "node-a",
                "alice",
                3,
                "event-1",
                "work",
                "job-1",
                "org/repo",
                "ocean",
                Utc::now()
            )
            .is_err());
        db.conn.execute("DELETE FROM room_replication_principals WHERE room_id='team' AND event_id='event-1' AND scope='ordering'",[]).unwrap();
        assert!(submit(&mut db, "alice", "event-1", "job-1").is_err());
        assert!(submit(&mut db, "alice", "event-1", "job-other").is_err());
        assert!(submit(&mut db, "alice", "event-2", "job-1").is_err());
        let count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE room_id='team'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
    }
    #[test]
    fn atomic_intake_race_has_one_message_and_survives_reopen() {
        use std::sync::{Arc, Barrier};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        let mut db = SqliteRoomStore::open(&path).unwrap();
        setup_atomic(&mut db);
        drop(db);
        let barrier = Arc::new(Barrier::new(2));
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let mut db = SqliteRoomStore::open(path).unwrap();
                    barrier.wait();
                    submit(&mut db, "alice", "event", "job").unwrap()
                })
            })
            .collect();
        let mut results = workers.into_iter().map(|w| w.join().unwrap());
        let a = results.next().unwrap();
        let b = results.next().unwrap();
        assert_eq!(a, b);
        let mut reopened = SqliteRoomStore::open(path).unwrap();
        assert_eq!(submit(&mut reopened, "alice", "event", "job").unwrap(), a);
        let count: i64 = reopened
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE room_id='team'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn running_claim_survives_restart_without_replay() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rooms.db");
        let mut store = SqliteRoomStore::open(&db).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO rooms(id,name,created_at,updated_at) VALUES('r','r','now','now')",
                [],
            )
            .unwrap();
        store.conn.execute("INSERT INTO messages(room_id,seq,author_id,author_kind,kind,body,created_at) VALUES('r',0,'alice','human','message','do work','now')",[]).unwrap();
        store.create_factory_job(&input()).unwrap();
        store.claim_factory_job("j", "peer-a").unwrap();
        drop(store);
        let mut reopened = SqliteRoomStore::open(&db).unwrap();
        assert!(reopened.queued_factory_jobs().unwrap().is_empty());
        assert!(!reopened.claim_factory_job("j", "peer-b").unwrap());
        assert_eq!(
            reopened
                .factory_job("j")
                .unwrap()
                .unwrap()
                .assigned_node
                .as_deref(),
            Some("peer-a")
        );
    }

    fn lease() -> FactoryMergeLease {
        FactoryMergeLease {
            pr: 42,
            expected_head: "a".repeat(40),
            expected_base: "b".repeat(40),
        }
    }
    #[test]
    fn finished_git_job_waits_in_merge_pending_until_the_gate_settles_it() {
        let mut store = fixture();
        store.create_factory_job(&input()).unwrap();
        assert!(store.claim_factory_job("j", "peer-a").unwrap());
        assert!(store
            .settle_factory_job_with_merge("j", "peer-a", "done", "opened PR 42", Some(&lease()))
            .unwrap());
        let job = store.factory_job("j").unwrap().unwrap();
        assert_eq!(job.state, "merge_pending");
        assert_eq!(
            board_column(&store, "j"),
            "review",
            "the card stays in review until the merge gate settles"
        );
        assert_eq!(job.merge, Some(lease()));
        assert_eq!(job.result.as_deref(), Some("opened PR 42"));
        assert!(store.queued_factory_jobs().unwrap().is_empty());
        let pending = store.pending_factory_merges().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "j");
        // A second settlement cannot move the row again.
        assert!(!store
            .settle_factory_job_with_merge("j", "peer-a", "done", "twice", Some(&lease()))
            .unwrap());
        assert!(store
            .settle_factory_merge("j", true, "merged b..a")
            .unwrap());
        let merged = store.factory_job("j").unwrap().unwrap();
        assert_eq!(merged.state, "merged");
        assert_eq!(merged.result.as_deref(), Some("merged b..a"));
        // The lease is retained as the record of what was pushed.
        assert_eq!(merged.merge, Some(lease()));
        assert!(!store.settle_factory_merge("j", true, "again").unwrap());
        assert!(store.pending_factory_merges().unwrap().is_empty());
        assert_eq!(
            board_column(&store, "j"),
            "done",
            "merge moves the card to done"
        );
    }
    #[test]
    fn refused_merge_moves_card_to_review_and_keeps_lease() {
        let mut store = fixture();
        store.create_factory_job(&input()).unwrap();
        store.claim_factory_job("j", "peer-a").unwrap();
        store
            .settle_factory_job_with_merge("j", "peer-a", "done", "opened PR 42", Some(&lease()))
            .unwrap();
        assert!(store
            .settle_factory_merge("j", false, "base moved")
            .unwrap());
        let job = store.factory_job("j").unwrap().unwrap();
        assert_eq!(job.state, "merge_refused");
        assert_eq!(job.result.as_deref(), Some("base moved"));
        assert_eq!(job.merge, Some(lease()));
        assert_eq!(board_column(&store, "j"), "review");
        assert!(store.pending_factory_merges().unwrap().is_empty());
    }
    #[test]
    fn merge_lease_is_refused_on_non_done_outcomes_and_bad_oids() {
        let mut store = fixture();
        store.create_factory_job(&input()).unwrap();
        store.claim_factory_job("j", "peer-a").unwrap();
        for outcome in ["failed", "unavailable"] {
            assert!(store
                .settle_factory_job_with_merge("j", "peer-a", outcome, "x", Some(&lease()))
                .is_err());
            // The claim is untouched by the refused settlement.
            assert_eq!(store.factory_job("j").unwrap().unwrap().state, "running");
        }
        let before = store.factory_job("j").unwrap();
        let attempts = store.factory_attempts("j").unwrap();
        let changes = store.conn.total_changes();
        for oid in [
            "".to_string(),
            "a".repeat(39),
            "b".repeat(41),
            "g".repeat(40),
        ] {
            for head in [true, false] {
                let mut bad = lease();
                if head {
                    bad.expected_head = oid.clone();
                } else {
                    bad.expected_base = oid.clone();
                }
                assert!(store
                    .settle_factory_job_with_merge("j", "peer-a", "done", "x", Some(&bad))
                    .is_err());
                assert_eq!(store.factory_job("j").unwrap(), before);
                assert_eq!(store.factory_attempts("j").unwrap(), attempts);
                assert_eq!(store.conn.total_changes(), changes, "no durable mutation");
            }
        }
        assert!(store.pending_factory_merges().unwrap().is_empty());
        // Without a lease the legacy done settlement is unchanged.
        assert!(store
            .settle_factory_job("j", "peer-a", "done", "plain done")
            .unwrap());
        assert_eq!(store.factory_job("j").unwrap().unwrap().state, "done");
        assert_eq!(store.factory_job("j").unwrap().unwrap().merge, None);
    }
    #[test]
    fn merge_lease_pr_bounds_are_checked_before_mutation() {
        let mut store = fixture();
        store.create_factory_job(&input()).unwrap();
        store.claim_factory_job("j", "peer-a").unwrap();
        let before = store.factory_job("j").unwrap();
        let attempts = store.factory_attempts("j").unwrap();
        let changes = store.conn.total_changes();
        for pr in [0, i64::MAX as u64 + 1, u64::MAX] {
            let mut bad = lease();
            bad.pr = pr;
            assert!(
                store
                    .settle_factory_job_with_merge("j", "peer-a", "done", "x", Some(&bad))
                    .is_err(),
                "invalid PR {pr}"
            );
            assert_eq!(store.factory_job("j").unwrap(), before);
            assert_eq!(store.factory_attempts("j").unwrap(), attempts);
            assert_eq!(store.conn.total_changes(), changes, "no durable mutation");
        }
        let mut boundary = lease();
        boundary.pr = i64::MAX as u64;
        boundary.expected_head = "A".repeat(40);
        assert!(store
            .settle_factory_job_with_merge("j", "peer-a", "done", "valid", Some(&boundary))
            .unwrap());
        assert_eq!(
            store.factory_job("j").unwrap().unwrap().merge,
            Some(boundary)
        );
    }
    #[test]
    fn merge_columns_are_added_to_a_preexisting_store() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rooms.db");
        {
            let store = SqliteRoomStore::open(&db).unwrap();
            // Recreate the pre-lease table shape, then reopen to migrate.
            store
                .conn
                .execute_batch(
                    "DROP TABLE factory_jobs; CREATE TABLE factory_jobs (
 id TEXT PRIMARY KEY, room_id TEXT NOT NULL, message_seq INTEGER NOT NULL,
 requested_by TEXT NOT NULL, prompt TEXT NOT NULL, repo TEXT NOT NULL,
 harness TEXT NOT NULL, state TEXT NOT NULL, assigned_node TEXT, result TEXT,
 UNIQUE(room_id, message_seq),
 FOREIGN KEY(room_id, message_seq) REFERENCES messages(room_id, seq) ON DELETE CASCADE
);
DROP INDEX IF EXISTS factory_jobs_merge_pending;
INSERT INTO rooms(id,name,created_at,updated_at) VALUES('r','r','now','now');
INSERT INTO messages(room_id,seq,author_id,author_kind,kind,body,created_at)
 VALUES('r',0,'alice','human','message','do work','now');
INSERT INTO factory_jobs(id,room_id,message_seq,requested_by,prompt,repo,harness,state)
 VALUES('j','r',0,'alice','do work','org/repo','ocean','queued');",
                )
                .unwrap();
        }
        let mut reopened = SqliteRoomStore::open(&db).unwrap();
        let legacy = reopened.factory_job("j").unwrap().unwrap();
        assert_eq!(legacy.state, "queued");
        assert_eq!(legacy.prompt, "do work");
        assert_eq!(legacy.merge, None);
        let index: String = reopened.conn.query_row(
            "SELECT sql FROM sqlite_master WHERE type='index' AND name='factory_jobs_merge_pending'",
            [], |r| r.get(0),
        ).unwrap();
        assert!(index.contains("factory_jobs(state, pr)"));
        reopened.create_factory_job(&input()).unwrap();
        assert!(reopened.claim_factory_job("j", "peer-a").unwrap());
        assert!(reopened
            .settle_factory_job_with_merge("j", "peer-a", "done", "pr 7", Some(&lease()))
            .unwrap());
        assert_eq!(
            reopened.factory_job("j").unwrap().unwrap().merge,
            Some(lease())
        );
        // Re-running the migration is a no-op.
        SqliteRoomStore::open(&db).unwrap();
    }
    fn board_column(store: &SqliteRoomStore, job: &str) -> String {
        let events: Vec<(u64, String, String)> = store
            .conn
            .prepare(
                "SELECT seq,author_id,body FROM messages WHERE room_id='r' AND author_kind='bot' ORDER BY seq",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        let board = ocean_board::project(events.iter().map(|(seq, author, body)| {
            ocean_board::BoardEvent {
                clock: ocean_board::EventClock::Pending(*seq),
                author_id: author,
                body,
            }
        }));
        board
            .cards
            .get(&format!("factory:{job}"))
            .unwrap()
            .column
            .clone()
    }
}

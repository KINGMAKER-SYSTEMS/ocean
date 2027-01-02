use crate::{Cursor, EventEnvelope, RetentionPolicy, TruthProvenance};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OpenFlags};
use std::{path::Path, time::Duration};
use thiserror::Error;
#[derive(Debug, Error)]
pub enum StoreError {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// The free space of the disk could not be read.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// G1: the projection is destructive (one current row per execution), so
    /// Gate 1 cannot answer a snapshot at an earlier cursor. Refused rather
    /// than answered with current state under an old label.
    #[error("snapshot at cursor {requested} is historical; the current watermark is {latest}")]
    HistoricalSnapshot { requested: u64, latest: u64 },
    #[error("cursor {after} is at or before the retention boundary {boundary}")]
    RetentionBoundaryCrossed { after: u64, boundary: u64 },
    #[error("snapshot cursor {requested} is after the current watermark {latest}")]
    FutureCursor { requested: u64, latest: u64 },
    /// F2: the database was written by a newer build (its `user_version` is
    /// past [`crate::STORE_SCHEMA_VERSION`]); refused rather than guessed at.
    #[error(
        "observatory.db schema version {found} is newer than this build supports ({supported})"
    )]
    UnsupportedSchema { found: u32, supported: u32 },
    /// F2: a table rebuild left rows that break a foreign key; the migration
    /// rolled back and the database is unchanged.
    #[error("schema migration found {count} foreign-key violations; rolled back")]
    ForeignKeyViolation { count: i64 },
}
pub type Result<T> = std::result::Result<T, StoreError>;
/// Manifest §4.3 WAL bound.
pub const WAL_SIZE_LIMIT_BYTES: i64 = 16 * 1024 * 1024;

/// What one `checkpoint` did, from `PRAGMA wal_checkpoint(TRUNCATE)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointReport {
    /// A reader or writer held the database, so the checkpoint could not
    /// complete; the next pass tries again.
    pub busy: bool,
    /// Frames in the WAL before the checkpoint.
    pub log_frames: i64,
    /// Frames copied back into the database.
    pub checkpointed_frames: i64,
}

pub struct ObservatoryStore {
    /// Reads whole tables, so that no append waits for that. Read-only, and
    /// declared before `db`: the last connection to close writes the WAL
    /// back, which this one cannot.
    reader: Mutex<Connection>,
    /// The only connection that writes or checkpoints.
    db: Mutex<Connection>,
    current_cursor: Mutex<Cursor>,
    pub retention_policy: RetentionPolicy,
}
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub watermark_cursor: Cursor,
    pub earliest_available_cursor: Cursor,
    pub nodes: Vec<ExecutionNode>,
    pub edges: Vec<ExecutionEdge>,
}
#[derive(Debug, Clone)]
pub struct ExecutionNode {
    pub execution_id: String,
    pub root_execution_id: String,
    pub parent_execution_id: Option<String>,
    pub session_id: String,
    pub turn_id: String,
    pub request_id: String,
    pub phase: String,
    pub created_at: String,
    /// F8: the truth of the event that created this row.
    pub truth: TruthProvenance,
}
#[derive(Debug, Clone)]
pub struct ExecutionEdge {
    pub edge_id: String,
    pub parent_execution_id: String,
    pub child_execution_id: String,
    pub root_execution_id: String,
    pub created_at: String,
    /// F8: the truth of the event that created this row.
    pub truth: TruthProvenance,
}
#[derive(Debug, Clone)]
pub struct EventsPage {
    pub events: Vec<EventEnvelope>,
    pub next_after: Option<Cursor>,
    pub has_more: bool,
    pub complete: bool,
}
impl ObservatoryStore {
    pub fn open(path: &Path, retention_policy: RetentionPolicy) -> Result<Self> {
        let mut db = Connection::open(path)?;
        // F10: wait for a competing writer (a checkpoint, an operator's
        // sqlite3 shell) instead of failing the append with SQLITE_BUSY at
        // once. Callers run store methods on blocking threads (F1), so the
        // wait never stalls an async worker.
        db.busy_timeout(BUSY_TIMEOUT)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        // Manifest §4.3: keep the WAL near 16 MiB. SQLite's passive
        // auto-checkpoint copies frames back but never shrinks the file; this
        // limit truncates it to the bound after each checkpoint, and
        // `checkpoint` below truncates it fully on the daemon's 60 s cadence.
        db.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT_BYTES)?;
        // F2: versioned, idempotent, step-by-step to the §4.1 shape.
        crate::migration::migrate(&mut db)?;
        let reader = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        reader.busy_timeout(BUSY_TIMEOUT)?;
        let last = last_cursor(&reader)?;
        Ok(Self {
            reader: Mutex::new(reader),
            db: Mutex::new(db),
            current_cursor: Mutex::new(last),
            retention_policy,
        })
    }
    pub fn append_event(&self, mut event: EventEnvelope) -> Result<Cursor> {
        let mut db = self.db.lock();
        let tx = db.transaction()?;
        // The next cursor, published only after the commit below: a failed
        // insert (a duplicate event_id, a full disk) must not leave the
        // in-memory watermark ahead of anything durable, where a header or a
        // snapshot label could name a cursor a restart would reissue. The db
        // guard held for this whole function keeps the read-then-publish
        // race-free.
        let cursor = self.current_cursor.lock().next();
        event.cursor = cursor;
        let json = serde_json::to_string(&event)?;
        // F2: every §4.1 column, from the same envelope `envelope_json` holds.
        tx.execute(
            "INSERT INTO observatory_events(cursor,event_id,schema_version,created_at,kind,producer_id,visibility,envelope_json)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                cursor.into_inner(),
                event.event_id,
                event.schema_version,
                event.recorded_at,
                wire_str(&event.kind)?,
                event.producer.id,
                wire_str(&event.visibility)?,
                json
            ],
        )?;
        let phase = phase(&event);
        // `finished_at` is set exactly while the phase is terminal, so a late
        // event that reopens an execution clears it.
        let finished_at = (!matches!(phase.as_str(), "admitted" | "running"))
            .then_some(event.recorded_at.as_str());
        let t = &event.topology;
        // F8: `truth` is written once, by the event that creates the row; a
        // later event for the same execution does not relabel it.
        tx.execute(
            "INSERT INTO execution_nodes(execution_id,root_execution_id,parent_execution_id,session_id,turn_id,request_id,producer_id,phase,first_cursor,last_cursor,created_at,finished_at,truth)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9,?10,?11,?12)
             ON CONFLICT(execution_id) DO UPDATE SET
               phase=excluded.phase,
               last_cursor=excluded.last_cursor,
               finished_at=excluded.finished_at,
               session_id=CASE WHEN session_id='' THEN excluded.session_id ELSE session_id END,
               turn_id=CASE WHEN turn_id='' THEN excluded.turn_id ELSE turn_id END,
               request_id=CASE WHEN request_id='' THEN excluded.request_id ELSE request_id END,
               producer_id=CASE WHEN producer_id='' THEN excluded.producer_id ELSE producer_id END",
            params![
                t.execution_id,
                t.root_execution_id,
                t.parent_execution_id,
                t.session_id,
                t.turn_id,
                t.request_id,
                event.producer.id,
                phase,
                cursor.into_inner(),
                event.recorded_at,
                finished_at,
                wire_str(&event.truth)?
            ],
        )?;
        if let (Some(edge), Some(parent)) = (t.edge_id.as_ref(), t.parent_execution_id.as_ref()) {
            tx.execute(
                "INSERT OR IGNORE INTO execution_edges(edge_id,parent_execution_id,child_execution_id,root_execution_id,created_at,truth)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                params![edge, parent, t.execution_id, t.root_execution_id, event.recorded_at, wire_str(&event.truth)?],
            )?;
        }
        tx.execute("INSERT INTO watermarks(key,cursor,created_at) VALUES('snapshot_watermark',?1,?2) ON CONFLICT(key) DO UPDATE SET cursor=excluded.cursor",params![cursor.into_inner(), event.recorded_at])?;
        tx.commit()?;
        *self.current_cursor.lock() = cursor;
        Ok(cursor)
    }
    /// Copy the WAL back into the database and truncate it to zero bytes
    /// (manifest §4.3). Busy is not an error: an open reader just defers the
    /// truncation to the next pass.
    pub fn checkpoint(&self) -> Result<CheckpointReport> {
        let db = self.db.lock();
        // Appends need this connection, so the truncation must not wait here
        // for a snapshot to end.
        db.busy_timeout(Duration::ZERO)?;
        let report = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        });
        db.busy_timeout(BUSY_TIMEOUT)?;
        let (busy, log_frames, checkpointed_frames): (i64, i64, i64) = report?;
        Ok(CheckpointReport {
            busy: busy != 0,
            log_frames,
            checkpointed_frames,
        })
    }
    pub fn latest_cursor(&self) -> Cursor {
        *self.current_cursor.lock()
    }
    /// Earliest cursor still present in the durable log (0 when empty).
    ///
    /// Cursors at or below a pruned retention boundary are gone; readers use
    /// this to answer 410/reset instead of silently skipping missing history.
    pub fn earliest_available_cursor(&self) -> Result<Cursor> {
        let db = self.db.lock();
        let earliest = db.query_row(
            "SELECT COALESCE(MIN(cursor),0) FROM observatory_events",
            [],
            |r| r.get::<_, u64>(0),
        )?;
        Ok(Cursor::new(earliest))
    }
    /// Unfinished turns with their current phase string. Used by the daemon
    /// restart sweep to close out turns a previous boot left hanging.
    pub fn nonterminal_executions(&self) -> Result<Vec<(String, String)>> {
        let db = self.db.lock();
        let mut stmt = db.prepare(&format!(
            "SELECT execution_id, phase FROM execution_nodes WHERE {UNFINISHED}"
        ))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Last pruned retention boundary, when any pruning has occurred.
    ///
    /// Cursors at or below this watermark are gone for good. Unlike
    /// `earliest_available_cursor` (which is 1 on a fresh, unpruned log),
    /// this distinguishes "history was destroyed" from "history starts at 1".
    pub fn retention_boundary(&self) -> Result<Option<Cursor>> {
        let db = self.db.lock();
        let mut stmt =
            db.prepare("SELECT cursor FROM watermarks WHERE key = 'retention_boundary'")?;
        let mut rows = stmt.query([])?;
        match rows.next()? {
            Some(row) => Ok(Some(Cursor::new(row.get::<_, u64>(0)?))),
            None => Ok(None),
        }
    }
    pub fn events_after(&self, after: Cursor, limit: Option<usize>) -> Result<Vec<EventEnvelope>> {
        self.events_page(after, None, limit.unwrap_or(1000))
            .map(|p| p.events)
    }
    /// Validate retention and read the replay page under the same database lock.
    pub fn replay_page(
        &self,
        after: Cursor,
        through: Option<Cursor>,
        limit: usize,
    ) -> Result<EventsPage> {
        let db = self.db.lock();
        let boundary: u64 = db.query_row(
            "SELECT COALESCE((SELECT cursor FROM watermarks WHERE key='retention_boundary'),0)",
            [],
            |r| r.get(0),
        )?;
        if boundary > 0 && after.into_inner() < boundary {
            return Err(StoreError::RetentionBoundaryCrossed {
                after: after.into_inner(),
                boundary,
            });
        }
        let end = through.unwrap_or_else(|| self.latest_cursor());
        let mut s=db.prepare("SELECT envelope_json FROM observatory_events WHERE cursor>?1 AND cursor<=?2 ORDER BY cursor LIMIT ?3")?;
        let events = s
            .query_map(
                params![after.into_inner(), end.into_inner(), limit.min(10000)],
                |r| r.get::<_, String>(0),
            )?
            .map(|r| Ok(serde_json::from_str(&r?)?))
            .collect::<Result<Vec<EventEnvelope>>>()?;
        let more = events.len() == limit.min(10000);
        let next = events.last().map(|e| e.cursor);
        Ok(EventsPage {
            events,
            next_after: next,
            has_more: more,
            complete: !more,
        })
    }
    pub fn events_page(
        &self,
        after: Cursor,
        through: Option<Cursor>,
        limit: usize,
    ) -> Result<EventsPage> {
        let end = through.unwrap_or_else(|| self.latest_cursor());
        let db = self.db.lock();
        let mut s=db.prepare("SELECT envelope_json FROM observatory_events WHERE cursor>?1 AND cursor<=?2 ORDER BY cursor LIMIT ?3")?;
        let events = s
            .query_map(
                params![after.into_inner(), end.into_inner(), limit.min(10000)],
                |r| r.get::<_, String>(0),
            )?
            .map(|r| Ok(serde_json::from_str(&r?)?))
            .collect::<Result<Vec<EventEnvelope>>>()?;
        let more = events.len() == limit.min(10000);
        let next = events.last().map(|e| e.cursor);
        Ok(EventsPage {
            events,
            next_after: next,
            has_more: more,
            // §7.3: complete when this page reaches `through` (or, unbounded,
            // the watermark read above). The old `end == latest` test made a
            // `through`-bounded page below the watermark never complete (F4).
            complete: !more,
        })
    }
    /// Apply the retention policy (G3; manifest §4.2), record the boundary, and
    /// return how many events were pruned.
    ///
    /// Events older than `max_age_days` are pruned, oldest first, and so are
    /// the oldest events while the database's live pages exceed `max_bytes` —
    /// measured from SQLite's page accounting (freelist excluded), not an
    /// estimate from envelope lengths. Neither rule reaches the first event of
    /// an unfinished turn. A row leaves with its last event.
    pub fn apply_retention(&self) -> Result<usize> {
        let cutoff =
            chrono::Utc::now() - chrono::Duration::days(self.retention_policy.max_age_days as i64);
        let max_bytes = self.retention_policy.max_bytes;
        let mut pruned = self.in_steps(|db| prune_aged(db, cutoff))?;
        if log_is_oversized(&self.reader.lock(), max_bytes)? {
            pruned += self.in_steps(|db| prune_oversized(db, max_bytes))?;
        }
        self.in_steps(drop_rows)?;
        Ok(pruned)
    }
    /// Repeat `step` until it finds nothing to do. Every step is its own
    /// transaction and lets go of the connection, so an append waits for one
    /// step, never for the whole pass.
    fn in_steps(&self, step: impl Fn(&mut Connection) -> Result<usize>) -> Result<usize> {
        let mut total = 0;
        loop {
            let done = step(&mut self.db.lock())?;
            if done == 0 {
                return Ok(total);
            }
            total += done;
        }
    }
    /// Make the file shrink with what is removed from it. Once `auto_vacuum`
    /// is on, every commit gives the pages it freed back by itself, but an
    /// existing file only gets that from one full `VACUUM`. Appends wait while
    /// it runs, so call this before any turn starts. `false`: the disk has no
    /// room for the two copies of the live pages that it needs.
    pub fn compact(&self) -> Result<bool> {
        let db = self.db.lock();
        let available = fs2::available_space(db.path().unwrap_or_default())?;
        turn_on_auto_vacuum(&db, available)
    }
    /// The watermark, the retention boundary and the rows come from one read
    /// transaction, so the projection is labelled with exactly the state it
    /// shows while appends and retention go on.
    pub fn snapshot_at(&self, at: Option<Cursor>) -> Result<Snapshot> {
        let mut reader = self.reader.lock();
        let db = reader.transaction()?;
        let watermark = last_cursor(&db)?;
        {
            // The append that committed this cursor may not have published it
            // yet, and the live tail refuses a cursor past `latest_cursor`.
            let mut current = self.current_cursor.lock();
            *current = watermark.max(*current);
        }
        let boundary: u64 = db.query_row(
            "SELECT COALESCE((SELECT cursor FROM watermarks WHERE key='retention_boundary'),0)",
            [],
            |r| r.get(0),
        )?;
        if let Some(requested) = at {
            if boundary > 0 && requested.into_inner() <= boundary {
                return Err(StoreError::RetentionBoundaryCrossed {
                    after: requested.into_inner(),
                    boundary,
                });
            }
            if requested > watermark {
                return Err(StoreError::FutureCursor {
                    requested: requested.into_inner(),
                    latest: watermark.into_inner(),
                });
            }
            if requested != watermark {
                return Err(StoreError::HistoricalSnapshot {
                    requested: requested.into_inner(),
                    latest: watermark.into_inner(),
                });
            }
        }
        // See `UNFINISHED`: such a stored phase of the daemon, or of a chat
        // from an older version, does not mean that anything is at work.
        let mut s = db.prepare(
            "SELECT execution_id,root_execution_id,parent_execution_id,
                    CASE WHEN turn_id='' AND phase IN ('admitted','running') THEN 'finished' ELSE phase END,
                    created_at,session_id,turn_id,request_id,truth
             FROM execution_nodes",
        )?;
        let nodes = s
            .query_map([], |r| {
                Ok(ExecutionNode {
                    execution_id: r.get(0)?,
                    root_execution_id: r.get(1)?,
                    parent_execution_id: r.get(2)?,
                    phase: r.get(3)?,
                    created_at: r.get(4)?,
                    session_id: r.get(5)?,
                    turn_id: r.get(6)?,
                    request_id: r.get(7)?,
                    truth: truth_from_wire(&r.get::<_, String>(8)?)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut e = db.prepare(
            "SELECT edge_id,parent_execution_id,child_execution_id,created_at,root_execution_id,truth
             FROM execution_edges",
        )?;
        let edges = e
            .query_map([], |r| {
                Ok(ExecutionEdge {
                    edge_id: r.get(0)?,
                    parent_execution_id: r.get(1)?,
                    child_execution_id: r.get(2)?,
                    created_at: r.get(3)?,
                    root_execution_id: r.get(4)?,
                    truth: truth_from_wire(&r.get::<_, String>(5)?)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let earliest = db.query_row(
            "SELECT COALESCE(MIN(cursor),0) FROM observatory_events",
            [],
            |r| r.get::<_, u64>(0),
        )?;
        Ok(Snapshot {
            watermark_cursor: watermark,
            earliest_available_cursor: Cursor::new(earliest),
            nodes,
            edges,
        })
    }
}
/// How long an append or read waits on a competing SQLite lock (F10).
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How many events or rows one retention step removes.
const RETENTION_BATCH: u64 = 1_000;

/// How many events one size-bound step removes before measuring again.
const SIZE_BATCH: u64 = 64;

/// Only a turn can be unfinished. The daemon itself has a row too, and so do the
/// chats that older versions stored as `admitted`, but no event ever ends those.
const UNFINISHED: &str = "phase IN ('admitted','running') AND turn_id <> ''";

/// G4: how far the log ever reached, from EVERY durable record of it, not only
/// surviving events. A retention pass that prunes every row followed by a
/// restart would otherwise reissue cursor 1 — a reused cursor, which the
/// startup rule (§2.3) exists to forbid.
fn last_cursor(db: &Connection) -> Result<Cursor> {
    let last = db.query_row(
        "SELECT MAX(COALESCE((SELECT MAX(cursor) FROM observatory_events),0),
                    COALESCE((SELECT MAX(cursor) FROM watermarks),0))",
        [],
        |r| r.get(0),
    )?;
    Ok(Cursor::new(last))
}

/// Bytes in LIVE database pages. A DELETE returns pages to SQLite's freelist
/// but not to the filesystem, so `page_count` alone never shrinks after a
/// prune and a database that once crossed the bound would read as over it
/// forever.
fn live_bytes(db: &Connection) -> Result<u64> {
    Ok(db.query_row(
        "SELECT (page_count - freelist_count) * page_size
         FROM pragma_page_count(), pragma_freelist_count(), pragma_page_size()",
        [],
        |r| r.get(0),
    )?)
}

/// Whether the event log is what puts the live pages over `max_bytes`. When
/// rows and indexes alone are over it, no amount of event pruning gets under
/// it, and the size rule would empty the log on every pass.
fn log_is_oversized(db: &Connection, max_bytes: u64) -> Result<bool> {
    let live = live_bytes(db)?;
    // Only measured when over the bound: the SUM scans every envelope.
    // `CAST AS BLOB` makes `length` count bytes, not characters.
    Ok(live > max_bytes && {
        let events: u64 = db.query_row(
            "SELECT COALESCE(SUM(length(CAST(envelope_json AS BLOB))),0) FROM observatory_events",
            [],
            |r| r.get(0),
        )?;
        live.saturating_sub(events) < max_bytes
    })
}

/// The last cursor pruning may reach: the one before the oldest unfinished
/// turn began. A turn stored before `first_cursor` existed has no recorded
/// start, so it blocks pruning until the restart sweep closes it rather than
/// risking its history.
fn prunable_through(db: &Connection) -> Result<u64> {
    let first: Option<u64> = db.query_row(
        &format!("SELECT MIN(COALESCE(first_cursor,0)) FROM execution_nodes WHERE {UNFINISHED}"),
        [],
        |r| r.get(0),
    )?;
    // SQLite integers are signed; this is "no ceiling".
    Ok(first.map_or(i64::MAX as u64, |first| first.saturating_sub(1)))
}

/// Prune the next batch of events recorded before `cutoff`.
fn prune_aged(db: &mut Connection, cutoff: chrono::DateTime<chrono::Utc>) -> Result<usize> {
    // Scan only timestamps, lazily, stopping at the first non-old event. Do
    // not load or decode envelopes for the retained tail.
    let mut boundary = 0;
    {
        let mut stmt = db.prepare(
            "SELECT cursor, created_at FROM observatory_events WHERE cursor <= ?1 ORDER BY cursor LIMIT ?2",
        )?;
        let rows = stmt.query_map([prunable_through(db)?, RETENTION_BATCH], |r| {
            Ok((r.get::<_, u64>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (cursor, created_at) = row?;
            let old = chrono::DateTime::parse_from_rfc3339(&created_at)
                .map(|t| t.with_timezone(&chrono::Utc).lt(&cutoff))
                .unwrap_or(false);
            if !old {
                break;
            }
            boundary = cursor;
        }
    }
    prune_through(db, boundary, "age")
}

/// While the LIVE pages exceed the bound, prune the next oldest batch.
/// Measuring before each delete — rather than subtracting JSON lengths from a
/// page-measured excess, which ignores the indexes — is what keeps one pass
/// from overshooting the bound.
fn prune_oversized(db: &mut Connection, max_bytes: u64) -> Result<usize> {
    if live_bytes(db)? <= max_bytes {
        return Ok(0);
    }
    let batch_end: Option<u64> = db.query_row(
        "SELECT MAX(cursor) FROM (SELECT cursor FROM observatory_events
         WHERE cursor <= ?1 ORDER BY cursor LIMIT ?2)",
        [prunable_through(db)?, SIZE_BATCH],
        |r| r.get(0),
    )?;
    prune_through(db, batch_end.unwrap_or(0), "size")
}

/// Delete the next batch of rows whose last event was pruned, by this pass or
/// an earlier one, and first the links that reference them. A row written
/// before `last_cursor` existed goes by its start.
fn drop_rows(db: &mut Connection) -> Result<usize> {
    let batch = format!(
        "SELECT execution_id FROM execution_nodes
         WHERE COALESCE(last_cursor,first_cursor,0) <=
               (SELECT cursor FROM watermarks WHERE key='retention_boundary')
           AND NOT ({UNFINISHED})
         ORDER BY id LIMIT {RETENTION_BATCH}"
    );
    let tx = db.transaction()?;
    tx.execute(
        &format!("DELETE FROM execution_edges WHERE child_execution_id IN ({batch})"),
        [],
    )?;
    let count = tx.execute(
        &format!("DELETE FROM execution_nodes WHERE execution_id IN ({batch})"),
        [],
    )?;
    tx.commit()?;
    Ok(count)
}

/// `compact` on a disk with `available` free bytes.
fn turn_on_auto_vacuum(db: &Connection, available: u64) -> Result<bool> {
    if db.pragma_query_value(None, "auto_vacuum", |r| r.get(0))? {
        return Ok(true);
    }
    if available < 2 * live_bytes(db)? {
        return Ok(false);
    }
    db.execute_batch("PRAGMA auto_vacuum=FULL; VACUUM;")?;
    Ok(true)
}

/// Delete every event at or below `boundary` in one transaction and record
/// the new retention boundary, archived under `reason` (`age` or `size`).
/// `0` is a no-op.
fn prune_through(db: &mut Connection, boundary: u64, reason: &str) -> Result<usize> {
    if boundary == 0 {
        return Ok(0);
    }
    let tx = db.transaction()?;
    // F10: this pass pruned the span just past the previous boundary, not
    // everything from cursor 1.
    let previous: u64 = tx.query_row(
        "SELECT COALESCE((SELECT cursor FROM watermarks WHERE key='retention_boundary'),0)",
        [],
        |r| r.get(0),
    )?;
    let count = tx.execute(
        "DELETE FROM observatory_events WHERE cursor <= ?1",
        [boundary],
    )?;
    if count > 0 {
        let now = chrono::Utc::now().to_rfc3339();
        tx.execute("INSERT INTO retention_archive(pruned_at,from_cursor,to_cursor,reason,count_events) VALUES(?1,?2,?3,?4,?5)", params![now, previous + 1, boundary, reason, count])?;
        tx.execute("INSERT INTO watermarks(key,cursor,created_at) VALUES('retention_boundary',?1,?2) ON CONFLICT(key) DO UPDATE SET cursor=excluded.cursor", params![boundary, now])?;
    }
    tx.commit()?;
    Ok(count)
}

/// The serde wire string of a unit enum (`kind`, `visibility`), so the column
/// holds exactly what `envelope_json` holds.
fn wire_str<T: serde::Serialize>(value: &T) -> Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(s) => Ok(s),
        other => Ok(other.to_string()),
    }
}

/// F8: the stored wire form of a row's [`TruthProvenance`]. An unknown value
/// is refused rather than guessed at, as for the schema version (F2); the
/// failure rides the row read that found it and surfaces as [`StoreError::Sql`].
fn truth_from_wire(value: &str) -> std::result::Result<TruthProvenance, rusqlite::Error> {
    serde_json::from_str(&format!("\"{value}\"")).map_err(|source| {
        // No column index: the value was read fine; its text is unknown.
        rusqlite::Error::FromSqlConversionFailure(
            usize::MAX,
            rusqlite::types::Type::Text,
            Box::new(source),
        )
    })
}

fn phase(e: &EventEnvelope) -> String {
    match &e.payload {
        crate::EventPayload::ExecutionAdmitted { phase, .. }
        | crate::EventPayload::ExecutionFinished { phase, .. } => {
            format!("{phase:?}").to_lowercase()
        }
        crate::EventPayload::ExecutionPhaseChanged { to_phase, .. } => {
            format!("{to_phase:?}").to_lowercase()
        }
        _ => "running".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;

    fn event(n: usize) -> EventEnvelope {
        EventEnvelope {
            schema_version: SCHEMA_VERSION,
            cursor: Cursor::new(0),
            event_id: format!("event-{n}"),
            observatory_id: "obs".into(),
            daemon_instance_id: "daemon".into(),
            occurred_at: "2026-07-17T00:00:00.000Z".into(),
            recorded_at: "2026-07-17T00:00:00.000Z".into(),
            kind: EventKind::ExecutionAdmitted,
            truth: TruthProvenance::HostObserved,
            producer: Producer {
                kind: ProducerKind::Daemon,
                id: "ocean-daemon".into(),
            },
            topology: Topology {
                execution_id: "execution".into(),
                root_execution_id: "execution".into(),
                parent_execution_id: None,
                edge_id: None,
                session_id: "session".into(),
                turn_id: "turn".into(),
                request_id: "request".into(),
            },
            correlation: Correlation {
                tool_call_id: None,
                permission_id: None,
            },
            visibility: Visibility::Metadata,
            payload: EventPayload::ExecutionAdmitted {
                phase: ExecutionPhase::Admitted,
                labels: vec![],
            },
        }
    }

    fn open_with_events(dir: &tempfile::TempDir, n: usize) -> ObservatoryStore {
        let store =
            ObservatoryStore::open(&dir.path().join("obs.db"), RetentionPolicy::default()).unwrap();
        for i in 1..=n {
            store.append_event(event(i)).unwrap();
        }
        store
    }

    fn archive(db: &Connection) -> Vec<(u64, u64, String, usize)> {
        let mut stmt = db
            .prepare("SELECT from_cursor,to_cursor,reason,count_events FROM retention_archive ORDER BY id")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    fn live(db: &Connection) -> usize {
        db.query_row("SELECT COUNT(*) FROM observatory_events", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn prune_through_zero_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_with_events(&dir, 3);
        let mut db = store.db.lock();
        assert_eq!(prune_through(&mut db, 0, "age").unwrap(), 0);
        assert_eq!(live(&db), 3);
        assert!(archive(&db).is_empty());
        drop(db);
        assert_eq!(store.retention_boundary().unwrap(), None);
    }

    #[test]
    fn prune_through_archives_from_previous_boundary_and_advances_watermark() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_with_events(&dir, 6);
        let mut db = store.db.lock();

        assert_eq!(prune_through(&mut db, 3, "age").unwrap(), 3);
        assert_eq!(live(&db), 3);
        assert_eq!(archive(&db), vec![(1, 3, "age".to_string(), 3)]);

        assert_eq!(prune_through(&mut db, 5, "size").unwrap(), 2);
        assert_eq!(live(&db), 1);
        assert_eq!(
            archive(&db),
            vec![(1, 3, "age".to_string(), 3), (4, 5, "size".to_string(), 2)]
        );
        drop(db);
        assert_eq!(store.retention_boundary().unwrap(), Some(Cursor::new(5)));
    }

    #[test]
    fn prune_through_with_no_remaining_rows_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_with_events(&dir, 5);
        let mut db = store.db.lock();
        assert_eq!(prune_through(&mut db, 5, "age").unwrap(), 5);
        assert_eq!(archive(&db).len(), 1);

        assert_eq!(prune_through(&mut db, 5, "age").unwrap(), 0);
        assert_eq!(prune_through(&mut db, 4, "size").unwrap(), 0);
        assert_eq!(archive(&db), vec![(1, 5, "age".to_string(), 5)]);
        drop(db);
        assert_eq!(store.retention_boundary().unwrap(), Some(Cursor::new(5)));
    }

    /// The rewrite needs room for two copies of what is in the file.
    #[test]
    fn the_rewrite_waits_for_disk_space() {
        let dir = tempfile::tempdir().unwrap();
        let store =
            ObservatoryStore::open(&dir.path().join("obs.db"), RetentionPolicy::default()).unwrap();
        let db = store.db.lock();
        let needed = 2 * live_bytes(&db).unwrap();
        assert!(!turn_on_auto_vacuum(&db, needed - 1).unwrap());
        assert!(turn_on_auto_vacuum(&db, needed).unwrap());
        // Done once, it asks for no more room.
        assert!(turn_on_auto_vacuum(&db, 0).unwrap());
    }
}

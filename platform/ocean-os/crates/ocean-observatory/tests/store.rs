use ocean_observatory::*;
use std::{ops::RangeInclusive, path::Path};
use tempfile::tempdir;
fn event() -> EventEnvelope {
    EventEnvelope {
        schema_version: SCHEMA_VERSION,
        cursor: Cursor::new(0),
        event_id: "event".into(),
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
            labels: vec!["safe".into()],
        },
    }
}
#[test]
fn cursor_is_wire_string() {
    assert_eq!(serde_json::to_string(&Cursor::new(42)).unwrap(), "\"42\"");
}
#[test]
fn append_is_durable_and_monotonic() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    assert_eq!(s.append_event(event()).unwrap(), Cursor::new(1));
    let mut next = event();
    next.event_id = "event-2".into();
    assert_eq!(s.append_event(next).unwrap(), Cursor::new(2));
    assert_eq!(s.events_after(Cursor::new(0), None).unwrap().len(), 2);
}

/// An event for `execution`, recorded `days_ago` days in the past, finished
/// (terminal) or admitted (live).
fn event_for(id: &str, execution: &str, days_ago: i64, finished: bool) -> EventEnvelope {
    let mut e = event();
    e.event_id = id.into();
    e.topology.execution_id = execution.into();
    e.topology.root_execution_id = execution.into();
    e.recorded_at = (chrono::Utc::now() - chrono::Duration::days(days_ago))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if finished {
        e.kind = EventKind::ExecutionFinished;
        e.payload = EventPayload::ExecutionFinished {
            phase: ExecutionPhase::Finished,
            duration_millis: 1,
            error_classification: None,
        };
    }
    e
}

/// An open chat and the running daemon, both from `days_ago` days in the past.
/// Neither has a turn, and nothing ever ends them.
fn chat_and_daemon(days_ago: i64) -> [EventEnvelope; 2] {
    let mut chat = event_for("chat-1", "chat", days_ago, false);
    let mut daemon = event_for("daemon-1", "daemon", days_ago, false);
    daemon.kind = EventKind::DaemonStarted;
    daemon.payload = EventPayload::DaemonStarted {
        version: "0.0.0".into(),
    };
    chat.topology.turn_id.clear();
    daemon.topology.turn_id.clear();
    [chat, daemon]
}

/// Execution id and phase of every row that a snapshot shows, sorted.
fn phases(s: &ObservatoryStore) -> Vec<(String, String)> {
    let mut rows: Vec<_> = s
        .snapshot_at(None)
        .unwrap()
        .nodes
        .into_iter()
        .map(|node| (node.execution_id, node.phase))
        .collect();
    rows.sort();
    rows
}

/// One finished turn with a link and one event, 30 days old, for each of
/// `cursors`. Plain SQL: this many appends would take minutes.
fn seed_old_turns(path: &Path, cursors: RangeInclusive<u64>) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(&format!(
        "BEGIN;
         CREATE TEMP TABLE seed AS
           WITH RECURSIVE n(i) AS (SELECT {first} UNION ALL SELECT i+1 FROM n WHERE i<{last})
           SELECT i, 'turn-'||i AS id, '{at}' AS at FROM n;
         INSERT INTO observatory_events(cursor,event_id,created_at,envelope_json)
           SELECT i, id, at, '{{}}' FROM seed;
         INSERT INTO execution_nodes(execution_id,root_execution_id,turn_id,phase,first_cursor,last_cursor,created_at)
           SELECT id, 'chat', id, 'finished', i, i, at FROM seed;
         INSERT INTO execution_edges(edge_id,parent_execution_id,child_execution_id,created_at)
           SELECT 'edge:'||id, 'chat', id, at FROM seed;
         COMMIT;",
        first = cursors.start(),
        last = cursors.end(),
        at = event_for("", "", 30, true).recorded_at,
    ))
    .unwrap();
}

/// G3: retention actually prunes, and never crosses a live execution's first
/// event — one stuck `running` row no longer blocks pruning of everything
/// older than it, and never loses its own history.
#[test]
fn retention_prunes_old_events_but_keeps_a_live_executions_history() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    s.append_event(event_for("old-1", "done", 30, false))
        .unwrap(); // 1
    s.append_event(event_for("old-2", "done", 30, true))
        .unwrap(); // 2 (done is terminal)
    s.append_event(event_for("live-1", "live", 30, false))
        .unwrap(); // 3 (live starts)
    s.append_event(event_for("old-3", "other", 30, true))
        .unwrap(); // 4
    s.append_event(event_for("fresh", "other2", 0, true))
        .unwrap(); // 5
    let pruned = s.apply_retention().unwrap();
    assert_eq!(
        pruned, 2,
        "only events before the live execution's first cursor"
    );
    assert_eq!(s.retention_boundary().unwrap(), Some(Cursor::new(2)));
    let left: Vec<String> = s
        .events_after(Cursor::new(0), None)
        .unwrap()
        .into_iter()
        .map(|e| e.event_id)
        .collect();
    assert_eq!(left, ["live-1", "old-3", "fresh"]);
    let rows: Vec<String> = phases(&s).into_iter().map(|(id, _)| id).collect();
    assert_eq!(rows, ["live", "other", "other2"], "`done` left with old-2");
}

/// Only a turn can be unfinished: neither an open chat nor the daemon's own
/// row says that something is at work, and the restart sweep gets neither.
#[test]
fn an_open_chat_and_the_running_daemon_are_not_unfinished() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    for event in chat_and_daemon(0) {
        s.append_event(event).unwrap();
    }
    s.append_event(event_for("turn-1", "turn", 0, false))
        .unwrap();
    assert_eq!(
        phases(&s),
        [
            ("chat".to_string(), "finished".to_string()),
            ("daemon".to_string(), "finished".to_string()),
            ("turn".to_string(), "admitted".to_string()),
        ]
    );
    assert_eq!(
        s.nonterminal_executions().unwrap(),
        [("turn".to_string(), "admitted".to_string())]
    );
}

/// An open chat and the running daemon do not hold history back either: what
/// is old goes, and their own rows go with it.
#[test]
fn an_open_chat_and_the_running_daemon_do_not_stop_retention() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    for event in chat_and_daemon(30) {
        s.append_event(event).unwrap();
    }
    s.append_event(event_for("old", "old", 30, true)).unwrap();
    s.append_event(event_for("fresh", "fresh", 0, true))
        .unwrap();
    assert_eq!(s.apply_retention().unwrap(), 3);
    assert_eq!(s.retention_boundary().unwrap(), Some(Cursor::new(3)));
    assert_eq!(phases(&s), [("fresh".to_string(), "finished".to_string())]);
}

/// A row leaves with its last event and the link to it leaves first, more of
/// them than one batch holds. So do rows whose events an older Ocean pruned
/// without them. A turn that has a later event stays, with its link.
#[test]
fn rows_and_their_links_leave_with_the_last_event() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    drop(ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap());
    seed_old_turns(&path, 1..=2_500);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "DELETE FROM observatory_events WHERE cursor <= 1200;
         INSERT INTO watermarks(key,cursor) VALUES('retention_boundary',1200);",
    )
    .unwrap();
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    for (id, days_ago, finished) in [("long-1", 30, false), ("long-2", 0, true)] {
        let mut e = event_for(id, "long", days_ago, finished);
        e.topology.parent_execution_id = Some("chat".into());
        e.topology.edge_id = Some("edge:long".into());
        s.append_event(e).unwrap();
    }

    assert_eq!(s.apply_retention().unwrap(), 1_301);

    let left = s.snapshot_at(None).unwrap();
    let nodes: Vec<_> = left.nodes.iter().map(|n| n.execution_id.as_str()).collect();
    let edges: Vec<_> = left.edges.iter().map(|e| e.edge_id.as_str()).collect();
    assert_eq!((nodes, edges), (vec!["long"], vec!["edge:long"]));
    let violations: u32 = db
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(violations, 0);
}

/// 100,000 rows and their links: one rewrite of the file, and after that it
/// shrinks with what is removed.
#[test]
fn the_file_shrinks_with_what_retention_removes() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    let file_len = || std::fs::metadata(&path).unwrap().len();
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    seed_old_turns(&path, 1..=50_000);
    s.checkpoint().unwrap();
    let full = file_len();
    assert_eq!(s.apply_retention().unwrap(), 50_000);
    assert!(s.compact().unwrap());
    s.checkpoint().unwrap();
    assert!(file_len() * 10 < full, "{} of {full} bytes", file_len());

    seed_old_turns(&path, 50_001..=60_000);
    s.checkpoint().unwrap();
    let full = file_len();
    assert_eq!(s.apply_retention().unwrap(), 10_000);
    s.checkpoint().unwrap();
    assert!(file_len() * 5 < full, "{} of {full} bytes", file_len());
}

/// The rewrite changes nothing that the store holds, and lasts.
#[test]
fn a_rewritten_file_opens_as_before() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    for event in chat_and_daemon(0) {
        s.append_event(event).unwrap();
    }
    s.append_event(event_for("start", "turn", 0, false))
        .unwrap();
    let rows = phases(&s);
    assert!(s.compact().unwrap());
    drop(s);

    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    assert_eq!(s.events_after(Cursor::new(0), None).unwrap().len(), 3);
    assert_eq!(phases(&s), rows);
    let auto_vacuum: bool = rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
        .unwrap();
    assert!(auto_vacuum);
}

/// A snapshot of 30,000 rows holds nothing that an append needs: appends go on
/// finishing while it reads, and it still shows exactly the state that its
/// watermark names.
#[test]
fn appends_finish_during_a_snapshot_of_many_rows() {
    use std::sync::atomic::{AtomicBool, Ordering};
    const ROWS: u64 = 30_000;
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    drop(ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap());
    seed_old_turns(&path, 1..=ROWS);
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    let enough = AtomicBool::new(false);
    let mut during = 0;
    let mut mixed = 0;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..20_000 {
                if enough.load(Ordering::Relaxed) {
                    break;
                }
                let id = format!("append-{i}");
                s.append_event(event_for(&id, &id, 0, true)).unwrap();
            }
        });
        // An append that had to wait for the snapshot would not be in the
        // store yet when it returns.
        for _ in 0..100 {
            let snapshot = s.snapshot_at(None).unwrap();
            let watermark = snapshot.watermark_cursor.into_inner();
            during += s.latest_cursor().into_inner() - watermark;
            // One row for each cursor: the seeded and the appended ones.
            mixed += usize::from(snapshot.nodes.len() as u64 != watermark);
            if during >= 10 {
                break;
            }
        }
        enough.store(true, Ordering::Relaxed);
    });
    assert!(during >= 10, "only {during} appends finished meanwhile");
    assert_eq!(mixed, 0, "a snapshot mixed two states");
}

/// Retention lets go of the store after every batch, so an append waits for one
/// batch at most, never for the whole pass.
#[test]
fn appends_finish_during_a_retention_pass() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    drop(ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap());
    seed_old_turns(&path, 1..=20_000);
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    let mut during = 0;
    std::thread::scope(|scope| {
        let pass = scope.spawn(|| s.apply_retention().unwrap());
        while !pass.is_finished() {
            let id = format!("append-{during}");
            s.append_event(event_for(&id, &id, 0, true)).unwrap();
            during += 1;
        }
        assert_eq!(pass.join().unwrap(), 20_000);
    });
    assert!(during >= 10, "only {during} appends finished meanwhile");
}

/// The live tail refuses a cursor past `latest_cursor`, so a snapshot may not
/// name one, even if it already sees an append that is not published yet. A
/// second handle stands in for that append.
#[test]
fn a_snapshot_never_names_a_cursor_past_the_latest() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    ObservatoryStore::open(&path, RetentionPolicy::default())
        .unwrap()
        .append_event(event())
        .unwrap();
    let watermark = s.snapshot_at(None).unwrap().watermark_cursor;
    assert_eq!(watermark, Cursor::new(1));
    assert_eq!(s.latest_cursor(), watermark);
}

/// Readers answer 410/reset from `earliest_available_cursor`: 0 on an empty
/// log, the first cursor once appended, and the first survivor after pruning.
#[test]
fn earliest_available_cursor_tracks_the_durable_log() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    assert_eq!(s.earliest_available_cursor().unwrap(), Cursor::new(0));

    s.append_event(event_for("old-1", "a", 30, true)).unwrap(); // 1
    s.append_event(event_for("old-2", "b", 30, true)).unwrap(); // 2
    s.append_event(event_for("fresh-1", "c", 0, true)).unwrap(); // 3
    s.append_event(event_for("fresh-2", "d", 0, true)).unwrap(); // 4
    assert_eq!(s.earliest_available_cursor().unwrap(), Cursor::new(1));
    assert_eq!(s.retention_boundary().unwrap(), None);

    assert_eq!(s.apply_retention().unwrap(), 2);
    let boundary = s.retention_boundary().unwrap().expect("pruned boundary");
    let earliest = s.earliest_available_cursor().unwrap();
    assert_eq!(boundary, Cursor::new(2));
    assert_eq!(earliest, Cursor::new(3));
    assert!(earliest > boundary);
}

/// Age retention uses the scalar timestamp, not the replay envelope, and
/// prunes only the contiguous old prefix even when timestamps are out of order.
#[test]
fn age_retention_does_not_decode_envelopes() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    for (id, days_ago) in [("old", 30), ("fresh", 0), ("later-old", 30)] {
        let mut e = event_for(id, "done", days_ago, true);
        // Preserve RFC3339 offset handling rather than comparing strings.
        e.recorded_at = chrono::DateTime::parse_from_rfc3339(&e.recorded_at)
            .unwrap()
            .with_timezone(&chrono::FixedOffset::east_opt(3600).unwrap())
            .to_rfc3339();
        s.append_event(e).unwrap();
    }
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "UPDATE observatory_events SET envelope_json = 'not JSON'",
        [],
    )
    .unwrap();

    assert_eq!(s.apply_retention().unwrap(), 1);
    assert_eq!(s.retention_boundary().unwrap(), Some(Cursor::new(1)));
    assert_eq!(s.apply_retention().unwrap(), 0);
    let cursors = db
        .prepare("SELECT cursor FROM observatory_events ORDER BY cursor")
        .unwrap()
        .query_map([], |r| r.get::<_, u64>(0))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(cursors, [2, 3]);
}

/// An unreadable scalar in the retained tail would fail an eager collection.
/// Both a fresh timestamp and an invalid timestamp must stop the lazy scan.
#[test]
fn age_retention_stops_reading_at_the_first_non_old_timestamp() {
    for invalid_timestamp in [false, true] {
        let d = tempdir().unwrap();
        let path = d.path().join("obs.db");
        let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
        for (id, days_ago) in [("old", 30), ("barrier", 0), ("unread", 30)] {
            s.append_event(event_for(id, "done", days_ago, true))
                .unwrap();
        }
        let db = rusqlite::Connection::open(&path).unwrap();
        if invalid_timestamp {
            db.execute(
                "UPDATE observatory_events SET created_at = 'invalid' WHERE cursor = 2",
                [],
            )
            .unwrap();
        }
        // SQLite allows a BLOB in a TEXT column. Decoding it as String fails
        // if the age scan ever advances past the barrier at cursor 2.
        db.execute(
            "UPDATE observatory_events SET created_at = x'FF' WHERE cursor = 3",
            [],
        )
        .unwrap();

        assert_eq!(s.apply_retention().unwrap(), 1);
        assert_eq!(s.retention_boundary().unwrap(), Some(Cursor::new(1)));
        assert_eq!(s.apply_retention().unwrap(), 0);
    }
}

/// G4: a full prune followed by a restart never reissues a pruned cursor.
#[test]
fn reopen_after_full_prune_continues_the_cursor() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    {
        let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
        for i in 0..3 {
            s.append_event(event_for(&format!("e{i}"), "done", 30, true))
                .unwrap();
        }
        assert_eq!(s.apply_retention().unwrap(), 3);
        assert!(s.events_after(Cursor::new(0), None).unwrap().is_empty());
    }
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    assert_eq!(s.latest_cursor(), Cursor::new(3));
    assert_eq!(
        s.append_event(event_for("after", "next", 0, true)).unwrap(),
        Cursor::new(4)
    );
}

/// A finished event of ONE shared execution carrying ~4 KiB of payload, so the
/// event log — not the projection — dominates the database and a realistic
/// size bound sits above the projection floor.
fn heavy_event(id: &str) -> EventEnvelope {
    let mut e = event_for(id, "heavy", 0, true);
    e.payload = EventPayload::ExecutionFinished {
        phase: ExecutionPhase::Finished,
        duration_millis: 1,
        error_classification: Some("x".repeat(4096)),
    };
    e
}

/// G3: the size bound measures the real database, so a tiny ceiling prunes
/// old-enough-to-keep terminal history too, oldest first.
#[test]
fn retention_enforces_the_size_bound_from_real_db_size() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(
        &d.path().join("obs.db"),
        RetentionPolicy {
            max_age_days: 365,
            // ~420 KiB of heavy events: one 64-event batch (~256 KiB) gets
            // under 320 KiB, so the pass must stop there.
            max_bytes: 320 * 1024,
        },
    )
    .unwrap();
    for i in 0..100 {
        s.append_event(heavy_event(&format!("e{i}"))).unwrap();
    }
    let pruned = s.apply_retention().unwrap();
    assert!(pruned > 0, "an over-size db prunes");
    let kept = s.events_after(Cursor::new(0), None).unwrap().len();
    assert_eq!(kept, 100 - pruned);
    assert!(
        kept > 0,
        "stops once under the bound instead of emptying the log"
    );
}

/// G1: a snapshot is labelled with the watermark its rows reflect, an earlier
/// `at` is refused rather than mislabelled, and snapshot + tail from its
/// watermark replays exactly the events after it — never one it already saw.
#[test]
fn snapshot_is_point_in_time_and_tail_from_its_watermark_is_disjoint() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    s.append_event(event_for("a1", "a", 0, false)).unwrap();
    s.append_event(event_for("a2", "a", 0, true)).unwrap();
    let snap = s.snapshot_at(None).unwrap();
    assert_eq!(snap.watermark_cursor, Cursor::new(2));
    assert_eq!(snap.nodes.len(), 1);
    assert_eq!(snap.nodes[0].phase, "finished");

    s.append_event(event_for("b1", "b", 0, false)).unwrap();
    let tail: Vec<String> = s
        .events_after(snap.watermark_cursor, None)
        .unwrap()
        .into_iter()
        .map(|e| e.event_id)
        .collect();
    assert_eq!(
        tail,
        ["b1"],
        "the tail holds only what the snapshot did not"
    );

    assert!(matches!(
        s.snapshot_at(Some(Cursor::new(2))),
        Err(StoreError::HistoricalSnapshot {
            requested: 2,
            latest: 3
        })
    ));
    assert_eq!(
        s.snapshot_at(Some(Cursor::new(3)))
            .unwrap()
            .watermark_cursor,
        Cursor::new(3)
    );
}

/// F8: the projection keeps the truth of the event that created each row, so
/// a node or edge recorded from an attested event is not mislabelled in the
/// snapshot.
#[test]
fn snapshot_reports_the_truth_of_the_creating_event() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    let mut attested = event_for("attested-1", "child", 0, false);
    attested.truth = TruthProvenance::ExtensionAttested;
    attested.topology.parent_execution_id = Some("parent".into());
    attested.topology.edge_id = Some("edge:parent:child".into());
    s.append_event(attested).unwrap();
    let snap = s.snapshot_at(None).unwrap();
    assert_eq!(snap.nodes.len(), 1);
    assert_eq!(snap.nodes[0].truth, TruthProvenance::ExtensionAttested);
    assert_eq!(snap.edges.len(), 1);
    assert_eq!(snap.edges[0].truth, TruthProvenance::ExtensionAttested);
}

/// G3: once a prune brings the live size under the bound, the next pass
/// prunes nothing — freed pages sit on SQLite's freelist and must not keep
/// the database reading as over the bound.
#[test]
fn a_pass_after_the_size_prune_does_not_prune_again() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    for i in 0..400 {
        let mut e = event_for(&format!("e{i}"), &format!("x{i}"), 0, true);
        e.payload = EventPayload::ExecutionFinished {
            phase: ExecutionPhase::Finished,
            duration_millis: i,
            error_classification: Some("x".repeat(400)),
        };
        s.append_event(e).unwrap();
    }
    drop(s);
    // A bound between "all rows" and "a few rows" of live data. F2's §4.1
    // node columns and indexes put the projection of these 400 executions
    // near 190 KiB (the whole database near 750 KiB), so the bound sits
    // above the projection alone.
    let s = ObservatoryStore::open(
        &path,
        RetentionPolicy {
            max_age_days: 365,
            max_bytes: 384 * 1024,
        },
    )
    .unwrap();
    let pruned = s.apply_retention().unwrap();
    assert!(pruned > 0, "an over-size log prunes");
    // Re-measuring after each batch stops once under the bound: an older
    // estimate over-pruned and emptied the whole log here.
    let kept = s.events_after(Cursor::new(0), None).unwrap().len();
    assert!(
        kept > 0,
        "the size bound stops short of emptying the log (pruned {pruned})"
    );
    // The pruned pages now sit on the freelist; the file did not shrink.
    // Fresh, small events after that must survive the next pass — with the
    // file's page_count as the measure they would all be pruned again.
    for i in 0..3 {
        s.append_event(event_for(&format!("fresh{i}"), "fresh", 0, true))
            .unwrap();
    }
    assert_eq!(
        s.apply_retention().unwrap(),
        0,
        "freed pages are not live size"
    );
    assert_eq!(
        s.events_after(Cursor::new(0), None).unwrap().len(),
        kept + 3
    );
}

/// A rejected append (duplicate event id) does not advance the watermark.
#[test]
fn a_failed_append_does_not_advance_the_cursor() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    s.append_event(event()).unwrap();
    assert!(
        s.append_event(event()).is_err(),
        "duplicate event_id refused"
    );
    assert_eq!(s.latest_cursor(), Cursor::new(1));
    let mut next = event();
    next.event_id = "event-2".into();
    assert_eq!(s.append_event(next).unwrap(), Cursor::new(2));
}

/// F4 (§7.3): a `through`-bounded page that reaches `through` is complete,
/// even while the watermark sits past it; a page cut short by `limit` is not.
#[test]
fn a_through_bounded_page_that_reaches_through_is_complete() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    for i in 0..5 {
        s.append_event(event_for(&format!("e{i}"), "x", 0, false))
            .unwrap();
    }
    assert_eq!(s.latest_cursor(), Cursor::new(5));
    let page = s
        .replay_page(Cursor::new(0), Some(Cursor::new(3)), 10)
        .unwrap();
    assert_eq!(page.events.len(), 3);
    assert!(!page.has_more);
    assert!(page.complete, "reached through=3 below watermark 5");

    let short = s
        .replay_page(Cursor::new(0), Some(Cursor::new(3)), 2)
        .unwrap();
    assert!(short.has_more);
    assert!(!short.complete, "limit stopped the page before through");
}

/// F10: each retention_archive row records the span that pass pruned — from
/// just past the previous boundary — not a hardcoded 1.
#[test]
fn retention_archive_records_each_passes_real_from_cursor() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    let s = ObservatoryStore::open(
        &path,
        RetentionPolicy {
            max_age_days: 365,
            max_bytes: 128 * 1024,
        },
    )
    .unwrap();
    // 100 heavy events (~400 KiB): one 64-event batch is not enough to get
    // under 128 KiB, so the size loop prunes 1..=64 and then 65..=100.
    for i in 0..100 {
        s.append_event(heavy_event(&format!("e{i}"))).unwrap();
    }
    assert_eq!(s.apply_retention().unwrap(), 100);
    let db = rusqlite::Connection::open(&path).unwrap();
    let rows: Vec<(u64, u64, u64)> = db
        .prepare("SELECT from_cursor,to_cursor,count_events FROM retention_archive ORDER BY rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(rows, vec![(1, 64, 64), (65, 100, 36)]);
}

/// F10: an append that meets another connection's write lock waits for it
/// (busy_timeout) instead of failing at once with SQLITE_BUSY.
#[test]
fn an_append_waits_out_a_competing_writer() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    let blocker = rusqlite::Connection::open(&path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        blocker.execute_batch("COMMIT").unwrap();
    });
    assert_eq!(s.append_event(event()).unwrap(), Cursor::new(1));
    release.join().unwrap();
}

/// Manifest §4.3: a checkpoint truncates the WAL. (`journal_size_limit` is a
/// per-connection pragma set in `open`; the daemon's 60 s loop keeps the file
/// at zero between bursts.)
#[test]
fn checkpoint_truncates_the_wal() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    for i in 0..200 {
        s.append_event(event_for(&format!("w{i}"), "wal", 0, true))
            .unwrap();
    }
    let wal = d.path().join("obs.db-wal");
    let wal_len = || std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    assert!(wal_len() > 0, "writes went to the WAL");
    let report = s.checkpoint().unwrap();
    assert!(!report.busy, "{report:?}");
    assert_eq!(wal_len(), 0, "TRUNCATE empties the WAL");
}

/// A checkpoint holds the connection that appends need, so one that meets an
/// open read gives up at once and leaves the truncation to the next pass.
#[test]
fn a_checkpoint_does_not_wait_for_an_open_read() {
    let d = tempdir().unwrap();
    let path = d.path().join("obs.db");
    let s = ObservatoryStore::open(&path, RetentionPolicy::default()).unwrap();
    let mut reader = rusqlite::Connection::open(&path).unwrap();
    let read = reader.transaction().unwrap();
    read.query_row("SELECT COUNT(*) FROM observatory_events", [], |_| Ok(()))
        .unwrap();
    s.append_event(event()).unwrap();
    let started = std::time::Instant::now();
    assert!(s.checkpoint().unwrap().busy);
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    read.finish().unwrap();
    assert!(!s.checkpoint().unwrap().busy);
}

#[test]
fn replay_rechecks_retention_after_an_intervening_prune() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(
        &d.path().join("obs.db"),
        RetentionPolicy {
            max_age_days: 7,
            max_bytes: RetentionPolicy::default().max_bytes,
        },
    )
    .unwrap();
    for id in ["old-1", "old-2"] {
        let old = event_for(id, id, 30, true);
        s.append_event(old).unwrap();
    }
    // Model the old route's first boundary read, then let retention commit in
    // the gap before the replay page operation. The page operation must
    // revalidate under its own lock rather than return a falsely complete page.
    assert_eq!(s.retention_boundary().unwrap(), None);
    assert!(s.apply_retention().unwrap() > 0);
    match s.replay_page(Cursor::new(0), None, 10) {
        Err(StoreError::RetentionBoundaryCrossed { after, boundary }) => {
            assert_eq!(after, 0);
            assert_eq!(boundary, 2);
        }
        other => panic!("expected the pruned range, got {other:?}"),
    }
    let resumed = s.replay_page(Cursor::new(2), None, 10).unwrap();
    assert!(resumed.events.is_empty());
    assert!(
        resumed.complete,
        "the exclusive boundary is a valid empty tail"
    );
}

#[test]
fn replay_after_retention_boundary_returns_the_retained_tail() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(
        &d.path().join("obs.db"),
        RetentionPolicy {
            max_age_days: 7,
            max_bytes: RetentionPolicy::default().max_bytes,
        },
    )
    .unwrap();
    for id in ["old-1", "old-2"] {
        s.append_event(event_for(id, id, 30, true)).unwrap();
    }
    s.append_event(event_for("recent", "recent", 0, true))
        .unwrap();
    assert!(s.apply_retention().unwrap() > 0);
    assert_eq!(s.retention_boundary().unwrap(), Some(Cursor::new(2)));
    let page = s.replay_page(Cursor::new(2), None, 10).unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].cursor, Cursor::new(3));
    assert!(page.complete);
}

/// The restart sweep's input: `nonterminal_executions` lists turns whose
/// latest event left them admitted/running and omits ones closed by a
/// terminal event.
#[test]
fn nonterminal_executions_lists_live_and_omits_finished_executions() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    s.append_event(event_for("live-1", "live", 0, false))
        .unwrap();
    s.append_event(event_for("done-1", "done", 0, false))
        .unwrap();
    s.append_event(event_for("done-2", "done", 0, true))
        .unwrap(); // terminal
    let nonterminal = s.nonterminal_executions().unwrap();
    assert_eq!(
        nonterminal,
        vec![("live".to_string(), "admitted".to_string())]
    );
}

/// `events_page` walks the log in cursor order: each page reports the next
/// cursor, has-more until the page reaches the watermark, and the tail past
/// the latest cursor is an empty, complete page.
#[test]
fn events_page_walks_cursors_and_reports_boundaries() {
    let d = tempdir().unwrap();
    let s = ObservatoryStore::open(&d.path().join("obs.db"), RetentionPolicy::default()).unwrap();
    for i in 0..5 {
        let mut e = event_for(&format!("e{i}"), &format!("x{i}"), 0, true);
        e.cursor = Cursor::new(0);
        assert_eq!(s.append_event(e).unwrap(), Cursor::new(i + 1));
    }
    let page1 = s.events_page(Cursor::new(0), None, 2).unwrap();
    assert_eq!(
        page1.events.iter().map(|e| e.cursor).collect::<Vec<_>>(),
        [Cursor::new(1), Cursor::new(2)]
    );
    assert_eq!(page1.next_after, Some(Cursor::new(2)));
    assert!(page1.has_more);
    assert!(!page1.complete);

    let page2 = s.events_page(page1.next_after.unwrap(), None, 2).unwrap();
    assert_eq!(
        page2.events.iter().map(|e| e.cursor).collect::<Vec<_>>(),
        [Cursor::new(3), Cursor::new(4)]
    );
    assert!(page2.has_more);

    let page3 = s.events_page(page2.next_after.unwrap(), None, 2).unwrap();
    assert_eq!(
        page3.events.iter().map(|e| e.cursor).collect::<Vec<_>>(),
        [Cursor::new(5)]
    );
    assert_eq!(page3.next_after, Some(Cursor::new(5)));
    assert!(!page3.has_more);
    assert!(page3.complete, "the final short page completes the walk");

    let past = s.events_page(page3.next_after.unwrap(), None, 2).unwrap();
    assert!(past.events.is_empty());
    assert_eq!(past.next_after, None);
    assert!(!past.has_more);
    assert!(past.complete);
}

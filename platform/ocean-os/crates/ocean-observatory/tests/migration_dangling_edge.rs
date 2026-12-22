//! A v0 database holding an execution edge whose child node was never recorded
//! must still open: the v1->v2 copy inner-joins on the child node, so the
//! dangling edge is dropped instead of tripping the new foreign key.
use ocean_observatory::*;
use rusqlite::Connection;
use tempfile::tempdir;

/// The Task 3 schema exactly as it shipped (user_version 0).
const TASK3_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS observatory_events (cursor INTEGER PRIMARY KEY,event_id TEXT NOT NULL UNIQUE,envelope_json TEXT NOT NULL); CREATE TABLE IF NOT EXISTS execution_nodes(execution_id TEXT PRIMARY KEY,root_execution_id TEXT NOT NULL,parent_execution_id TEXT,phase TEXT NOT NULL,created_at TEXT NOT NULL); CREATE TABLE IF NOT EXISTS execution_edges(edge_id TEXT PRIMARY KEY,parent_execution_id TEXT NOT NULL,child_execution_id TEXT NOT NULL,created_at TEXT NOT NULL); CREATE TABLE IF NOT EXISTS watermarks(key TEXT PRIMARY KEY,cursor INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS retention_archive(pruned_at TEXT NOT NULL,from_cursor INTEGER NOT NULL,to_cursor INTEGER NOT NULL,count_events INTEGER NOT NULL);";

#[test]
fn dangling_edge_is_dropped_and_store_opens() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("obs.db");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(TASK3_SCHEMA).unwrap();
        db.execute_batch(
            "INSERT INTO execution_nodes(execution_id,root_execution_id,parent_execution_id,phase,created_at) VALUES('real','real',NULL,'running','2026-07-01T00:00:00Z');
             INSERT INTO execution_edges VALUES('edge:good','real','real','2026-07-02T00:00:00Z');
             INSERT INTO execution_edges VALUES('edge:dangling','real','ghost','2026-07-03T00:00:00Z');",
        )
        .unwrap();
        let v: u32 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 0);
    }

    let store = ObservatoryStore::open(&path, RetentionPolicy::default());
    assert!(store.is_ok(), "open must not fail on a dangling edge");
    drop(store);

    let db = Connection::open(&path).unwrap();
    let v: u32 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, STORE_SCHEMA_VERSION);

    let mut stmt = db
        .prepare("SELECT edge_id FROM execution_edges ORDER BY edge_id")
        .unwrap();
    let edges: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(edges, vec!["edge:good".to_string()]);

    let mut fk = db.prepare("PRAGMA foreign_key_check").unwrap();
    assert!(fk.query([]).unwrap().next().unwrap().is_none());
}

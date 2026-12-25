//! The real daemon saves what each request to a model used, and does without when it
//! cannot.
#![cfg(unix)]

mod soak;

use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use soak::*;

const ROWS: &str = "SELECT group_concat(
    purpose || ' ' || provider || ' ' || login || ' ' || pays || ' ' || client || ' ' ||
    session || ' ' || turn || ' ' || round || ' ' || tries || ' ' || ifnull(failure, 'ok')
) FROM requests";

/// The rows as text, or nothing until the first one is saved.
fn rows(database: &Path) -> Option<String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
    let database = Connection::open_with_flags(database, flags).ok()?;
    database.query_row(ROWS, [], |row| row.get(0)).ok()?
}

async fn wait_until(what: &str, done: impl AsyncFn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn say(harness: &Harness, text: &str) -> Value {
    let turn = json!({"prompt": text, "cwd": harness.root, "client_type": "test"});
    let (_, turn) = harness.post_turn(&turn).await;
    let chat = turn["session_id"].as_str().expect("a chat").to_owned();
    wait_until("the turn does not end", async || {
        let saved = harness.get(&format!("/v1/sessions/{chat}")).await;
        saved["session"]["last_turn_status"] == "completed"
    })
    .await;
    turn
}

#[tokio::test]
async fn a_turn_leaves_a_row_and_goes_on_without_a_place_for_it() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    let database = env.state_dir.join("config/usage.db");
    let turn = say(&harness, "walnut").await;
    wait_until("the request has no row", async || rows(&database).is_some()).await;
    let expected = format!(
        "turn glm main key test {} {} 1 1 ok",
        turn["session_id"].as_str().unwrap(),
        turn["turn_id"].as_str().unwrap()
    );
    assert_eq!(rows(&database), Some(expected));
    let health = harness.get("/health").await;
    assert_eq!(health["problems"], json!([]));
    assert_eq!(health["usage_rows_lost"], 0);
    assert_eq!(health["usage_rows"], 1);
    let chat = turn["session_id"].as_str().unwrap();
    let usage = harness
        .get(&format!("/v1/usage?by=session&session={chat}"))
        .await;
    let usage = &usage["usage"];
    assert_eq!(usage["groups"].as_array().unwrap().len(), 1, "{usage}");
    assert_eq!(usage["groups"][0]["session"], chat);
    let requests = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row("SELECT count(*) FROM requests", [], |row| row.get(0))
        .unwrap();
    let requests: i64 = requests;
    assert_eq!(usage["total"]["requests"], requests);

    env.daemon.kill();
    for name in ["usage.db", "usage.db-wal", "usage.db-shm"] {
        let _ = std::fs::remove_file(database.with_file_name(name));
    }
    std::fs::create_dir(&database).unwrap();
    env.daemon.respawn().await;
    say(&harness, "hazelnut").await;
    wait_until("the lost row is not counted", async || {
        harness.get("/health").await["usage_rows_lost"] == 1
    })
    .await;
    let problems = harness.get("/health").await["problems"].clone();
    assert!(
        problems.to_string().contains("usage-not-saved"),
        "{problems}"
    );
}

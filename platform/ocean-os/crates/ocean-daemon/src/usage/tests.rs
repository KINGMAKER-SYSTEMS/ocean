use super::*;
use ocean_core::usage::{Login, Pays, Tokens};
use rusqlite::Connection;

pub(super) fn row() -> ModelRequest {
    ModelRequest {
        at_ms: ocean_protocol::now_ms(),
        asker: Asker::new(Purpose::Turn),
        login: Login {
            provider: "anthropic".into(),
            key: None,
            label: Some("main".into()),
            pays: Some(Pays::Key),
        },
        api: "anthropic-messages".into(),
        model: "claude-opus-5-6".into(),
        tokens: Some(Tokens {
            fresh: 1_000,
            ..Tokens::default()
        }),
        first_token_ms: None,
        total_ms: 1,
        tries: 1,
        cost: None,
        failure: None,
        request_id: None,
        limits: None,
    }
}

/// A writer whose health no other test sees.
fn start(path: &Path) -> Usage {
    Usage::start_at(path.to_owned(), Box::leak(Box::new(Health::new())))
}

async fn flush(usage: &Usage) {
    let (saved, wait) = oneshot::channel();
    usage.queue.try_send(Message::Flush(saved)).ok().unwrap();
    let wait = tokio::time::timeout(Duration::from_secs(30), wait).await;
    wait.expect("the writer does not answer").unwrap();
}

fn count(path: &Path, of: &str) -> i64 {
    let database = Connection::open(path).unwrap();
    let query = format!("SELECT {of} FROM requests");
    database.query_row(&query, [], |row| row.get(0)).unwrap()
}

#[tokio::test]
async fn a_row_is_saved_with_its_price() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE_NAME);
    let usage = start(&path);
    let sink = usage.sink();
    sink.send(row());
    sink.send(row());
    usage.finish().await;
    assert_eq!(count(&path, "count(*)"), 2);
    // 1,000 tokens at 4 dollars a million.
    assert_eq!(count(&path, "sum(nano_usd)"), 8_000_000);
    assert_eq!(count(&path, "count(price_read_on)"), 2);
}

#[tokio::test]
async fn a_file_that_cannot_be_written_costs_rows_and_is_tried_again() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE_NAME);
    std::fs::create_dir(&path).unwrap();
    let usage = start(&path);
    let state = || {
        let health = usage.health;
        (health.failing.load(Relaxed), health.lost.load(Relaxed))
    };
    flush(&usage).await;
    assert_eq!(state(), (true, 0), "known before a request needs it");
    usage.sink().send(row());
    flush(&usage).await;
    assert_eq!(state(), (true, 1));

    std::fs::remove_dir(&path).unwrap();
    usage.sink().send(row());
    flush(&usage).await;
    assert_eq!(state(), (false, 1));
    assert_eq!(count(&path, "count(*)"), 1);
}

/// Another program holds the database, as a disk that does not answer would.
#[tokio::test]
async fn a_slow_disk_never_holds_up_whoever_sends_a_row() {
    const TOO_MANY: usize = 10;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(FILE_NAME);
    let usage = start(&path);
    flush(&usage).await;
    let blocker = Connection::open(&path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let sink = usage.sink();
    sink.send(row());
    // The writer takes this row and then waits for the database.
    tokio::time::sleep(SAVE_EVERY * 3).await;

    let began = Instant::now();
    for _ in 0..QUEUE + TOO_MANY {
        sink.send(row());
    }
    // The database is held for longer than that.
    assert!(began.elapsed() < Duration::from_secs(2));
    assert_eq!(usage.health.lost.load(Relaxed), TOO_MANY as u64);

    blocker.execute_batch("COMMIT").unwrap();
    let saved = async {
        while count(&path, "count(*)") < 1 + QUEUE as i64 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let saved = tokio::time::timeout(Duration::from_secs(30), saved).await;
    saved.expect("the rows that waited are not saved");
    assert_eq!(usage.health.lost.load(Relaxed), TOO_MANY as u64);
}

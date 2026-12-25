use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    mpsc,
};

use chrono::Utc;
use ocean_core::{RoomKey, RoomMessageKind, RoomParticipantKind};
use ocean_store::RoomStore as _;

use super::*;

const LONG: Duration = Duration::from_secs(30);

fn in_a_file(keys: &[&RoomKey]) -> (tempfile::TempDir, Rooms) {
    let dir = tempfile::tempdir().unwrap();
    let rooms = Rooms::new(RoomWriter::open(dir.path().join("rooms.db")).unwrap());
    for key in keys {
        rooms
            .write(|store| store.create((*key).clone(), "Room", None, Utc::now()))
            .unwrap();
    }
    (dir, rooms)
}

fn say(rooms: &Rooms, key: &RoomKey, body: &str) -> u64 {
    rooms
        .write(|store| {
            store.append_message(
                key,
                "human",
                RoomParticipantKind::Human,
                RoomMessageKind::Message,
                body,
                Utc::now(),
            )
        })
        .unwrap()
        .seq
}

fn newest(store: &RoomReader, key: &RoomKey) -> Option<u64> {
    let page = store.transcript_tail_page(key, None, Some(1)).unwrap();
    page.messages.last().map(|message| message.seq)
}

#[test]
fn a_panic_in_a_closure_leaves_the_rooms_usable() {
    for (_dir, rooms) in [
        in_a_file(&[]),
        (
            tempfile::tempdir().unwrap(),
            Rooms::new(RoomWriter::open_in_memory().unwrap()),
        ),
    ] {
        let key = RoomKey::new("floor");
        for write in [true, false] {
            let during = rooms.clone();
            std::thread::spawn(move || {
                if write {
                    during.write::<()>(|_| panic!("in the middle of a change"));
                }
                during.read::<()>(|store| {
                    let _ = store.is_open(&RoomKey::new("floor"));
                    panic!("in the middle of a read")
                });
            })
            .join()
            .unwrap_err();
        }

        rooms
            .write(|store| store.create(key.clone(), "Floor", None, Utc::now()))
            .unwrap();
        assert!(rooms.read(|store| store.is_open(&key)).unwrap());
    }
}

/// Two reads take as long as they like, on a runtime that has two threads. Neither the
/// posts nor the other requests wait for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_reads_hold_up_neither_a_change_nor_another_request() {
    let (searched, floor) = (RoomKey::new("searched"), RoomKey::new("floor"));
    let (_dir, rooms) = in_a_file(&[&searched, &floor]);
    let (begun, mut both) = tokio::sync::mpsc::unbounded_channel();
    let mut ends = Vec::new();
    let mut reads = Vec::new();
    for _ in 0..2 {
        let (end, ended) = mpsc::channel::<()>();
        ends.push(end);
        let (rooms, key, begun) = (rooms.clone(), searched.clone(), begun.clone());
        reads.push(tokio::spawn(async move {
            rooms.read(|store| {
                assert!(store.is_open(&key).unwrap());
                begun.send(()).unwrap();
                ended
                    .recv_timeout(LONG)
                    .expect("nobody waited for this read");
            })
        }));
    }
    for _ in 0..2 {
        tokio::time::timeout(LONG, both.recv())
            .await
            .expect("both read at once");
    }

    let posts = {
        let (rooms, floor) = (rooms.clone(), floor.clone());
        tokio::spawn(async move {
            for seq in 0..100 {
                assert_eq!(say(&rooms, &floor, "hello"), seq);
                assert_eq!(rooms.read(|store| newest(store, &floor)), Some(seq));
                tokio::task::yield_now().await;
            }
        })
    };
    let other = tokio::spawn(async { "an answer" });
    tokio::time::timeout(LONG, posts)
        .await
        .expect("the posts waited for the reads")
        .unwrap();
    assert_eq!(
        tokio::time::timeout(LONG, other).await.unwrap().unwrap(),
        "an answer"
    );
    for end in ends {
        end.send(()).unwrap();
    }
    for read in reads {
        read.await.unwrap();
    }
}

/// A page and the counts beside it are from one moment, and a change that was saved is
/// in every later read.
#[test]
fn a_read_sees_one_moment_while_others_write() {
    let key = RoomKey::new("floor");
    let (_dir, rooms) = in_a_file(&[&key]);
    say(&rooms, &key, "first");
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while !done.load(SeqCst) {
                    rooms.read(|store| {
                        let before = newest(store, &key).unwrap();
                        std::thread::yield_now();
                        let page = store
                            .transcript_tail_page(&key, None, Some(50))
                            .unwrap()
                            .messages;
                        assert_eq!(page.last().unwrap().seq, before);
                    });
                }
            });
        }
        for expected in 1..=2_000 {
            assert_eq!(say(&rooms, &key, "more"), expected);
            assert_eq!(rooms.read(|store| newest(store, &key)), Some(expected));
        }
        done.store(true, SeqCst);
    });
}

#[test]
fn readers_are_lent_up_to_the_limit_and_few_of_them_stay_open() {
    let key = RoomKey::new("floor");
    let (_dir, rooms) = in_a_file(&[&key]);
    let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        for _ in 0..MOST_READERS * 3 {
            scope.spawn(|| {
                rooms.read(|store| {
                    most.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
                    assert!(store.is_open(&key).unwrap());
                    let begun = Instant::now();
                    while most.load(SeqCst) < MOST_READERS && begun.elapsed() < LONG {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    now.fetch_sub(1, SeqCst);
                })
            });
        }
    });
    assert_eq!(most.load(SeqCst), MOST_READERS);
    let pool = lock(&rooms.0.readers.as_ref().unwrap().pool);
    assert_eq!((pool.idle.len(), pool.open), (IDLE_READERS, IDLE_READERS));
}

// Windows does not rename an open file.
#[cfg(unix)]
#[test]
fn without_another_connection_the_writer_reads() {
    let key = RoomKey::new("floor");
    let (dir, rooms) = in_a_file(&[&key]);
    // The writer keeps its open file; nobody else can open it.
    std::fs::rename(dir.path().join("rooms.db"), dir.path().join("moved.db")).unwrap();
    assert!(rooms.read(|store| store.is_open(&key)).unwrap());
    assert_eq!(
        lock(&rooms.0.readers.as_ref().unwrap().pool).open,
        0,
        "one that did not open is not counted"
    );
}

#[test]
fn metrics_tell_how_long_calls_wait_and_run() {
    let rooms = Rooms::new(RoomWriter::open_in_memory().unwrap());
    rooms.write(|_| std::thread::sleep(Duration::from_millis(20)));
    rooms.read(|_| ());
    rooms.read(|_| ());
    let mut out = String::new();
    rooms.render_times(&mut out);
    for line in [
        "# TYPE ocean_room_database_waiting_seconds summary",
        "ocean_room_database_waiting_seconds_count{call=\"read\"} 2",
        "ocean_room_database_running_seconds_count{call=\"read\"} 2",
        "ocean_room_database_running_seconds_count{call=\"write\"} 1",
    ] {
        assert!(out.lines().any(|found| found == line), "{line} in\n{out}");
    }
    let ran: f64 = out
        .lines()
        .find_map(|line| {
            line.strip_prefix("ocean_room_database_running_seconds_sum{call=\"write\"} ")
        })
        .unwrap()
        .parse()
        .unwrap();
    assert!((0.02..5.0).contains(&ran), "{ran}");
}

/// The line that says which call was slow names the code that made it, not this module.
#[test]
fn the_caller_of_a_slow_call_is_the_code_that_reads_or_writes() {
    #[track_caller]
    fn here() -> &'static Location<'static> {
        Location::caller()
    }
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(Mutex::new(log.reopen().unwrap()))
        .finish();
    let rooms = Rooms::new(RoomWriter::open_in_memory().unwrap());
    let line = tracing::subscriber::with_default(subscriber, || {
        rooms.read(|_| ());
        rooms.write(|_| std::thread::sleep(SLOW * 2));
        here().line() - 1
    });
    let log = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("call=\"write\""), "{log}");
    assert!(log.contains(&format!("{}:{line}:", file!())), "{log}");
}

use std::cell::Cell;

use chrono::TimeZone;
use ocean_core::{RoomAccessState, RoomKey, RoomMessageKind, RoomParticipantKind};
use tempfile::TempDir;

use super::*;
use crate::places::Places;
use crate::{RoomStore, SqliteRoomStore};

mod restore;

/// A data folder with one item of every kind, and its copies.
struct Ocean {
    folder: TempDir,
    copies: Copies,
}

impl Ocean {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let copies = Self::open(folder.path());
        Self { folder, copies }
    }

    /// As a program that starts: nothing is known about the databases.
    fn open(folder: &Path) -> Copies {
        let places = Self::places(folder);
        Copies::new(places.copies, places.items, |path| {
            path.ends_with("auth.json")
        })
    }

    fn places(folder: &Path) -> Places {
        let item = |name, kind| Source {
            name,
            path: folder.join("data").join(name),
            kind,
        };
        let items = vec![
            item("agents", Kind::FilteredFolder),
            item("sessions", Kind::Folder),
            item(ROOMS_DATABASE, Kind::Database),
            item("observatory.db", Kind::DailyDatabase),
            item("ocean.toml", Kind::File),
        ];
        Places {
            config: folder.join("data"),
            state: folder.join("state"),
            copies: folder.join("copies"),
            items,
        }
    }

    fn data(&self, name: &str) -> PathBuf {
        self.folder.path().join("data").join(name)
    }

    /// Writes a file that was last changed `minutes` after noon.
    fn write(&self, name: &str, text: &str, minutes: i64) {
        let path = self.data(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(at(minutes).into()).unwrap();
    }

    fn sql(&self, name: &str, sql: &str) {
        fs::create_dir_all(self.data("")).unwrap();
        let database = Connection::open(self.data(name)).unwrap();
        database.execute_batch(sql).unwrap();
    }

    fn round(&mut self, minutes: i64) -> Round {
        self.copies.round_at(at(minutes), false, &|| false).unwrap()
    }

    /// A round without problems, and the copy it leaves.
    fn copy(&mut self, minutes: i64) -> PathBuf {
        let round = self.round(minutes);
        assert_eq!(round.problems, [""; 0]);
        round.copy.unwrap()
    }

    /// What the folder with the copies holds.
    fn root(&self) -> Vec<String> {
        names(&self.copies.root)
    }

    fn last_check(&self) -> Vec<String> {
        let text = fs::read_to_string(self.copies.root.join(LAST_CHECK)).unwrap();
        text.lines().map(String::from).collect()
    }
}

fn at(minutes: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap() + TimeDelta::minutes(minutes)
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn list(copy: &Path) -> BTreeMap<String, Entry> {
    Before::read(copy).unwrap().list.files
}

fn unpacked(copy: &Path, name: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut file = GzDecoder::new(File::open(packed(copy, name)).unwrap());
    file.read_to_end(&mut bytes).unwrap();
    bytes
}

/// The first value of `query` in the database `name` of a copy.
fn query(copy: &Path, name: &str, query: &str) -> i64 {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("unpacked.db");
    fs::write(&path, unpacked(copy, name)).unwrap();
    let database = Connection::open(path).unwrap();
    database.query_row(query, [], |row| row.get(0)).unwrap()
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(&fs::metadata(path).unwrap().permissions()) & 0o777
}

#[test]
fn an_unchanged_file_is_a_link_and_an_unchanged_ocean_gets_no_new_copy() {
    let mut ocean = Ocean::new();
    assert!(ocean.round(0).copy.is_none(), "there is nothing to copy");
    ocean.write("sessions/work/a.json", "one", -60);
    ocean.write("sessions/work/b.json", "two", -60);
    ocean.write("ocean.toml", "[copies]", -60);
    let first = ocean.copy(0);
    assert_eq!(ocean.copy(15), first);
    assert_eq!(ocean.root(), ["000001-2026-03-01T12-00-00Z", LAST_CHECK]);
    assert_eq!(ocean.last_check(), [at(15).to_rfc3339()]);

    ocean.write("sessions/work/b.json", "three", 20);
    let second = ocean.copy(30);
    assert_eq!(second.file_name().unwrap(), "000002-2026-03-01T12-30-00Z");
    assert_eq!(unpacked(&first, "sessions/work/b.json"), b"two");
    assert_eq!(unpacked(&second, "sessions/work/b.json"), b"three");
    let entry = &list(&second)["sessions/work/b.json"];
    assert_eq!((entry.size, entry.modified), (5, at(20)));
    assert_eq!(entry.sha256, format!("{:x}", Sha256::digest("three")));
    let id = |copy: &Path, name| file_id(&fs::metadata(packed(copy, name)).unwrap());
    for name in ["sessions/work/a.json", "ocean.toml"] {
        assert_eq!(id(&first, name), id(&second, name), "{name}");
        assert_eq!(list(&first)[name], list(&second)[name], "{name}");
    }

    // Written again, but with the same text.
    ocean.write("sessions/work/a.json", "one", 40);
    assert_eq!(ocean.copy(45), second);

    fs::remove_file(ocean.data("sessions/work/a.json")).unwrap();
    let third = ocean.copy(60);
    assert_eq!(list(&third).len(), 2);
    assert_eq!(unpacked(&second, "sessions/work/a.json"), b"one");
}

#[test]
fn a_change_in_the_same_moment_as_the_copy_is_not_missed() {
    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "old", 0);
    ocean.copy(0);
    // Same size and, as far as the file system can tell, same time.
    ocean.write("sessions/a.json", "new", 0);
    let copy = ocean.copy(15);
    assert_eq!(unpacked(&copy, "sessions/a.json"), b"new");
}

/// A chat is saved as a new file that takes the place of the old one, which can
/// happen between listing the folder and opening the file.
#[test]
fn a_replaced_file_is_listed_with_its_own_size_and_time() {
    let mut ocean = Ocean::new();
    ocean.write("ocean.toml", "copied", -60);
    let before = Before::read(&ocean.copy(0)).unwrap();
    ocean.write("ocean.toml", "old", 5);
    let listed = fs::metadata(ocean.data("ocean.toml")).unwrap();
    ocean.write("ocean.toml.tmp", "longer", 10);
    fs::rename(ocean.data("ocean.toml.tmp"), ocean.data("ocean.toml")).unwrap();

    let folder = ocean.folder.path().join("copy");
    let mut draft = Draft::new(folder, before, at(15), &|| false);
    let path = ocean.data("ocean.toml");
    draft.file("ocean.toml", &path, &listed).unwrap();
    let entry = &draft.files["ocean.toml"];
    assert_eq!((entry.size, entry.modified), (6, at(10)));
}

#[test]
fn a_copy_leaves_out_logins_and_does_not_follow_links() {
    let mut ocean = Ocean::new();
    ocean.write("agents/scout/agent.toml", "name", -60);
    ocean.write("agents/scout/auth.json", "secret", -60);
    ocean.write("elsewhere/diary.txt", "private", -60);
    #[cfg(unix)]
    for name in ["agents/scout/diary.txt", "agents/scout/elsewhere"] {
        std::os::unix::fs::symlink(ocean.data("elsewhere"), ocean.data(name)).unwrap();
    }
    let copy = ocean.copy(0);
    assert_eq!(
        list(&copy).keys().collect::<Vec<_>>(),
        ["agents/scout/agent.toml"]
    );
}

#[cfg(unix)]
#[test]
fn a_copy_is_private_and_unpacks_to_the_same_files() {
    use std::os::unix::fs::PermissionsExt;

    let mut ocean = Ocean::new();
    ocean.write("agents/scout/agent.toml", "name", -60);
    ocean.write("agents/scout/tools/scrape", "#!/bin/sh", -60);
    let program = ocean.data("agents/scout/tools/scrape");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let copy = ocean.copy(0);
    for folder in ["", "agents", "agents/scout", "agents/scout/tools"] {
        assert_eq!(mode(&copy.join(folder)), 0o700, "{folder}");
    }
    assert_eq!(mode(&ocean.copies.root), 0o700);
    assert_eq!(mode(&copy.join(LIST)), 0o600);
    let program = packed(&copy, "agents/scout/tools/scrape");
    assert_eq!(mode(&program), 0o700);
    let settings = packed(&copy, "agents/scout/agent.toml");
    assert_eq!(mode(&settings), 0o600);
    let time = fs::metadata(&settings).unwrap().modified().unwrap();
    assert_eq!(DateTime::<Utc>::from(time), at(-60));
}

#[cfg(unix)]
#[test]
fn a_round_without_a_change_writes_nothing() {
    use std::os::unix::fs::PermissionsExt;

    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "one", -60);
    ocean.sql(ROOMS_DATABASE, "CREATE TABLE t (n);");
    ocean.sql("observatory.db", "CREATE TABLE t (n);");
    let copy = ocean.copy(0);
    // Now a round can write to `last-check` and to nothing else.
    let root = ocean.copies.root.clone();
    let allow = |mode| fs::set_permissions(&root, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o500);
    for minutes in [15, 25 * 60] {
        assert_eq!(ocean.copy(minutes), copy);
    }
    allow(0o700);
}

#[test]
fn a_database_is_copied_after_every_change() {
    let mut ocean = Ocean::new();
    ocean.sql(
        ROOMS_DATABASE,
        "PRAGMA journal_mode = WAL; CREATE TABLE t (n); INSERT INTO t VALUES (1);",
    );
    let first = ocean.copy(0);
    let count = "SELECT count(*) FROM t";
    assert_eq!(query(&first, ROOMS_DATABASE, count), 1);

    ocean.sql(ROOMS_DATABASE, "INSERT INTO t VALUES (2)");
    let second = ocean.copy(15);
    assert_eq!(query(&second, ROOMS_DATABASE, count), 2);

    // After a restart nothing is known, but the backup turns out to be the same.
    ocean.copies = Ocean::open(ocean.folder.path());
    assert_eq!(ocean.copy(30), second);

    // Another file in its place, as after a restore.
    fs::remove_file(ocean.data(ROOMS_DATABASE)).unwrap();
    ocean.sql(ROOMS_DATABASE, "CREATE TABLE t (n);");
    let third = ocean.copy(45);
    assert_eq!(query(&third, ROOMS_DATABASE, count), 0);
}

#[test]
fn a_large_database_is_copied_once_a_day_and_on_request() {
    let mut ocean = Ocean::new();
    ocean.sql("observatory.db", "CREATE TABLE t (n);");
    ocean.copy(0);
    let count = "SELECT count(*) FROM t";
    ocean.sql("observatory.db", "INSERT INTO t VALUES (1)");
    let copy = ocean.copy(23 * 60);
    assert_eq!(query(&copy, "observatory.db", count), 0);
    let copy = ocean.copy(24 * 60);
    assert_eq!(query(&copy, "observatory.db", count), 1);

    ocean.sql("observatory.db", "INSERT INTO t VALUES (2)");
    let round = ocean.copies.round_at(at(24 * 60 + 15), true, &|| false);
    let copy = round.unwrap().copy.unwrap();
    assert_eq!(query(&copy, "observatory.db", count), 2);
}

/// The daemon does all of this to `observatory.db` while it runs or starts.
#[test]
fn a_database_that_is_rewritten_during_the_copy_is_copied_whole() {
    let mut ocean = Ocean::new();
    let create = "PRAGMA journal_mode = WAL; CREATE TABLE a (text); CREATE TABLE b (text);";
    ocean.sql("observatory.db", create);
    let path = ocean.data("observatory.db");
    let change = "BEGIN;
         INSERT INTO a SELECT hex(zeroblob(900)) FROM pragma_function_list LIMIT 20;
         INSERT INTO b SELECT hex(zeroblob(900)) FROM pragma_function_list LIMIT 20;
         COMMIT;
         PRAGMA auto_vacuum = FULL; VACUUM; PRAGMA wal_checkpoint(TRUNCATE);";
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let database = Connection::open(&path).unwrap();
            for _ in 0..40 {
                database.execute_batch(change).unwrap();
            }
        });
        for minutes in 0..10 {
            let round = ocean.copies.round_at(at(minutes), true, &|| false).unwrap();
            assert_eq!(round.problems, [""; 0]);
            let difference = "SELECT (SELECT count(*) FROM a) - (SELECT count(*) FROM b)";
            let copy = round.copy.unwrap();
            assert_eq!(query(&copy, "observatory.db", difference), 0);
        }
    });
}

#[test]
fn a_damaged_database_is_reported_and_keeps_its_last_good_copy() {
    let mut ocean = Ocean::new();
    ocean.sql(
        ROOMS_DATABASE,
        "CREATE TABLE t (n); INSERT INTO t VALUES (1);",
    );
    ocean.write("ocean.toml", "one", -60);
    ocean.copy(0);
    let good = fs::read(ocean.data(ROOMS_DATABASE)).unwrap();
    let mut damaged = good.clone();
    damaged[4096..].fill(0xff);
    for bytes in [damaged.as_slice(), b"not a database"] {
        fs::write(ocean.data(ROOMS_DATABASE), bytes).unwrap();
        ocean.copies = Ocean::open(ocean.folder.path());
        ocean.write("ocean.toml", "two", 10);
        let round = ocean.round(15);
        assert!(
            matches!(&round.problems[..], [problem] if problem.starts_with("rooms.db: ")),
            "{:?}",
            round.problems
        );
        assert_eq!(ocean.last_check()[1..], round.problems);
        let copy = round.copy.unwrap();
        assert_eq!(query(&copy, ROOMS_DATABASE, "SELECT count(*) FROM t"), 1);
        assert_eq!(unpacked(&copy, "ocean.toml"), b"two");
    }
}

/// A daemon that starts again and again asks this before it makes a copy.
#[test]
fn the_time_of_the_last_round_is_known_after_a_restart() {
    let mut ocean = Ocean::new();
    assert_eq!(ocean.copies.since_last_check(), None);
    ocean.write("ocean.toml", "one", -60);
    ocean.copies.round(false, &|| false).unwrap();
    let copies = Ocean::open(ocean.folder.path());
    assert!(copies.since_last_check().unwrap() < Duration::from_secs(60));

    let tomorrow = Utc::now() + TimeDelta::days(1);
    ocean.copies.round_at(tomorrow, false, &|| false).unwrap();
    assert_eq!(copies.since_last_check(), None, "the clock was set back");
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_or_folder_is_reported_and_keeps_its_last_copy() {
    use std::os::unix::fs::PermissionsExt;

    let mut ocean = Ocean::new();
    ocean.write("agents/a/agent.toml", "a", -60);
    ocean.write("agents/b/agent.toml", "b", -60);
    ocean.write("sessions/chat.json", "one", -60);
    ocean.copy(0);
    ocean.write("sessions/chat.json", "two", 10);
    ocean.write("agents/b/agent.toml", "changed", 10);
    let locked = [ocean.data("agents/a"), ocean.data("agents/b/agent.toml")];
    for path in &locked {
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let root_reads_everything = fs::read_dir(&locked[0]).is_ok();
    let round = ocean.round(15);
    for path in &locked {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    if root_reads_everything {
        return;
    }
    assert_eq!(round.problems.len(), 2, "{:?}", round.problems);
    let copy = round.copy.unwrap();
    assert_eq!(unpacked(&copy, "agents/a/agent.toml"), b"a");
    assert_eq!(unpacked(&copy, "agents/b/agent.toml"), b"b");
    assert_eq!(unpacked(&copy, "sessions/chat.json"), b"two");
}

#[test]
fn a_name_that_cannot_be_used_does_not_stop_the_others() {
    let mut ocean = Ocean::new();
    let too_long = "n".repeat(254);
    ocean.write(&format!("agents/{too_long}"), "", -60);
    // Packed, the first one is called like the folder of the second.
    ocean.write("agents/notes", "", -60);
    ocean.write("agents/notes.gz/more/page", "", -60);
    for minutes in [0, 15, 30] {
        let chat = minutes.to_string();
        ocean.write("sessions/chat.json", &chat, minutes);
        let round = ocean.round(minutes);
        assert_eq!(round.problems.len(), 2, "{:?}", round.problems);
        let copy = round.copy.unwrap();
        assert_eq!(unpacked(&copy, "sessions/chat.json"), chat.as_bytes());
        assert_eq!(list(&copy).len(), 2);
    }
}

#[test]
fn of_two_items_with_one_place_the_copies_keep_the_first() {
    for (first, second) in [("notes", "notes.gz/page"), ("notes.gz/page", "notes")] {
        let mut ocean = Ocean::new();
        ocean.write(&format!("agents/{first}"), "first", -60);
        let copy = ocean.copy(0);
        ocean.write(&format!("agents/{second}"), "second", -60);
        for minutes in [15, 30] {
            let round = ocean.round(minutes);
            assert_eq!(round.copy.as_ref(), Some(&copy), "nothing can be added");
            assert_eq!(round.problems.len(), 1, "{:?}", round.problems);
            assert!(round.problems[0].starts_with(&format!("agents/{second}: ")));
        }
        ocean.write("ocean.toml", "", 40);
        let copy = ocean.round(45).copy.unwrap();
        assert_eq!(names(&copy.join("agents")), ["notes.gz"]);
        assert_eq!(unpacked(&copy, &format!("agents/{first}")), b"first");

        let gone = ocean.data("agents").join(first.split('/').next().unwrap());
        fs::remove_dir_all(&gone)
            .or_else(|_| fs::remove_file(&gone))
            .unwrap();
        let copy = ocean.copy(60);
        assert_eq!(unpacked(&copy, &format!("agents/{second}")), b"second");
    }
}

#[test]
fn a_round_that_ends_early_leaves_the_old_copies_and_nothing_else() {
    let mut ocean = Ocean::new();
    for chat in ["a", "b", "c"] {
        ocean.write(&format!("sessions/{chat}.json"), chat, -60);
    }
    ocean.copy(0);
    let before = ocean.root();
    ocean.write("sessions/a.json", "changed", 10);

    // Stopped at every point in turn, until one round gets to its end.
    let mut stops = 0;
    loop {
        let left = Cell::new(stops);
        let stop = || {
            left.set(left.get() - 1);
            left.get() < 0
        };
        if ocean.copies.round_at(at(15), false, &stop).is_ok() {
            break;
        }
        assert_eq!(ocean.root(), before, "stopped after {stops} steps");
        stops += 1;
    }
    assert!(stops > 3, "only {stops} chances to stop");
    assert_eq!(ocean.root().len(), before.len() + 1);

    // Data that is gone altogether is no reason to copy nothing.
    fs::remove_dir_all(ocean.data("")).unwrap();
    let before = ocean.root();
    let error = ocean.copies.round_at(at(30), false, &|| false).unwrap_err();
    assert_eq!(error.to_string(), "all of the data is gone");
    assert_eq!(ocean.root(), before);
}

#[test]
fn a_round_clears_what_a_killed_one_left() {
    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "one", -60);
    let left = ocean.copies.root.join(PARTIAL).join("copy/sessions");
    fs::create_dir_all(&left).unwrap();
    fs::write(left.join("b.json.gz"), "half").unwrap();
    let copy = ocean.copy(0);
    assert_eq!(list(&copy).len(), 1);
    assert_eq!(ocean.root().len(), 2);
    assert!(!packed(&copy, "sessions/b.json").exists());
}

#[test]
fn a_damaged_copy_is_followed_by_a_whole_one() {
    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "one", -60);
    ocean.write("sessions/b.json", "two", -60);
    let first = ocean.copy(0);
    fs::remove_file(packed(&first, "sessions/a.json")).unwrap();
    let second = ocean.copy(15);
    fs::write(second.join(LIST), "damaged").unwrap();
    for copy in [second, ocean.copy(30)] {
        assert_eq!(unpacked(&copy, "sessions/a.json"), b"one");
        assert_eq!(unpacked(&copy, "sessions/b.json"), b"two");
    }
    assert_eq!(ocean.root().len(), 4);
}

#[test]
fn a_round_waits_for_another_program() {
    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "one", -60);
    let other = lock(&ocean.copies.root, &|| false).unwrap();
    let polls = Cell::new(0);
    let stop = || {
        polls.set(polls.get() + 1);
        polls.get() > 2
    };
    let error = ocean.copies.round_at(at(0), false, &stop).unwrap_err();
    assert_eq!(
        error.to_string(),
        "stopped while another program was copying"
    );
    drop(other);
    ocean.copy(0);
}

#[test]
fn the_number_and_not_the_clock_says_which_copy_is_the_newest() {
    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "one", -60);
    let first = ocean.copy(0);
    ocean.write("sessions/a.json", "two", 10);
    // The clock was set back by a day.
    let second = ocean.copy(-24 * 60);
    assert_eq!(second.file_name().unwrap(), "000002-2026-02-28T12-00-00Z");
    ocean.write("sessions/a.json", "three", -23 * 60);
    let third = ocean.copy(-23 * 60 + 15);
    assert_eq!(third.file_name().unwrap(), "000003-2026-02-28T13-15-00Z");
    assert!(first.exists() && second.exists());
}

#[test]
fn old_copies_get_fewer_with_time() {
    let copy = |number, minutes| Finished {
        number,
        time: at(minutes),
        path: PathBuf::new(),
    };
    // Newest first, as `finished` gives them.
    let mut copies: Vec<Finished> = Vec::new();
    for number in 0..40 * 24 * 4 {
        copies.insert(0, copy(number, number as i64 * 15));
        let outdated = outdated(&copies);
        copies.retain(|copy| !outdated.contains(copy));
    }
    // The last one is from 11:45.
    let newest = copies[0].time;
    let ages: Vec<i64> = copies
        .iter()
        .map(|copy| (newest - copy.time).num_minutes())
        .collect();
    let recent = (0..=8).map(|n| n * 15);
    let hourly = (2..24).map(|n| n * 60);
    // The last of each day before is from 23:45.
    let daily = (0..13).map(|n| (12 + n * 24) * 60);
    let mut expected: Vec<i64> = recent.chain(hourly).chain(daily).collect();
    expected.sort_unstable();
    expected.dedup();
    assert_eq!(ages, expected);

    // After a year without Ocean, the hours and days before it still count.
    copies.insert(0, copy(u64::MAX, 400 * 24 * 60));
    let outdated = outdated(&copies);
    copies.retain(|copy| !outdated.contains(copy));
    assert_eq!(copies.len(), 1 + 23 + 11);
}

#[test]
fn the_newest_copy_and_what_is_no_copy_outlast_every_cutoff() {
    let mut ocean = Ocean::new();
    for minutes in [0, 15, 30] {
        ocean.write("sessions/a.json", &format!("at {minutes}"), minutes - 60);
        ocean.copy(minutes);
    }
    let root = &ocean.copies.root;
    // Somebody keeps holiday pictures here.
    fs::create_dir(root.join("2024-pictures")).unwrap();
    let names = || {
        let names = self::names(root).into_iter();
        names
            .filter(|name| !name.starts_with("last"))
            .collect::<Vec<_>>()
    };
    let copies = names();
    remove_before(root, at(-1), &|| false).unwrap();
    assert_eq!(names(), copies);
    remove_before(root, at(20), &|| true).unwrap();
    assert_eq!(names(), copies, "stopped");
    remove_before(root, at(20), &|| false).unwrap();
    assert_eq!(names(), [copies[2].as_str(), "2024-pictures"]);
    remove_before(root, at(9_000), &|| false).unwrap();
    assert_eq!(names(), [copies[2].as_str(), "2024-pictures"]);
    let left = unpacked(&root.join(&copies[2]), "sessions/a.json");
    assert_eq!(left, b"at 30");
    remove_before(&root.join("not/there"), at(0), &|| false).unwrap();
    assert!(!root.join("not").exists());
}

/// A room that is shared with other computers, and the keys for that.
fn shared_room(ocean: &Ocean) -> RoomKey {
    fs::create_dir_all(ocean.data("")).unwrap();
    let mut store = SqliteRoomStore::open(ocean.data(ROOMS_DATABASE)).unwrap();
    let room = RoomKey::new("shared");
    store.create(room.clone(), "Shared", None, at(0)).unwrap();
    let human = RoomParticipantKind::Human;
    let message = RoomMessageKind::Message;
    store
        .append_message(&room, "ada", human, message, "hello", at(0))
        .unwrap();
    store
        .install_room_credential(&room, "key-of-the-room", "ada")
        .unwrap();
    store
        .bind_room_agent(&room, "scout-1", "scout", "key-of-the-agent")
        .unwrap();
    store
        .get_or_insert_pending_redemption("code-of-the-invite", "first", "key-of-the-invite", at(0))
        .unwrap();
    let mut access = store.room_access(&room).unwrap();
    access.state = RoomAccessState::Live;
    store.replace_room_access(&room, &access).unwrap();
    room
}

const KEYS: [&str; 4] = [
    "key-of-the-room",
    "key-of-the-agent",
    "key-of-the-invite",
    "code-of-the-invite",
];

fn holds(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

#[test]
fn the_second_disk_gets_the_newest_copy_without_the_keys_of_rooms() {
    let mut ocean = Ocean::new();
    let disk = tempfile::tempdir().unwrap();
    let stop = || false;
    let written = ocean.copies.write_day(disk.path(), at(0), &stop).unwrap();
    assert_eq!(written, None, "there is no copy yet");

    let room = shared_room(&ocean);
    ocean.write("sessions/a.json", "one", -60);
    let copy = ocean.copy(0);
    let raw = unpacked(&copy, ROOMS_DATABASE);
    assert!(KEYS.iter().all(|key| holds(&raw, key)));

    let written = ocean.copies.write_day(disk.path(), at(0), &stop).unwrap();
    let tar = disk.path().join("ocean-2026-03-01.tar");
    assert_eq!(written.as_deref(), Some(&*tar));
    let sum = format!("{:x}", Sha256::digest(fs::read(&tar).unwrap()));
    assert_eq!(
        fs::read_to_string(disk.path().join("ocean-2026-03-01.tar.sha256")).unwrap(),
        format!("{sum}  ocean-2026-03-01.tar\n")
    );
    assert_eq!(names(disk.path()).len(), 2);
    #[cfg(unix)]
    assert_eq!(mode(&tar), 0o600);

    let folder = tempfile::tempdir().unwrap();
    tar::Archive::new(File::open(&tar).unwrap())
        .unpack(folder.path())
        .unwrap();
    let day = folder.path().join("ocean-2026-03-01");
    let files = list(&day);
    assert_eq!(files.len(), 2);
    for (name, entry) in &files {
        let bytes = unpacked(&day, name);
        assert_eq!(entry.size, bytes.len() as u64, "{name}");
        assert_eq!(entry.sha256, format!("{:x}", Sha256::digest(&bytes)));
        for key in KEYS {
            assert!(!holds(&bytes, key), "{name} holds {key}");
        }
    }
    assert_eq!(unpacked(&day, "sessions/a.json"), b"one");
    assert_eq!(
        unpacked(&copy, ROOMS_DATABASE),
        raw,
        "the copy is as it was"
    );

    // The room is there, says that it is not connected and takes a new invitation.
    let rooms = folder.path().join(ROOMS_DATABASE);
    fs::write(&rooms, unpacked(&day, ROOMS_DATABASE)).unwrap();
    let mut store = SqliteRoomStore::open(&rooms).unwrap();
    assert_eq!(store.transcript(&room, None).unwrap()[0].body, "hello");
    let access = store.room_access(&room).unwrap();
    assert_eq!(access.state, RoomAccessState::Recovering);
    store
        .get_or_insert_pending_redemption("another code", "second", "another key", at(0))
        .unwrap();
    store
        .promote_pending_redemption("second", &room, "another key", "ada")
        .unwrap();
    store
        .bind_room_agent(&room, "scout-1", "scout", "another agent key")
        .unwrap();
}

#[test]
fn no_other_column_of_the_rooms_database_looks_like_a_key() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(ROOMS_DATABASE);
    drop(SqliteRoomStore::open(&path).unwrap());
    let database = Connection::open(path).unwrap();
    let mut columns = database
        .prepare(
            "SELECT t.name || '.' || c.name
             FROM sqlite_schema t, pragma_table_info(t.name) c
             WHERE t.type = 'table' AND (c.name LIKE '%token%'
                OR c.name LIKE '%secret%' OR c.name LIKE '%password%'
                OR c.name LIKE '%credential%' OR c.name LIKE '%!_code' ESCAPE '!'
                OR c.name LIKE '%!_key' ESCAPE '!')
             ORDER BY 1",
        )
        .unwrap();
    let found: rusqlite::Result<Vec<String>> =
        columns.query_map([], |row| row.get(0)).unwrap().collect();
    assert_eq!(
        found.unwrap(),
        [
            "pending_redemptions.bearer_token",
            "pending_redemptions.invite_code",
            "room_federation.bearer_token",
            "room_member_bindings.registration_key",
            // The names of keys that are elsewhere.
            "room_profiles.credential_slots",
        ],
        "`remove_keys` must know a new column with keys"
    );
}

/// Whoever has the disk can put links on it.
#[cfg(unix)]
#[test]
fn a_link_on_the_second_disk_is_replaced_and_not_followed() {
    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "one", -60);
    ocean.copy(0);
    let disk = tempfile::tempdir().unwrap();
    let chat = ocean.data("sessions/a.json");
    let written = ["ocean-2026-03-01.tar", "ocean-2026-03-01.tar.sha256"];
    for name in [written[0], written[1], "ocean-unfinished"] {
        std::os::unix::fs::symlink(&chat, disk.path().join(name)).unwrap();
    }
    ocean
        .copies
        .write_day(disk.path(), at(0), &|| false)
        .unwrap();
    assert_eq!(fs::read(&chat).unwrap(), b"one");
    assert_eq!(names(disk.path()), written);
    for name in written {
        assert!(!disk.path().join(name).is_symlink(), "{name}");
    }
}

#[test]
fn the_second_disk_keeps_the_files_of_14_days() {
    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "one", -60);
    ocean.copy(0);
    let disk = tempfile::tempdir().unwrap();
    for other in ["ocean-2020-1-1.tar", "ocean-notes.tar", "photos.tar"] {
        fs::write(disk.path().join(other), "not a copy").unwrap();
    }
    let write = |day: i64| {
        let now = at(day * 24 * 60);
        ocean.copies.write_day(disk.path(), now, &|| false).unwrap()
    };
    for day in 0..20 {
        assert!(write(day).is_some());
    }
    let kept = (7..=20).map(|day| format!("ocean-2026-03-{day:02}.tar"));
    let mut expected: Vec<String> = kept
        .flat_map(|tar| [tar.clone(), format!("{tar}.sha256")])
        .chain(["ocean-2020-1-1.tar", "ocean-notes.tar", "photos.tar"].map(String::from))
        .collect();
    expected.sort();
    assert_eq!(names(disk.path()), expected);
}

#[test]
fn the_second_disk_may_be_gone_once_the_file_of_the_day_is_written() {
    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "one", -60);
    ocean.copy(0);
    let disk = tempfile::tempdir().unwrap();
    let folder = disk.path().to_owned();
    let now = Utc::now();
    ocean.copies.write_day(&folder, now, &|| false).unwrap();
    drop(disk);
    let write = |folder: &Path| ocean.copies.to_second_disk(folder, &|| false);
    assert_eq!(write(&folder).unwrap(), None);
    let new_setting = ocean.folder.path().join("backup");
    assert!(write(&new_setting).is_err());
}

#[test]
fn the_second_disk_must_be_there_and_be_another_one() {
    let mut ocean = Ocean::new();
    ocean.write("sessions/a.json", "one", -60);
    ocean.copy(0);
    let refusal = |folder: &Path| {
        let written = ocean.copies.to_second_disk(folder, &|| false);
        written.unwrap_err().to_string()
    };
    assert!(refusal(Path::new("backup")).ends_with("is not an absolute path"));
    let missing = ocean.folder.path().join("backup");
    assert!(refusal(&missing).ends_with("is not there. Is the disk connected?"));
    #[cfg(unix)]
    {
        fs::create_dir(&missing).unwrap();
        assert!(refusal(&missing).ends_with("Is the second disk connected?"));
        assert_eq!(names(&missing), [""; 0]);
    }
    #[cfg(target_os = "linux")]
    {
        let disk = tempfile::tempdir_in("/dev/shm").unwrap();
        let write = || ocean.copies.to_second_disk(disk.path(), &|| false).unwrap();
        assert!(write().unwrap().exists());
        assert_eq!(write(), None, "one a day");
    }
}

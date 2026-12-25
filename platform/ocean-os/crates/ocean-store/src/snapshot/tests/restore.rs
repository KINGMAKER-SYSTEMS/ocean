use crate::places::lock_data;

use super::super::restore::{refuse_unfinished_restore, unpack, Restore, Restored};
use super::*;

const EVERYTHING: [&str; 5] = [
    "agents",
    "observatory.db",
    "ocean.toml",
    "rooms.db",
    "sessions",
];

/// An Ocean with the word `old` in every item, and its copy.
fn copied() -> (Ocean, PathBuf) {
    let mut ocean = Ocean::new();
    write_all(&ocean, "old", -60);
    let copy = ocean.copy(0);
    (ocean, copy)
}

fn write_all(ocean: &Ocean, word: &str, minutes: i64) {
    ocean.write("agents/scout/agent.toml", word, minutes);
    ocean.write("sessions/work/a.json", word, minutes);
    ocean.write("ocean.toml", word, minutes);
    for name in ["rooms.db", "observatory.db"] {
        ocean.sql(
            name,
            &format!(
                "CREATE TABLE IF NOT EXISTS words (word); DELETE FROM words;
                 INSERT INTO words VALUES ('{word}');"
            ),
        );
    }
}

/// A connection that a killed daemon would have had: its last change is only in
/// the file beside the database.
fn change_without_a_checkpoint(ocean: &Ocean, word: &str) -> Connection {
    let database = Connection::open(ocean.data("rooms.db")).unwrap();
    database
        .execute_batch(&format!(
            "PRAGMA journal_mode = WAL; UPDATE words SET word = '{word}';"
        ))
        .unwrap();
    assert!(ocean.data("rooms.db-wal").metadata().unwrap().len() > 0);
    database
}

fn word(database: &Path) -> String {
    let database = Connection::open(database).unwrap();
    database
        .query_row("SELECT word FROM words", [], |row| row.get(0))
        .unwrap()
}

/// Checks that every item in `folder` has `expected` in it.
fn assert_all(folder: &Path, expected: &str) {
    let text = |name: &str| fs::read_to_string(folder.join(name)).unwrap();
    assert_eq!(text("agents/scout/agent.toml"), expected);
    assert_eq!(text("sessions/work/a.json"), expected);
    assert_eq!(text("ocean.toml"), expected);
    assert_eq!(word(&folder.join("rooms.db")), expected);
    assert_eq!(word(&folder.join("observatory.db")), expected);
}

fn put_back(ocean: &Ocean, name: &str) -> Result<Restored> {
    let places = Ocean::places(ocean.folder.path());
    let ready = Restore::new(&places)?.prepare(name)?;
    ready.put_back()
}

#[test]
fn a_restore_brings_back_the_copy_and_keeps_the_present_data() {
    let (ocean, copy) = copied();
    write_all(&ocean, "new", 10);
    ocean.write("sessions/work/b.json", "written after the copy", 10);
    ocean.write("auth.json", "a login", 10);
    let killed = change_without_a_checkpoint(&ocean, "newest");

    let restored = put_back(&ocean, "1").unwrap();
    assert_eq!(restored.copy, copy.file_name().unwrap().to_str().unwrap());
    assert_all(&ocean.data(""), "old");
    assert!(!ocean.data("sessions/work/b.json").exists());
    assert_eq!(fs::read(ocean.data("auth.json")).unwrap(), b"a login");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&ocean.data("rooms.db")), 0o600);
        assert_eq!(mode(&restored.replaced), 0o700);
    }

    let replaced = &restored.replaced;
    assert_eq!(
        replaced.parent().unwrap(),
        ocean.folder.path().join("state")
    );
    let kept = fs::read_to_string(replaced.join("sessions/work/b.json")).unwrap();
    assert_eq!(kept, "written after the copy");
    assert_eq!(word(&replaced.join("observatory.db")), "new");
    // Also what only stood beside the database.
    assert_eq!(word(&replaced.join("rooms.db")), "newest");
    drop(killed);

    // The next copy sees the data that was put back.
    let mut ocean = ocean;
    ocean.copies = Ocean::open(ocean.folder.path());
    ocean.copy(20);
    assert!(put_back(&ocean, "1").is_ok(), "a second restore");
}

#[test]
fn data_that_the_copy_does_not_have_stays() {
    let mut ocean = Ocean::new();
    ocean.write("ocean.toml", "old", -60);
    ocean.copy(0);
    ocean.write("ocean.toml", "new", 10);
    ocean.write("agents/scout/agent.toml", "made after the copy", 10);

    let places = Ocean::places(ocean.folder.path());
    let ready = Restore::new(&places).unwrap().prepare("1").unwrap();
    assert_eq!(ready.stays, ["agents", "sessions"]);
    assert_eq!(ready.items().len(), 1);
    ready.put_back().unwrap();
    assert_eq!(fs::read(ocean.data("ocean.toml")).unwrap(), b"old");
    assert!(ocean.data("agents/scout/agent.toml").exists());
}

#[test]
fn a_copy_is_unpacked_beside_the_data() {
    let (ocean, copy) = copied();
    write_all(&ocean, "new", 10);
    let places = Ocean::places(ocean.folder.path());
    // A daemon that runs does not matter.
    let _daemon = lock_data(&places.config).unwrap();

    let unpacked = unpack(&places, copy.file_name().unwrap().to_str().unwrap()).unwrap();
    assert_eq!(names(&unpacked), EVERYTHING);
    assert_all(&unpacked, "old");
    assert_all(&ocean.data(""), "new");
    let modified = |path: &Path| path.metadata().unwrap().modified().unwrap();
    assert_eq!(modified(&unpacked.join("ocean.toml")), at(-60).into());

    let error = unpack(&places, "1").unwrap_err().to_string();
    assert!(error.contains("already unpacked"), "{error}");
}

#[test]
fn a_copy_from_another_place_can_be_put_back() {
    let (ocean, copy) = copied();
    let elsewhere = ocean.folder.path().join("ocean-2026-03-01");
    fs::rename(&copy, &elsewhere).unwrap();
    write_all(&ocean, "new", 10);
    let error = put_back(&ocean, "1").unwrap_err().to_string();
    assert!(error.contains("there is no copy 1"), "{error}");
    put_back(&ocean, elsewhere.to_str().unwrap()).unwrap();
    assert_all(&ocean.data(""), "old");
}

/// Changes a copy and checks that it is refused for `reason`, and that nothing
/// has changed.
fn refused(change: impl FnOnce(&Path), reason: &str) {
    let (ocean, copy) = copied();
    write_all(&ocean, "new", 10);
    change(&copy);
    let error = format!("{:#}", put_back(&ocean, "1").unwrap_err());
    assert!(error.contains(reason), "{error}");
    assert_all(&ocean.data(""), "new");
    assert_eq!(ocean.root().len(), 2, "a copy and the last check");
}

#[test]
fn a_damaged_copy_is_refused() {
    let chat = "sessions/work/a.json";
    refused(
        |copy| {
            fs::remove_file(packed(copy, chat)).unwrap();
            let mut gzip = GzEncoder::new(
                File::create(packed(copy, chat)).unwrap(),
                Compression::default(),
            );
            gzip.write_all(b"odd").unwrap();
            gzip.finish().unwrap();
        },
        "sessions/work/a.json in the copy is damaged",
    );
    refused(
        |copy| {
            let path = packed(copy, "rooms.db");
            let mut bytes = fs::read(&path).unwrap();
            let middle = bytes.len() / 2;
            bytes[middle] ^= 1;
            fs::write(&path, bytes).unwrap();
        },
        "rooms.db",
    );
    refused(
        |copy| fs::remove_file(packed(copy, chat)).unwrap(),
        "reading sessions/work/a.json",
    );

    let (ocean, copy) = copied();
    fs::write(packed(&copy, chat), "not gzipped").unwrap();
    let places = Ocean::places(ocean.folder.path());
    assert!(unpack(&places, "1").is_err());
    assert!(
        !places.state.exists(),
        "half of a copy looks like a whole one"
    );
}

fn change_list(copy: &Path, change: impl FnOnce(&mut List)) {
    let mut list = Before::read(copy).unwrap().list;
    change(&mut list);
    fs::remove_file(copy.join(LIST)).unwrap();
    write_list(copy, &list).unwrap();
}

/// Gives `ocean.toml` in a copy another name.
fn rename(copy: &Path, to: &str) {
    change_list(copy, |list| {
        let entry = list.files.remove("ocean.toml").unwrap();
        list.files.insert(to.to_owned(), entry);
    });
    let to = packed(copy, to);
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::rename(packed(copy, "ocean.toml"), to).unwrap();
}

#[test]
fn a_copy_with_an_impossible_name_is_refused() {
    let out = "sessions/../out.toml";
    refused(|copy| rename(copy, out), "is not the name of a file");
}

/// Whoever goes back to an older Ocean needs the newest copies too.
#[test]
fn what_only_a_newer_ocean_knows_is_named_and_left_out() {
    let (ocean, copy) = copied();
    rename(&copy, "later.toml");
    ocean.write("later.toml", "present", 10);
    let places = Ocean::places(ocean.folder.path());
    let ready = Restore::new(&places).unwrap().prepare("1").unwrap();
    assert_eq!(ready.unknown, ["later.toml"]);
    assert!(ready.items().iter().all(|item| item.name != "later.toml"));
    ready.put_back().unwrap();
    assert_eq!(fs::read(ocean.data("later.toml")).unwrap(), b"present");
    assert!(put_back(&ocean, "1").is_ok(), "nothing is left in the way");
}

#[test]
fn a_restore_needs_a_stopped_daemon() {
    let (ocean, _) = copied();
    let _daemon = lock_data(&ocean.data("")).unwrap();
    let error = format!("{:#}", put_back(&ocean, "1").unwrap_err());
    assert!(error.contains("stop the daemon first"), "{error}");
}

/// Cuts a restore off after each of its moves.
#[test]
fn a_second_run_finishes_a_restore_that_was_cut_off() {
    let moves = [
        "agents",
        "sessions",
        "rooms.db",
        "rooms.db-wal",
        "rooms.db-shm",
        "observatory.db",
        "ocean.toml",
    ];
    for done in 0..=moves.len() {
        let (mut ocean, _) = copied();
        write_all(&ocean, "new", 10);
        let killed = change_without_a_checkpoint(&ocean, "newest");
        let places = Ocean::places(ocean.folder.path());
        let ready = Restore::new(&places).unwrap().prepare("1").unwrap();
        let replaced = ready.replaced().to_owned();
        drop(ready.commit().unwrap());

        private_folder(&replaced).unwrap();
        for (at, name) in moves[..done].iter().enumerate() {
            fs::rename(ocean.data(name), replaced.join(name)).unwrap();
            // The new item follows, but not after the last move.
            let last = at + 1 == done;
            let beside_follows = matches!(*name, "rooms.db" | "rooms.db-wal");
            if !last && !beside_follows {
                let name = name.trim_end_matches("-shm");
                let new = places.copies.join("restore/unpacked").join(name);
                fs::rename(new, ocean.data(name)).unwrap();
            }
        }

        let reason = "`ocean restore --use` finishes it";
        let error = refuse_unfinished_restore(&places.copies).unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
        let error = ocean.copies.round_at(at(20), true, &|| false).unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
        let error = put_back(&ocean, "1").unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");

        let restored = Restore::new(&places).unwrap().finish().unwrap();
        assert_eq!(restored.replaced, replaced);
        assert_all(&ocean.data(""), "old");
        assert_eq!(word(&replaced.join("rooms.db")), "newest", "after {done}");
        let text = fs::read_to_string(replaced.join("sessions/work/a.json"));
        assert_eq!(text.unwrap(), "new");
        assert!(!replaced.join("2").exists());
        drop(killed);
        refuse_unfinished_restore(&places.copies).unwrap();
    }
}

/// A program that does not know about restores can start between two runs.
#[test]
fn data_that_was_made_between_two_runs_stays_too() {
    let (ocean, _) = copied();
    write_all(&ocean, "new", 10);
    let places = Ocean::places(ocean.folder.path());
    let ready = Restore::new(&places).unwrap().prepare("1").unwrap();
    let replaced = ready.replaced().to_owned();
    drop(ready.commit().unwrap());
    private_folder(&replaced).unwrap();
    fs::rename(ocean.data("sessions"), replaced.join("sessions")).unwrap();
    ocean.write("sessions/work/c.json", "between", 15);

    Restore::new(&places).unwrap().finish().unwrap();
    assert_all(&ocean.data(""), "old");
    let between = fs::read_to_string(replaced.join("2/sessions/work/c.json"));
    assert_eq!(between.unwrap(), "between");
    let before = fs::read_to_string(replaced.join("sessions/work/a.json"));
    assert_eq!(before.unwrap(), "new");
}

#[cfg(target_os = "linux")]
#[test]
fn a_restore_does_not_start_when_an_item_is_on_another_disk() {
    let (ocean, _) = copied();
    write_all(&ocean, "new", 10);
    let other = tempfile::tempdir_in("/dev/shm").unwrap();
    let mut places = Ocean::places(ocean.folder.path());
    places.items[0].path = other.path().join("agents");
    let ready = Restore::new(&places).unwrap().prepare("1");
    let error = ready.err().unwrap().to_string();
    assert!(error.contains("is on another disk"), "{error}");
    assert_all(&ocean.data(""), "new");
}

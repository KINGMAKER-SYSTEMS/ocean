//! `restore` and `doctor` as a person runs them, on an Ocean in a temporary folder.
#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ocean_store::places::{lock_data, Places};
use ocean_store::snapshot::Copies;
use serde_json::Value;
use tempfile::TempDir;

struct Ocean(TempDir);

impl Ocean {
    /// An Ocean with the chat `old`, and one copy of it.
    fn copied() -> Self {
        let ocean = Self(tempfile::tempdir().unwrap());
        ocean.write("sessions/work/chat.json", "old");
        let places = ocean.places();
        let mut copies = Copies::new(places.copies, places.items, |_| false);
        copies.round(true, &|| false).unwrap().copy.unwrap();
        ocean
    }

    fn places(&self) -> Places {
        let state = self.0.path().join(".local/state/ocean");
        Places::new(&self.0.path().join("config"), &state).unwrap()
    }

    fn data(&self, name: &str) -> PathBuf {
        self.0.path().join("config").join(name)
    }

    fn write(&self, name: &str, content: &str) {
        let path = self.data(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn chat(&self) -> String {
        fs::read_to_string(self.data("sessions/work/chat.json")).unwrap()
    }

    /// Runs a command that finds no daemon and no internet, with `answer` typed.
    fn run(&self, args: &[&str], answer: &str) -> (Output, String) {
        let home = self.0.path();
        let mut ocean = Command::new(env!("CARGO_BIN_EXE_ocean-rs"))
            .args(["--url", "http://127.0.0.1:1"])
            .args(args)
            .env_clear()
            .env("HOME", home)
            .env("PATH", home.join("bin"))
            .env("OCEAN_CONFIG_DIR", self.data(""))
            .env("CLAUDE_CONFIG_DIR", home.join("claude"))
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .current_dir(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = ocean.stdin.take().unwrap();
        // A command that asks nothing may have closed it.
        let _ = stdin.write_all(answer.as_bytes());
        drop(stdin);
        let output = ocean.wait_with_output().unwrap();
        let text = [&output.stdout[..], &output.stderr[..]].concat();
        (output, String::from_utf8(text).unwrap())
    }

    /// The findings of `doctor --json`, and its exit code.
    fn doctor(&self) -> (Value, i32) {
        let (output, text) = self.run(&["doctor", "--json"], "");
        let findings = serde_json::from_slice(&output.stdout);
        (findings.expect(&text), output.status.code().unwrap())
    }
}

fn finding<'a>(doctor: &'a Value, check: &str) -> &'a Value {
    let mut all = doctor["checks"].as_array().unwrap().iter();
    all.find(|finding| finding["check"] == check).unwrap()
}

#[test]
fn restore_lists_unpacks_and_puts_back() {
    let ocean = Ocean::copied();
    ocean.write("sessions/work/chat.json", "new");
    let (_, list) = ocean.run(&["restore"], "");
    assert!(list.starts_with("000001-"), "{list}");
    assert!(list.contains("just now"), "{list}");

    let (output, text) = ocean.run(&["restore", "1"], "");
    assert!(output.status.success(), "{text}");
    let folder = Path::new(text.trim_end().split_once(" in ").unwrap().1);
    let unpacked = fs::read_to_string(folder.join("sessions/work/chat.json"));
    assert_eq!(unpacked.unwrap(), "old");
    assert_eq!(ocean.chat(), "new");

    let (output, text) = ocean.run(&["restore", "7"], "");
    assert!(!output.status.success());
    assert!(text.contains("there is no copy 7"), "{text}");
}

/// As when the command does not get the `OCEAN_CONFIG_DIR` of the daemon.
#[test]
fn restore_without_a_copy_names_the_folders_that_have_some() {
    let ocean = Ocean::copied();
    let copies = ocean.places().copies;
    let moved = copies.with_file_name("moved-0a1b2c3d");
    fs::rename(&copies, &moved).unwrap();
    fs::create_dir(copies.with_file_name("empty-0a1b2c3d")).unwrap();
    let (output, text) = ocean.run(&["restore"], "");
    assert!(output.status.success(), "{text}");
    assert!(text.contains("There is no copy in"), "{text}");
    assert!(
        text.ends_with(&format!("to see them:\n  {}\n", moved.display())),
        "{text}"
    );
}

#[test]
fn restore_asks_before_it_replaces_anything() {
    let ocean = Ocean::copied();
    ocean.write("sessions/work/chat.json", "new");
    ocean.write("member.toml", "id = 'ada'");
    for answer in ["", "no\n", "y\n"] {
        let (output, text) = ocean.run(&["restore", "1", "--use"], answer);
        assert!(output.status.success(), "{text}");
        assert!(text.contains("so it stays: member.toml"), "{text}");
        assert!(text.contains("Nothing has changed."), "{text}");
        assert_eq!(ocean.chat(), "new");
    }
    let (output, text) = ocean.run(&["restore", "1", "--use"], "yes\n");
    assert!(output.status.success(), "{text}");
    assert_eq!(ocean.chat(), "old");
    let line = text
        .lines()
        .find(|line| line.starts_with("The data from before"));
    let replaced = Path::new(line.unwrap().split_once(" in ").unwrap().1);
    let before = fs::read_to_string(replaced.join("sessions/work/chat.json"));
    assert_eq!(before.unwrap(), "new");
    assert!(text.contains("leaves out logins, keys, links"), "{text}");
}

#[test]
fn restore_refuses_while_a_daemon_runs() {
    let ocean = Ocean::copied();
    let _daemon = lock_data(&ocean.data("")).unwrap();
    let (output, text) = ocean.run(&["restore", "1", "--use"], "yes\n");
    assert!(!output.status.success());
    assert!(text.contains("stop the daemon first"), "{text}");
}

/// The owner was angry once: his disk was full, and nobody could say why.
#[test]
fn doctor_names_everything_that_takes_up_space() {
    let ocean = Ocean::copied();
    let home = ocean.0.path().canonicalize().unwrap();
    let two_megabytes = "x".repeat(2_000_000);
    ocean.write("sessions/work/long.json", &two_megabytes);
    for name in [
        ".local/state/ocean/undo/project.git/objects/pack",
        ".local/share/ocean-daemon/src/platform/ocean-os/target/release/ocean",
    ] {
        let path = home.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, &two_megabytes).unwrap();
    }
    let target = home.join(".local/share/ocean-daemon/src/platform/ocean-os/target");
    let tag = "Signature: 8a477f597d28d172789f06886806bc55";
    fs::write(target.join("CACHEDIR.TAG"), tag).unwrap();
    let (doctor, _) = ocean.doctor();
    let all = doctor["checks"].as_array().unwrap().iter();
    let spaces: Vec<_> = all
        .filter(|finding| finding["check"] == "space")
        .map(|finding| finding["message"].as_str().unwrap())
        .collect();
    assert!(
        spaces[0].ends_with(" for what Ocean deletes by itself, of 10.0 GB at most"),
        "{spaces:?}"
    );
    for (what, folder, by) in [
        ("chats", "config/sessions", "you, or OCEAN_SESSION_TTL_DAYS"),
        (
            "the undo record",
            ".local/state/ocean/undo",
            "Ocean, after 14 days",
        ),
        (
            "the build of the updater",
            ".local/share/ocean-daemon/src/platform/ocean-os/target",
            "Ocean, when the limit is reached",
        ),
    ] {
        let line = format!(
            "2.0 MB for {what}, in {}, deleted by {by}",
            home.join(folder).display()
        );
        assert!(spaces.contains(&line.as_str()), "{line} in {spaces:#?}");
    }
}

#[test]
fn doctor_names_what_is_wrong_and_shows_no_secret() {
    let ocean = Ocean::copied();
    let (doctor, code) = ocean.doctor();
    assert_eq!(code, 2, "no daemon answers: {doctor}");
    assert_eq!(doctor["status"], "fail");
    assert_eq!(finding(&doctor, "daemon")["status"], "fail");
    for check in ["updater", "copies", "settings", "databases", "jobs"] {
        assert_eq!(finding(&doctor, check)["status"], "ok", "{doctor}");
    }
    let logins = finding(&doctor, "logins");
    assert_eq!(logins["status"], "warn");
    assert!(logins["fix"].as_str().unwrap().contains("/login"));

    // A mistake switches off one thing, and is shown without its value.
    ocean.write(
        "ocean.toml",
        "[copies]\nsecond_disk = 5\n[mcp]\nsecret = 1\n",
    );
    let (doctor, _) = ocean.doctor();
    let all = doctor["checks"].as_array().unwrap().iter();
    let settings: Vec<_> = all
        .filter(|finding| finding["check"] == "settings")
        .map(|finding| ["status", "message", "fix"].map(|name| finding[name].as_str().unwrap()))
        .collect();
    let [[status, disk, fix], [_, other, other_fix]] = settings[..] else {
        panic!("{doctor}");
    };
    assert_eq!(status, "warn");
    assert!(disk.starts_with("copies, line 2: "), "{disk}");
    assert!(fix.ends_with("and restart the daemon"), "{fix}");
    assert!(other.starts_with("mcp, line 4: "), "{other}");
    assert!(other_fix.ends_with("the next turn reads it"), "{other_fix}");
    assert!(!other.contains("secret"), "{other}");

    // Everything breaks that can.
    let newer = rusqlite::Connection::open(ocean.data("rooms.db")).unwrap();
    newer.pragma_update(None, "user_version", 9).unwrap();
    ocean.write("ocean.toml", "[roles]\nfast = 'm'\nkey = hunter2-secret\n");
    ocean.write("auth.json", r#"{"glm": {"api_key": "hunter2-secret"}}"#);
    let update = ocean.0.path().join(".local/libexec/ocean-daemon/update");
    fs::create_dir_all(&update).unwrap();
    let state =
        r#"{"result": "error", "reason": "build-failed", "checked_at": "2026-01-01T00:00:00Z"}"#;
    fs::write(update.join("state.json"), state).unwrap();
    fs::remove_dir_all(ocean.places().copies).unwrap();

    let (doctor, _) = ocean.doctor();
    for (check, message) in [
        ("updater", "build-failed"),
        ("copies", "there is none"),
        ("settings", "ocean.toml, line 3"),
        ("databases", "rooms.db is from a newer Ocean (version 9"),
    ] {
        let finding = finding(&doctor, check);
        assert_eq!(finding["status"], "fail", "{doctor}");
        assert!(
            finding["message"].as_str().unwrap().contains(message),
            "{doctor}"
        );
        assert!(finding["fix"].is_string(), "{doctor}");
    }
    assert_eq!(finding(&doctor, "logins")["message"], "glm");
    let (_, text) = ocean.run(&["doctor"], "");
    assert!(!text.contains("hunter2-secret"), "{text}");
    assert!(!doctor.to_string().contains("hunter2-secret"), "{doctor}");
}

/// As a power cut in the middle of a write leaves a database: with a journal that
/// only a program that may write can roll back.
#[test]
fn doctor_does_not_advise_a_restore_for_a_database_that_the_daemon_repairs() {
    let ocean = Ocean::copied();
    let elsewhere = ocean.0.path().join("memory.sqlite");
    let memory = rusqlite::Connection::open(&elsewhere).unwrap();
    memory
        .execute_batch(
            "CREATE TABLE notes (text); INSERT INTO notes VALUES ('kept');
             PRAGMA cache_size = 1; BEGIN;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500)
             INSERT INTO notes SELECT hex(zeroblob(500)) FROM n;",
        )
        .unwrap();
    for end in ["", "-journal"] {
        let from = format!("{}{end}", elsewhere.display());
        fs::copy(from, ocean.data(&format!("memory.sqlite{end}"))).unwrap();
    }

    let (doctor, _) = ocean.doctor();
    let databases = finding(&doctor, "databases");
    assert_eq!(databases["status"], "warn", "{doctor}");
    let fix = databases["fix"].as_str().unwrap();
    assert!(fix.contains("start the daemon"), "{doctor}");

    let memory = rusqlite::Connection::open(ocean.data("memory.sqlite")).unwrap();
    let rows: i64 = memory
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
    let (doctor, _) = ocean.doctor();
    assert_eq!(finding(&doctor, "databases")["status"], "ok", "{doctor}");

    ocean.write("memory.sqlite", "not a database");
    let (doctor, _) = ocean.doctor();
    let databases = finding(&doctor, "databases");
    assert_eq!(databases["status"], "fail", "{doctor}");
    let fix = databases["fix"].as_str().unwrap();
    assert!(fix.contains("put back a copy"), "{doctor}");
}

/// A job whose program was removed, as the service manager of this system knows it.
#[test]
fn doctor_finds_a_job_without_a_program() {
    let ocean = Ocean::copied();
    let home = ocean.0.path();
    if cfg!(target_os = "macos") {
        let jobs = home.join("Library/LaunchAgents");
        fs::create_dir_all(&jobs).unwrap();
        let job = r#"<plist version="1.0"><dict><key>ProgramArguments</key><array>
            <string>/not/there</string></array></dict></plist>"#;
        fs::write(jobs.join("org.example.ocean-test.plist"), job).unwrap();
        fs::create_dir(home.join("bin")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/plutil", home.join("bin/plutil")).unwrap();
    } else {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir(home.join("bin")).unwrap();
        let systemctl = home.join("bin/systemctl");
        let script =
            "#!/bin/sh\necho Id=org.example.ocean-test\necho 'ExecStart={ path=/not/there ; }'\n";
        fs::write(&systemctl, script).unwrap();
        fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let (doctor, _) = ocean.doctor();
    let job = finding(&doctor, "jobs");
    assert_eq!(job["status"], "fail");
    let expected = "org.example.ocean-test starts /not/there, which is gone";
    assert_eq!(job["message"], expected);
}

#[test]
fn doctor_shows_what_the_walls_counted() {
    let ocean = Ocean::copied();
    let shown = |args: &[&str]| {
        let (output, text) = ocean.run(args, "");
        assert!(output.status.success(), "{text}");
        text
    };
    assert!(shown(&["doctor", "walls"]).contains("is off"));

    let settings = "[walls]\nfactory = \"record\"\n";
    ocean.write("ocean.toml", settings);
    let places = ocean.places();
    let folder = ocean_store::places::walls(&places.state, &places.config).unwrap();
    fs::create_dir_all(&folder).unwrap();
    // `new` is from a later Ocean.
    let record = r#"{"since": "2026-12-25T00:00:00Z", "until": "2026-12-25T01:00:00Z", "new": 1, "deeds":
        [{"what": "write", "program": "cargo", "whom": "~/.cargo/bin", "times": 3}]}"#;
    fs::write(folder.join("record.json"), record).unwrap();
    let text = shown(&["doctor", "walls"]);
    assert!(
        text.contains("3  write    cargo             ~/.cargo/bin\n"),
        "{text}"
    );
    let json: Value = serde_json::from_str(&shown(&["doctor", "walls", "--json"])).unwrap();
    assert_eq!(json["deeds"][0]["times"], 3);
}

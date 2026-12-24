//! Copies of a real Ocean's data: enough to bring its chats back, and no keys.
#![cfg(unix)]

mod soak;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use clap::Parser;
use serde_json::{json, Value};
use soak::*;
use tempfile::TempDir;

/// Puts a copy back by hand, as docs/OPERATIONS.md says.
fn put_back(copy: &Path, data: &Path) {
    for command in [
        Command::new("cp").arg("-Rp").args([copy, data]),
        Command::new("gunzip").arg("-r").arg(data),
    ] {
        assert!(command.status().unwrap().success(), "{command:?}");
    }
}

/// Set for a process of this test that runs `ocean restore <it> --use`.
const RESTORE: &str = "OCEAN_TEST_RESTORE";

/// Not a test of its own: what that process does.
#[test]
fn ocean_restore() {
    #[derive(Parser)]
    struct Ocean {
        #[command(subcommand)]
        command: ocean_cli::Command,
    }
    let Ok(copy) = std::env::var(RESTORE) else {
        return;
    };
    let ocean = Ocean::parse_from(["ocean", "restore", &copy, "--use"]);
    ocean_cli::run(ocean.command, "http://127.0.0.1:1", None, None).unwrap();
}

/// Runs `ocean restore <copy> --use` for the daemon of `env`, which is stopped.
fn restore(env: &FaultEnv<'_>, copy: &str) {
    let mut restore = env
        .daemon
        .beside(std::env::current_exe().unwrap())
        .args(["--exact", "ocean_restore", "--nocapture"])
        .env(RESTORE, copy.trim_end())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = restore.stdin.take().unwrap();
    stdin.write_all(b"yes\n").unwrap();
    let restored = restore.wait_with_output().unwrap();
    assert!(restored.status.success(), "{restored:?}");
    let said = String::from_utf8(restored.stdout).unwrap();
    assert!(said.contains("The data is from the copy 00000"), "{said}");
}

/// Copies the data while a turn waits for the model, loses all of it and puts
/// the copy back.
struct LostDataFault;

#[async_trait::async_trait(?Send)]
impl Fault for LostDataFault {
    fn kind(&self) -> FaultKind {
        FaultKind::Restart
    }
    fn mid_turn(&self) -> bool {
        true
    }
    async fn prepare(&self, env: &FaultEnv<'_>) {
        env.stub.reset_hits();
        env.stub.set(StubMode::Freeze);
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.wait_hits(1).await;
        let copied = env.daemon.beside(DAEMON).arg("--copy-now").output();
        let copied = copied.unwrap();
        assert!(copied.status.success(), "{copied:?}");
        env.daemon.kill();
        fs::remove_dir_all(env.state_dir.join("config")).unwrap();
        restore(env, &String::from_utf8(copied.stdout).unwrap());
        env.stub.set(StubMode::Normal);
        env.daemon.respawn().await;
    }
}

#[tokio::test]
async fn a_turn_that_ran_during_the_copy_finishes_after_a_restore() {
    let mut harness = Harness::start().await;
    let one_fault = Schedule::new(7, 2, 1);
    let lost_data = |_| Box::new(LostDataFault) as Box<dyn Fault>;
    let report = harness
        .run(&one_fault, Pacing::Instant, DEFAULT_DEADLINE, &lost_data)
        .await;
    let record = &report.faults[0];
    assert_eq!(record.outcome, FaultOutcome::Resumed, "{record:?}");
    assert_eq!(record.detail, "interrupted turn continued once");
    let history = harness.stub().last_history();
    assert_eq!(history[..2], ["soak-turn-1", "soak-turn-2"], "{history:?}");
}

/// Sends `text` as a turn, in `chat` or in a new one, and waits for its end.
/// Returns the chat.
async fn say(harness: &Harness, text: &str, chat: Option<&str>) -> String {
    let mut turn = json!({"prompt": text, "cwd": harness.root, "client_type": "test"});
    if let Some(chat) = chat {
        turn["session_id"] = json!(chat);
    }
    let (_, turn) = harness.post_turn(&turn).await;
    let chat = turn["session_id"].as_str().expect("a chat").to_owned();
    wait_until("the turn does not end", async || {
        let saved = harness.get(&format!("/v1/sessions/{chat}")).await;
        saved["session"]["last_turn_status"] == "completed"
    })
    .await;
    chat
}

/// The chats that the daemon lists, and those in which it finds `word`.
async fn listed_and_found(harness: &Harness, word: &str) -> (Vec<String>, Vec<String>) {
    let ids = |list: &Value, key: &str| {
        let list = list.as_array().expect("a list");
        let mut ids: Vec<_> = list
            .iter()
            .map(|chat| chat[key].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    };
    let list = harness.get("/v1/sessions").await;
    let found = format!("/v1/agent/history/search?q={word}");
    let found = harness.get(&found).await;
    (
        ids(&list["sessions"], "id"),
        ids(&found["hits"], "session_id"),
    )
}

/// `session-index.db` is not in a copy, and a restore leaves the present one
/// where it is, with what the replaced chats said.
#[tokio::test]
async fn the_list_and_the_search_show_the_restored_chats() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    let kept = say(&harness, "walnut", None).await;
    let copied = env.daemon.beside(DAEMON).arg("--copy-now").output();
    let copied = copied.unwrap();
    assert!(copied.status.success(), "{copied:?}");
    say(&harness, "hazelnut", Some(&kept)).await;
    let replaced = say(&harness, "hazelnut", None).await;
    // The index trusts the time of a file once that is two seconds old.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let mut both = vec![kept.clone(), replaced];
    both.sort();
    let before = listed_and_found(&harness, "hazelnut").await;
    assert_eq!(before, (both.clone(), both));

    env.daemon.kill();
    restore(&env, &String::from_utf8(copied.stdout).unwrap());
    let index = env.state_dir.join("config/session-index.db");
    assert!(index.exists(), "it was made before the restore");
    env.daemon.respawn().await;
    let kept = vec![kept];
    assert_eq!(
        listed_and_found(&harness, "hazelnut").await,
        (kept.clone(), vec![])
    );
    assert_eq!(
        listed_and_found(&harness, "walnut").await,
        (kept.clone(), kept)
    );
}

/// A home folder with an Ocean in it that does not run.
struct Ocean(TempDir);

impl Ocean {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn data(&self, name: &str) -> PathBuf {
        self.0.path().join("config").join(name)
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        let path = self.data(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn database(&self, name: &str, version: i64) {
        self.write(name, "");
        let database = rusqlite::Connection::open(self.data(name)).unwrap();
        database
            .pragma_update(None, "user_version", version)
            .unwrap();
    }

    /// Runs `program` as this Ocean's daemon would run, until it ends.
    fn run(&self, program: &mut Command) -> Output {
        let home = self.0.path();
        let mut daemon = program
            .env_clear()
            .env("HOME", home)
            .env("OCEAN_CONFIG_DIR", self.data(""))
            .env("OCEAN_BIND", "127.0.0.1:0")
            .env("OCEAN_UNSUPERVISED", "1")
            .env("GIT_CEILING_DIRECTORIES", home.parent().unwrap())
            .current_dir(home)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while daemon.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                daemon.kill().unwrap();
                panic!("the daemon runs on: {:?}", daemon.wait_with_output());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon.wait_with_output().unwrap()
    }

    fn copy_now(&self) -> PathBuf {
        let output = self.run(Command::new(DAEMON).arg("--copy-now"));
        assert!(output.status.success(), "{output:?}");
        let copy = String::from_utf8(output.stdout).unwrap();
        PathBuf::from(copy.trim_end())
    }
}

const DAEMON: &str = env!("CARGO_BIN_EXE_ocean-daemon");
const COPIES: &str = ".local/state/ocean/copies";

/// The names of all files below `folder`.
fn files(folder: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(next) = folders.pop() {
        for entry in fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path.strip_prefix(folder).unwrap();
                files.push(name.to_str().unwrap().to_owned());
            }
        }
    }
    files.sort();
    files
}

#[test]
fn a_copy_has_all_of_the_data_and_no_login_or_key() {
    let ocean = Ocean::new();
    let databases = ["memory.sqlite", "observatory.db", "rooms.db", "titles.db"];
    for name in databases {
        ocean.database(name, 1);
    }
    // The daemon makes these again.
    for name in [
        "session-index.db",
        "session-index.db-wal",
        "session-index.db-shm",
    ] {
        ocean.write(name, "what the chats say");
    }
    let data = [
        "agents/scout/agent.toml",
        "agents/scout/notes.gz",
        "artifacts/chat/output",
        "assistants/TUI/system.md",
        "devices.toml",
        "last_model",
        "member.toml",
        "ocean.toml",
        "permission_mode_pref",
        "projects.json",
        "room-attachments/room/picture",
        // The chats of a project in `/home/ada/shop.env`.
        "sessions/-home-ada-shop.env/chat.json",
        "sessions/work/chat.json",
        "skills/review/SKILL.md",
        "yolo_pref",
    ];
    for name in data {
        ocean.write(name, "content");
    }
    for name in [
        "agents/scout/.env",
        "agents/scout/.git/config",
        "agents/scout/auth.json",
        "agents/scout/mail.env",
        "assistants/TUI/.env",
        "auth.json",
        "chrome-profile/Default/Cookies",
        "codex-auth.json",
        "device-door.json",
        "extensions/mail/settings.json",
        "federation.env",
        "operator.key",
        "tools.env",
    ] {
        ocean.write(name, "a key");
    }

    let copy = ocean.copy_now();
    let restored = ocean.0.path().join("restored");
    put_back(&copy, &restored);
    let mut expected = [&databases[..], &data[..], &["list.json"]].concat();
    expected.sort();
    assert_eq!(files(&restored), expected);
    for name in data {
        assert_eq!(fs::read(restored.join(name)).unwrap(), b"content");
    }
    assert_eq!(ocean.copy_now(), copy, "nothing changed");
}

#[test]
fn a_database_from_a_newer_ocean_stops_the_start() {
    for name in ["memory.sqlite", "rooms.db", "titles.db"] {
        let ocean = Ocean::new();
        ocean.database(name, 2);
        let before = fs::read(ocean.data(name)).unwrap();
        let output = ocean.run(&mut Command::new(DAEMON));
        assert!(!output.status.success(), "{output:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        let reason = format!("{name} is from a newer Ocean (version 2, this one reads up to 1)");
        assert!(error.contains(&reason), "{error}");
        assert_eq!(fs::read(ocean.data(name)).unwrap(), before, "{name}");
    }
}

/// Half of the data would be from the copy and half from before.
#[test]
fn nothing_starts_in_the_middle_of_a_restore() {
    let ocean = Ocean::new();
    ocean.write("ocean.toml", "");
    let copies = ocean.copy_now().parent().unwrap().to_owned();
    fs::create_dir(copies.join("restore")).unwrap();
    for args in [&[][..], &["--copy-now"]] {
        let output = ocean.run(Command::new(DAEMON).args(args));
        assert!(!output.status.success(), "{output:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("a restore was interrupted"), "{error}");
        // The restore still has to put the chats there.
        assert!(!ocean.data("sessions").exists());
    }

    // As a supervisor starts it, which gives it a file for its output. Without
    // `launchctl`, a daemon that this computer runs anyway does not matter.
    let given = ocean.0.path().join("given.log");
    let supervised = r#"unset OCEAN_UNSUPERVISED; export PATH=/none; exec "$0" >"$1" 2>&1"#;
    let output = ocean.run(
        Command::new("sh")
            .args(["-c", supervised, DAEMON])
            .arg(&given),
    );
    assert!(!output.status.success(), "{output:?}");
    let said = fs::read_to_string(given).unwrap();
    assert!(said.contains("a restore was interrupted"), "{said}");
    let state = ocean.0.path().join(".local/state/ocean");
    assert!(!state.join("logs").exists(), "a log beside that file");
    assert!(!ocean.data("sessions").exists());
}

/// The limit on the size of a file makes a write fail in the middle, as a full
/// disk does.
#[test]
fn a_copy_that_cannot_be_written_leaves_only_the_others() {
    let ocean = Ocean::new();
    ocean.write("sessions/work/a.json", "one");
    let first = ocean.copy_now();
    let copies = first.parent().unwrap();
    let before = files(copies);

    // gzip cannot make this smaller.
    let random = std::iter::repeat_with(|| uuid::Uuid::new_v4().into_bytes());
    let large: Vec<u8> = random.take(100_000).flatten().collect();
    ocean.write("sessions/work/b.json", large);
    let limited = r#"trap '' XFSZ; ulimit -f 200; exec "$0" --copy-now"#;
    let output = ocean.run(Command::new("sh").args(["-c", limited, DAEMON]));
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("sessions/work/b.json.gz"), "{error}");
    assert_eq!(files(copies), before);

    assert_ne!(ocean.copy_now(), first);
}

/// A daemon that finds `second_disk` in its settings when it starts, and a file
/// with the name `agent` among its agents.
async fn start_with(second_disk: &Path, agent: &str) -> Harness {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    env.daemon.kill();
    // After a copy made by a slow start, the next one would be 15 minutes away.
    let _ = fs::remove_dir_all(env.state_dir.join(COPIES));
    let data = env.state_dir.join("config");
    let settings = format!("[copies]\nsecond_disk = {second_disk:?}\n");
    fs::write(data.join("ocean.toml"), settings).unwrap();
    fs::create_dir_all(data.join("agents")).unwrap();
    fs::write(data.join("agents").join(agent), "").unwrap();
    env.daemon.respawn().await;
    harness
}

async fn wait_until(what: &str, done: impl AsyncFn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn a_running_daemon_makes_copies_and_reports_what_it_could_not_do() {
    // With `.gz` this name is too long.
    let harness = start_with(Path::new("/not/connected"), &"n".repeat(254)).await;
    let env = harness.fault_env();
    assert_eq!(env.daemon.health().await["problems"], json!([]));
    wait_until("the problems are not reported", async || {
        let problems = &env.daemon.health().await["problems"];
        *problems == json!(["copy-failed", "second-disk-failed"])
    })
    .await;

    let copies = files(&env.state_dir.join(COPIES));
    for name in [
        "/last-check",
        "/rooms.db.gz",
        "/ocean.toml.gz",
        "/list.json.gz",
    ] {
        let found = copies.iter().filter(|file| file.ends_with(name)).count();
        assert_eq!(found, 1, "{name} in {copies:?}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_running_daemon_writes_to_the_second_disk() {
    let disk = tempfile::tempdir_in("/dev/shm").unwrap();
    let harness = start_with(disk.path(), "agent.toml").await;
    wait_until("nothing is on the second disk", async || {
        let files = files(disk.path());
        files.len() == 2 && files[1] == format!("{}.sha256", files[0])
    })
    .await;
    let health = harness.fault_env().daemon.health().await;
    assert_eq!(health["problems"], json!([]));
}

//! What the real `ocean-daemon` program records of its turns, and how it takes
//! them back. The turns run a stub in place of an outside program, so no model is
//! called.
#![cfg(unix)]

use std::{
    io::Write,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use ocean_runtime::undo::{RecordedCall, UndoStore};
use serde_json::{json, Value};
use uuid::Uuid;

/// Stands for `cursor-agent`, which reads the prompt from its input.
const PROGRAM: &str = r#"#!/bin/sh
case "$(cat)" in
    *"and then wait"*)
        echo changed >> a.txt
        touch waiting
        while [ -e waiting ]; do sleep 0.1; done ;;
    *) echo changed >> a.txt ;;
esac
echo '{"type":"result","is_error":false,"result":"done"}'
"#;

struct Daemon {
    program: Child,
    base: String,
    client: reqwest::Client,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

impl Daemon {
    async fn start(home: &Path) -> Self {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = free.local_addr().unwrap().to_string();
        drop(free);
        let member = format!("fixture-{}", Uuid::new_v4());
        let path = std::env::var("PATH").unwrap();
        let program = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"))
            .env_clear()
            .env("PATH", format!("{}:{path}", home.join("bin").display()))
            .env("HOME", home)
            .env("OCEAN_CONFIG_DIR", home.join("config"))
            .env("OCEAN_AUTH_FILE", home.join("auth.json"))
            .env("OCEAN_CODEX_AUTH_FILE", home.join("codex-auth.json"))
            .env("CLAUDE_CONFIG_DIR", home.join("claude"))
            .env("OCEAN_MEMBER_ID", &member)
            .env("OCEAN_BIND", &address)
            .env("OCEAN_UNSUPERVISED", "1")
            .env("OCEAN_LONGHOUSE_MODE", "disabled")
            .env("OCEAN_MODEL", "cursor/auto")
            .env("OCEAN_PROVIDER_FALLBACK", "cursor/auto")
            .env("OCEAN_YOLO", "1")
            // Would lead Git away from the project.
            .env("GIT_DIR", home.join("elsewhere"))
            .current_dir(home)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let daemon = Self {
            program,
            base: format!("http://{address}"),
            client,
        };
        let identity = wait_for("the daemon", async || daemon.get("identity").await).await;
        assert_eq!(identity["member_id"], member, "not this test's daemon");
        daemon
    }

    async fn get(&self, path: &str) -> Option<Value> {
        let answer = self.client.get(format!("{}/v1/{path}", self.base));
        answer.send().await.ok()?.json().await.ok()
    }

    async fn undo(&self, chat: Uuid, request: Value) -> (u16, Value) {
        let undo = format!("{}/v1/sessions/{chat}/undo", self.base);
        let answer = self.client.post(undo).json(&request).send().await.unwrap();
        (answer.status().as_u16(), answer.json().await.unwrap())
    }

    /// Starts a turn. Returns the ids of its chat and of the turn.
    async fn start_turn(&self, cwd: &Path, client: &str, prompt: &str) -> (Uuid, Uuid) {
        let turn = json!({"prompt": prompt, "cwd": cwd, "client_type": client});
        let turns = self.client.post(format!("{}/v1/agent/turns", self.base));
        let turn = turns.json(&turn).send().await.unwrap();
        let turn: Value = turn.json().await.unwrap();
        assert_eq!(turn["ok"], true, "{turn}");
        let id = |name: &str| turn[name].as_str().unwrap().parse().unwrap();
        (id("session_id"), id("turn_id"))
    }

    /// Runs a turn to its end.
    async fn turn(&self, cwd: &Path, client: &str, prompt: &str) -> (Uuid, Uuid) {
        let (chat, turn) = self.start_turn(cwd, client, prompt).await;
        let path = format!("sessions/{chat}");
        let status = wait_for("the end of a turn", async || {
            let chat = self.get(&path).await?;
            let status = chat["session"]["last_turn_status"].as_str()?;
            (status != "running").then(|| status.to_string())
        });
        assert_eq!(status.await, "completed");
        (chat, turn)
    }
}

/// Asks until there is an answer.
async fn wait_for<T>(what: &str, ask: impl AsyncFn() -> Option<T>) -> T {
    let answer = async {
        loop {
            if let Some(answer) = ask().await {
                return answer;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let answer = tokio::time::timeout(Duration::from_secs(60), answer).await;
    answer.unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// The first call of a chat, once it is complete, and the files it changed.
async fn first_call(store: &UndoStore, chat: Uuid) -> (RecordedCall, Vec<String>) {
    let call = wait_for("a recorded call", async || {
        let calls = store.calls(chat).await.unwrap();
        calls.into_iter().next().filter(RecordedCall::has_ended)
    });
    let call = call.await;
    let changes = call.changes().await.unwrap();
    let files = changes.into_iter().map(|change| change.path).collect();
    (call, files)
}

/// Puts the stub, a project and the folders of a daemon into `folder`. Returns the
/// home and the project.
fn set_up(folder: &Path) -> (PathBuf, PathBuf) {
    let home = folder.canonicalize().unwrap();
    for name in ["bin", "config", "project"] {
        std::fs::create_dir(home.join(name)).unwrap();
    }
    // Written by another process: a program that this one starts meanwhile could
    // hold the file open, and then it would not run.
    let mut install = Command::new("sh")
        .args(["-ec", "cat > cursor-agent; chmod +x cursor-agent"])
        .current_dir(home.join("bin"))
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = install.stdin.take().unwrap();
    input.write_all(PROGRAM.as_bytes()).unwrap();
    drop(input);
    assert!(install.wait().unwrap().success());
    let project = home.join("project");
    let mut git = Command::new("git");
    let git = git.args(["init", "-q"]).current_dir(&project);
    assert!(git.env("HOME", &home).status().unwrap().success());
    (home, project)
}

#[tokio::test]
async fn a_turn_is_listed_planned_and_taken_back() {
    let folder = tempfile::tempdir().unwrap();
    let (home, project) = set_up(folder.path());
    let daemon = Daemon::start(&home).await;
    let (chat, turn) = daemon.turn(&project, "tui", "change a file").await;
    let list = format!("sessions/{chat}/changes");
    let listed = daemon.get(&list).await.unwrap();
    assert_eq!(listed["ok"], true, "{listed}");
    assert_eq!(listed["turns"][0]["turn_id"], json!(turn));
    assert_eq!(listed["turns"][0]["prompt"], "change a file");
    let created = json!([{"path": "a.txt", "change": "created"}]);
    assert_eq!(listed["turns"][0]["files"], created);

    let (status, plan) = daemon.undo(chat, json!({"turns": [turn]})).await;
    assert_eq!(status, 200, "{plan}");
    let delete = json!([{"path": "a.txt", "action": "delete"}]);
    assert_eq!(plan["files"], delete);
    let act = json!({"turns": [turn], "digest": plan["digest"]});
    let file = project.join("a.txt");
    std::fs::write(&file, "changed\nby hand\n").unwrap();
    let (status, refused) = daemon.undo(chat, act.clone()).await;
    assert_eq!((status, &refused["ok"]), (409, &json!(false)), "{refused}");
    let kept = std::fs::read_to_string(&file).unwrap();
    assert_eq!(kept, "changed\nby hand\n");
    std::fs::write(&file, "changed\n").unwrap();
    let (status, done) = daemon.undo(chat, act.clone()).await;
    assert_eq!((status, &done["files"]), (200, &delete), "{done}");
    assert!(done["undo_turn_id"].is_string());
    assert!(!file.exists());
    let listed = daemon.get(&list).await.unwrap();
    assert_eq!(listed["turns"][0]["undoes"], json!([turn]));
    assert_eq!(listed["turns"][1]["taken_back"], true);

    let (status, refused) = daemon.undo(Uuid::new_v4(), act).await;
    assert_eq!(status, 404, "{refused}");
    let (other, turn) = daemon.turn(&project, "factory", "change a file").await;
    let (status, refused) = daemon.undo(other, json!({"turns": [turn]})).await;
    assert_eq!(status, 404, "{refused}");
    let listed = daemon.get(&format!("sessions/{other}/changes")).await;
    assert!(listed.unwrap()["off"].is_string());

    // Not while the chat still works.
    let prompt = "change a file and then wait";
    let (chat, turn) = daemon.start_turn(&project, "tui", prompt).await;
    let waiting = project.join("waiting");
    wait_for("the program", async || waiting.exists().then_some(())).await;
    let (status, refused) = daemon.undo(chat, json!({"turns": [turn]})).await;
    assert_eq!(status, 409, "{refused}");
    std::fs::remove_file(waiting).unwrap();
}

#[tokio::test]
async fn the_daemon_records_turns_and_ends_the_call_that_a_crash_left_open() {
    let folder = tempfile::tempdir().unwrap();
    let (home, project) = set_up(folder.path());
    let folder = home.join(".local/state/ocean/undo");
    let store = UndoStore::open(&folder, &home, &[home.join("config")]).unwrap();

    let mut daemon = Daemon::start(&home).await;
    let (chat, turn) = daemon.turn(&project, "tui", "change a file").await;
    let (call, files) = first_call(&store, chat).await;
    assert_eq!((call.turn, &call.record.tool[..]), (turn, "cursor"));
    assert_eq!(call.record.unsure, None);
    assert_eq!(files, ["a.txt"]);

    // Factory worktrees are thrown away. The call would be there by now.
    let (chat, _) = daemon.turn(&project, "factory", "change a file").await;
    assert_eq!(store.calls(chat).await.unwrap().len(), 0);

    let prompt = "change a file and then wait";
    let (chat, turn) = daemon.start_turn(&project, "tui", prompt).await;
    let waiting = project.join("waiting");
    wait_for("the program", async || waiting.exists().then_some(())).await;
    daemon.program.kill().unwrap();
    daemon.program.wait().unwrap();
    assert!(!store.calls(chat).await.unwrap()[0].has_ended());

    let _daemon = Daemon::start(&home).await;
    let (call, files) = first_call(&store, chat).await;
    assert_eq!(call.turn, turn);
    assert!(call.record.unsure.is_some());
    assert_eq!(files, ["a.txt", "waiting"]);
}

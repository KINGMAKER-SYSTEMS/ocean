//! Commands that outlive the real `ocean-daemon`: killed, stopped and started again
//! while they run.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    collections::HashSet,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use axum::{
    extract::State,
    http::{header::CONTENT_TYPE, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use fixture_daemon::{fixture_root, start, Daemon};
use ocean_runtime::jobs::Folder;
use serde_json::{json, Value};
use tokio::time::{sleep, timeout};

/// A model that makes the calls which a prompt lists after `RUN`, once, and has
/// nothing else to say. A call is a command, unless it says `what` to wait for.
#[derive(Default)]
struct Model {
    ran: HashSet<String>,
    calls: usize,
    /// The messages of the latest request.
    asked: Vec<Value>,
    /// Whether it never answers when Ocean wakes the chat.
    ignores_wakes: bool,
}

type SharedModel = Arc<Mutex<Model>>;

async fn answer(State(model): State<SharedModel>, Json(request): Json<Value>) -> impl IntoResponse {
    let Some(body) = reply(&mut model.lock().unwrap(), &request) else {
        return std::future::pending().await;
    };
    ([(CONTENT_TYPE, "text/event-stream")], body)
}

fn reply(model: &mut Model, request: &Value) -> Option<String> {
    let messages = request["messages"].as_array().unwrap().clone();
    // Ocean asks for a title too, without tools.
    let is_turn = request["tools"].is_array();
    let last = messages.last().unwrap().clone();
    if is_turn {
        model.asked = messages;
    }
    let text = last["content"].to_string();
    if is_turn && model.ignores_wakes && text.contains(ocean_core::wake::MARKER) {
        return None;
    }
    let commands = text.split_once("RUN").map(|(_, commands)| commands);
    // The prompt that goes on with a turn after a restart quotes the first one.
    let quotes = text.contains(ocean_core::CONTINUATION_MARKER);
    let is_new = is_turn && last["role"] == "user" && !quotes;
    let commands = commands.filter(|_| is_new).map(|commands| {
        // The request is JSON in JSON.
        let end = commands.find("END").unwrap();
        commands[..end].replace("\\\"", "\"").replace("\\\\", "\\")
    });
    let choice = match commands {
        Some(commands) if model.ran.insert(commands.clone()) => {
            let commands: Vec<Value> = serde_json::from_str(&commands).unwrap();
            let calls = commands.into_iter().enumerate().map(|(index, arguments)| {
                model.calls += 1;
                let waits = arguments["what"].is_string();
                let name = if waits { "wait_for" } else { "bash" };
                let function = json!({"name": name, "arguments": arguments.to_string()});
                let id = format!("call-{}", model.calls);
                json!({"index": index, "id": id, "type": "function", "function": function})
            });
            let calls: Vec<_> = calls.collect();
            json!({"delta": {"tool_calls": calls}, "finish_reason": "tool_calls"})
        }
        _ => json!({"delta": {"content": "done"}, "finish_reason": "stop"}),
    };
    let body = json!({ "choices": [choice] });
    Some(format!("data: {body}\n\ndata: [DONE]\n\n"))
}

struct Fixture {
    root: PathBuf,
    model: SharedModel,
    upstream: String,
    _dir: tempfile::TempDir,
}

/// Whatever a test does, no command outlives it.
impl Drop for Fixture {
    fn drop(&mut self) {
        for path in folders(&self.root.join(".local/state/ocean/jobs"), 2) {
            let folder = Folder::at(path);
            let _ = folder.stop();
            let _ = folder.wait();
        }
    }
}

fn folders(path: &Path, depth: usize) -> Vec<PathBuf> {
    if depth == 0 {
        return vec![path.to_owned()];
    }
    let entries = std::fs::read_dir(path).into_iter().flatten().flatten();
    entries
        .flat_map(|entry| folders(&entry.path(), depth - 1))
        .collect()
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = fixture_root(&dir);
        let model = SharedModel::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = format!("http://{}/v1", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v1/chat/completions", post(answer))
            .with_state(model.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            root,
            model,
            upstream,
            _dir: dir,
        }
    }

    /// The programs of a test come before those of this computer.
    fn path(&self) -> OsString {
        let own = [self.root.join("programs")];
        let rest = std::env::var_os("PATH").unwrap_or_default();
        std::env::join_paths(own.into_iter().chain(std::env::split_paths(&rest))).unwrap()
    }

    async fn daemon(&self) -> Daemon {
        start(&self.root, |command| {
            command
                .env("OCEAN_MODEL", "glm/glm-5.4")
                .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
                .env("OCEAN_GLM_API_KEY", "fixture-key")
                .env("OCEAN_GLM_BASE_URL", &self.upstream)
                .env("OCEAN_YOLO", "1")
                .env("PATH", self.path())
                .env("OCEAN_LONGHOUSE_PREPARE", "0")
                .env("OCEAN_SHUTDOWN_GRACE_SECS", "1");
        })
        .await
    }

    /// Everything that the model was sent last.
    fn asked(&self) -> String {
        Value::from(self.model.lock().unwrap().asked.clone()).to_string()
    }

    /// Wait until the chat has gone on by itself and the model knows these words.
    async fn hears(&self, daemon: &Daemon, chat: &str, words: &[String]) -> String {
        wait_for("a wake", async || {
            let asked = self.asked();
            let is_over = status(daemon, chat).await == "completed";
            (is_over && words.iter().all(|words| asked.contains(words))).then_some(asked)
        })
        .await
    }

    async fn line(&self, file: &str) -> String {
        let path = self.root.join(file);
        wait_for("a line", async || {
            let text = std::fs::read_to_string(&path).ok()?;
            text.strip_suffix('\n').map(str::to_owned)
        })
        .await
    }
}

async fn wait_for<T>(what: &str, ask: impl AsyncFn() -> Option<T>) -> T {
    let answer = async {
        loop {
            if let Some(answer) = ask().await {
                return answer;
            }
            sleep(Duration::from_millis(50)).await;
        }
    };
    let answer = timeout(Duration::from_secs(60), answer).await;
    answer.unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

fn is_alive(pid: &str) -> bool {
    // SAFETY: signal 0 is only a question.
    unsafe { libc::kill(pid.parse().unwrap(), 0) == 0 }
}

async fn send(daemon: &Daemon, path: &str, body: Value) -> Value {
    let request = daemon.client.post(format!("{}{path}", daemon.base));
    let answer = request.json(&body).send().await.unwrap();
    let answer: Value = answer.json().await.unwrap();
    assert_eq!(answer["ok"], true, "{path}: {answer}");
    answer
}

/// Start a turn of the terminal that runs these commands. Returns its chat and id.
async fn start_turn(
    daemon: &Daemon,
    root: &Path,
    chat: Option<&str>,
    commands: Value,
) -> (String, String) {
    let turn = json!({
        "prompt": format!("RUN{commands}END"),
        "cwd": root,
        "client_type": "tui",
        "session_id": chat,
    });
    let turn = send(daemon, "/v1/agent/turns", turn).await;
    let id = |name: &str| turn[name].as_str().unwrap().to_owned();
    (id("session_id"), id("turn_id"))
}

async fn status(daemon: &Daemon, chat: &str) -> String {
    let session = daemon.get(&format!("/v1/sessions/{chat}")).await.unwrap();
    let status = session["session"]["last_turn_status"].as_str();
    status.unwrap_or_default().to_owned()
}

async fn wait_until_completed(daemon: &Daemon, chat: &str) {
    wait_for("the end of a turn", async || {
        (status(daemon, chat).await == "completed").then_some(())
    })
    .await;
}

async fn jobs_in(daemon: &Daemon, chat: &str, state: &str) -> usize {
    let jobs = daemon.get(&format!("/v1/jobs?session_id={chat}")).await;
    let jobs = jobs.unwrap()["jobs"].as_array().unwrap().clone();
    jobs.iter().filter(|job| job["state"] == state).count()
}

#[tokio::test]
async fn fifty_results_survive_a_kill_and_each_comes_once() {
    let fixture = Fixture::new().await;
    let daemon = fixture.daemon().await;
    // What a command prints is not in its text.
    let command = |number| format!("sleep 4; echo $((1000 + {number}))-printed");
    let commands: Vec<_> = (0..50)
        .map(|number| json!({"command": command(number), "background": true}))
        .collect();
    let (chat, _) = start_turn(&daemon, &fixture.root, None, commands.into()).await;
    wait_until_completed(&daemon, &chat).await;
    assert!(jobs_in(&daemon, &chat, "running").await > 0);
    // SIGKILL.
    drop(daemon);

    let daemon = fixture.daemon().await;
    let printed: Vec<_> = (0..50)
        .map(|number| format!("{}-printed", 1000 + number))
        .collect();
    let once = |asked: String| {
        for printed in &printed {
            assert_eq!(asked.matches(printed).count(), 1, "{printed}: {asked}");
        }
    };
    once(fixture.hears(&daemon, &chat, &printed).await);
    assert_eq!(jobs_in(&daemon, &chat, "ended").await, 50);

    // Neither another turn nor another daemon tells them again.
    drop(daemon);
    let daemon = fixture.daemon().await;
    let again = json!([{"command": "true"}]);
    start_turn(&daemon, &fixture.root, Some(&chat), again).await;
    wait_until_completed(&daemon, &chat).await;
    once(fixture.asked());
}

/// A killed daemon goes on with the turn by itself. Its model must not start the
/// command a second time beside the first.
#[tokio::test]
async fn a_command_that_a_restart_cuts_off_goes_on_and_its_turn_knows() {
    for kill in [true, false] {
        let fixture = Fixture::new().await;
        let mut daemon = fixture.daemon().await;
        let command =
            "echo $$ > pid; until [ -e go ]; do sleep 0.1; done; echo $((40 + 2))-printed";
        let commands = json!([{ "command": command }]);
        let (chat, _) = start_turn(&daemon, &fixture.root, None, commands).await;
        let pid = fixture.line("pid").await;
        if !kill {
            daemon.stop().await;
        }
        drop(daemon);
        assert!(is_alive(&pid), "kill: {kill}");

        let daemon = fixture.daemon().await;
        if !kill {
            // Shutdown has ended the turn, so a person has to go on.
            start_turn(&daemon, &fixture.root, Some(&chat), json!([])).await;
        }
        wait_until_completed(&daemon, &chat).await;
        let asked = fixture.asked();
        assert!(asked.contains("do not start them again"), "{asked}");
        assert!(asked.contains("- job 1: `echo $$ > pid;"), "{asked}");
        std::fs::write(fixture.root.join("go"), "").unwrap();
        let printed = ["42-printed".to_owned()];
        let asked = fixture.hears(&daemon, &chat, &printed).await;
        assert_eq!(asked.matches("42-printed").count(), 1, "{asked}");
        assert_eq!(asked.matches("do not start them again").count(), 1);
    }
}

#[tokio::test]
async fn a_message_is_read_while_a_command_runs_and_stop_comes_in_two_steps() {
    let fixture = Fixture::new().await;
    let daemon = fixture.daemon().await;
    let commands = json!([{"command": "echo $$ > pid; sleep 60"}]);
    let (chat, _) = start_turn(&daemon, &fixture.root, None, commands).await;
    let first = fixture.line("pid").await;
    let begin = Instant::now();
    let steer = format!("/v1/agent/sessions/{chat}/steer");
    send(&daemon, &steer, json!({"text": "how is it going?"})).await;
    wait_until_completed(&daemon, &chat).await;
    assert!(fixture.asked().contains("how is it going?"));
    let took = begin.elapsed();
    assert!(
        took < Duration::from_secs(10),
        "the message waited {took:?}"
    );

    // The next turn waits for a command of its own.
    let commands = json!([{"command": "echo $$ > other; sleep 60"}]);
    let (_, turn) = start_turn(&daemon, &fixture.root, Some(&chat), commands).await;
    let second = fixture.line("other").await;
    let running = daemon.get("/v1/running").await.unwrap();
    assert_eq!(running["running"][0]["tool"], "bash");
    send(&daemon, &format!("/v1/requests/{turn}/cancel"), Value::Null).await;
    wait_for("the end of the attached command", async || {
        (!is_alive(&second)).then_some(())
    })
    .await;
    wait_for("the end of the turn", async || {
        let running = daemon.get("/v1/running").await?;
        (running["running"] == json!([])).then_some(())
    })
    .await;
    assert!(is_alive(&first), "the job is not the turn's any more");
    let running = format!("/v1/jobs?session_id={chat}&running=true");
    let jobs = daemon.get(&running).await.unwrap();
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 1, "{jobs}");
    assert_eq!(jobs["jobs"][0]["background"], true);
    let other = "7c1d2f9e-1111-4222-8333-944445555666";
    let jobs = format!("/v1/jobs?session_id={other}&running=true");
    assert_eq!(daemon.get(&jobs).await.unwrap()["jobs"], json!([]));
    let chat = json!({ "session_id": chat });
    let stopped = send(&daemon, "/v1/messages/cancel", chat).await;
    assert_eq!(stopped["messages"].as_array().unwrap().len(), 1);
    wait_for("the end of the job", async || {
        (!is_alive(&first)).then_some(())
    })
    .await;
    wait_for("a list without the job", async || {
        (daemon.get(&running).await?["jobs"] == json!([])).then_some(())
    })
    .await;
    let all = daemon.get("/v1/jobs").await.unwrap();
    assert_ne!(all["jobs"], json!([]));
}

/// A chat that waits for a command goes on by itself when that has ended, also when
/// Ocean is killed before the command ends and once more while the chat is woken.
#[tokio::test]
async fn a_chat_goes_on_by_itself_whenever_the_daemon_is_killed() {
    let fixture = Fixture::new().await;
    let daemon = fixture.daemon().await;
    let command = "until [ -e go ]; do sleep 0.1; done; echo $((40 + 2))-printed";
    let commands = json!([{"command": command, "background": true}]);
    let (chat, _) = start_turn(&daemon, &fixture.root, None, commands).await;
    wait_until_completed(&daemon, &chat).await;
    drop(daemon);
    std::fs::write(fixture.root.join("go"), "").unwrap();
    fixture.model.lock().unwrap().ignores_wakes = true;
    let daemon = fixture.daemon().await;
    wait_for("the first wake", async || {
        fixture.asked().contains("42-printed").then_some(())
    })
    .await;
    assert_eq!(status(&daemon, &chat).await, "running");
    drop(daemon);

    fixture.model.lock().unwrap().ignores_wakes = false;
    let daemon = fixture.daemon().await;
    let again = ["check what is already done".to_owned()];
    let asked = fixture.hears(&daemon, &chat, &again).await;
    assert_eq!(asked.matches("42-printed").count(), 1, "{asked}");
    assert!(!asked.contains(ocean_core::CONTINUATION_MARKER), "{asked}");
}

/// The same for what it waits for without a command, whenever that happens.
#[tokio::test]
async fn a_wait_survives_every_kill_and_ends_once() {
    let fixture = Fixture::new().await;
    let daemon = fixture.daemon().await;
    let wait = json!([{"what": "line", "target": "log", "pattern": "4[0-9]-printed"}]);
    let (chat, _) = start_turn(&daemon, &fixture.root, None, wait).await;
    wait_until_completed(&daemon, &chat).await;
    assert_eq!(jobs_in(&daemon, &chat, "running").await, 1);
    drop(daemon);
    let daemon = fixture.daemon().await;
    let running = daemon.get("/v1/running").await.unwrap();
    assert_eq!(running["waits"][0]["chat"], json!(chat));
    drop(daemon);

    std::fs::write(fixture.root.join("log"), "42-printed\n").unwrap();
    fixture.model.lock().unwrap().ignores_wakes = true;
    let daemon = fixture.daemon().await;
    wait_for("the first wake", async || {
        fixture.asked().contains("42-printed").then_some(())
    })
    .await;
    drop(daemon);
    fixture.model.lock().unwrap().ignores_wakes = false;
    let daemon = fixture.daemon().await;
    let again = ["check what is already done".to_owned()];
    let asked = fixture.hears(&daemon, &chat, &again).await;
    assert_eq!(asked.matches("42-printed").count(), 1, "{asked}");
    assert_eq!(jobs_in(&daemon, &chat, "ended").await, 1);
}

/// Stands in for `gh`: it prints the file for the list that it is asked for.
const GH: &str = r#"#!/bin/sh
for asked; do :; done
list=${asked##*/}
cat "${0%/*}/gh-${list%%\?*}"
"#;

/// The same for what other computers know. It happens while no daemon runs, and `gh` is the
/// one on the PATH.
#[tokio::test]
async fn an_address_and_the_checks_of_a_commit_are_asked_again_after_a_kill() {
    let fixture = Fixture::new().await;
    let is_up = Arc::new(AtomicBool::new(false));
    let page = {
        let is_up = is_up.clone();
        move || async move {
            match is_up.load(SeqCst) {
                true => (StatusCode::OK, "41-printed\n42-printed\n"),
                false => (StatusCode::NOT_FOUND, "no 42-printed"),
            }
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    let app = Router::new().route("/", get(page));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let programs = fixture.root.join("programs");
    std::fs::create_dir(&programs).unwrap();
    let says = |list: &str, body: Value| {
        let path = programs.join(format!("gh-{list}"));
        std::fs::write(path, format!("HTTP/2.0 200 OK\n\n{body}")).unwrap();
    };
    let build = |status: &str, result: Option<&str>| {
        let app = json!({"slug": "github-actions"});
        let suite = json!({"status": status, "latest_check_runs_count": 1, "app": app});
        let run = json!({"id": 1, "name": "Build", "status": status, "conclusion": result});
        says("check-suites", json!({ "check_suites": [suite] }));
        says("check-runs", json!({ "check_runs": [run] }));
        says("status", json!({ "statuses": [] }));
    };
    build("in_progress", None);
    std::fs::write(programs.join("text"), GH).unwrap();
    // Copied by another program: one that a parallel test starts at this moment would
    // inherit the open file, and an open file cannot be run.
    let mut copy = std::process::Command::new("/bin/sh");
    copy.args(["-c", "cp text gh && chmod 700 gh"]);
    assert!(copy.current_dir(&programs).status().unwrap().success());

    let daemon = fixture.daemon().await;
    let commit = format!("ada/app@{}", "a".repeat(40));
    let mut chats = Vec::new();
    for wait in [
        json!({"what": "url", "target": address, "pattern": "^42"}),
        json!({"what": "checks", "target": commit}),
    ] {
        let (chat, _) = start_turn(&daemon, &fixture.root, None, json!([wait])).await;
        wait_until_completed(&daemon, &chat).await;
        assert_eq!(jobs_in(&daemon, &chat, "running").await, 1, "{wait}");
        chats.push(chat);
    }
    drop(daemon);
    is_up.store(true, SeqCst);
    build("completed", Some("success"));
    let daemon = fixture.daemon().await;
    for (chat, end) in chats
        .iter()
        .zip(["the page has such a line", "1 of 1 checks have passed"])
    {
        let session = format!("/v1/sessions/{chat}");
        wait_for("a chat that goes on", async || {
            let is_over = status(&daemon, chat).await == "completed";
            let said = daemon.get(&session).await?.to_string();
            (is_over && said.contains(end)).then_some(())
        })
        .await;
        assert_eq!(jobs_in(&daemon, chat, "ended").await, 1);
    }
}

/// Its own commands end with their calls, but it goes on with the chat.
#[tokio::test]
async fn a_client_without_jobs_hears_of_those_of_its_chat() {
    let fixture = Fixture::new().await;
    let daemon = fixture.daemon().await;
    let command = "until [ -e go ]; do sleep 0.1; done; echo $((40 + 2))-printed";
    let commands = json!([{"command": command, "background": true}]);
    let (chat, _) = start_turn(&daemon, &fixture.root, None, commands).await;
    wait_until_completed(&daemon, &chat).await;
    let turn = json!({
        "prompt": "is it done?",
        "cwd": fixture.root,
        "client_type": "surface-mobile",
        "session_id": chat,
    });
    send(&daemon, "/v1/agent/turns", turn).await;
    wait_until_completed(&daemon, &chat).await;
    std::fs::write(fixture.root.join("go"), "").unwrap();
    let printed = ["42-printed".to_owned()];
    let asked = fixture.hears(&daemon, &chat, &printed).await;
    assert_eq!(asked.matches("42-printed").count(), 1, "{asked}");
}

/// A worker has one turn, and nobody would read what comes after it.
#[tokio::test]
async fn the_command_of_a_program_ends_with_its_turn() {
    let fixture = Fixture::new().await;
    let daemon = fixture.daemon().await;
    let turn = json!({
        "prompt": "RUN[{\"command\":\"echo ready\",\"background\":true}]END",
        "cwd": fixture.root,
        "client_type": "factory",
    });
    let turn = send(&daemon, "/v1/agent/turns", turn).await;
    let chat = turn["session_id"].as_str().unwrap();
    wait_until_completed(&daemon, chat).await;
    assert!(fixture.asked().contains("ready\\n\\n[exit 0]"));
    let jobs = daemon.get("/v1/jobs").await.unwrap();
    assert_eq!(jobs["jobs"], json!([]));
}

/// Only macOS can record, and the log of the system that this reads is that of a
/// machine of GitHub.
#[tokio::test]
async fn a_wall_that_records_changes_no_command_and_counts_what_it_did() {
    let records = cfg!(target_os = "macos");
    if records && std::env::var_os("GITHUB_ACTIONS").is_none() {
        return;
    }
    let fixture = Fixture::new().await;
    let settings = "[walls]\nfactory = \"record\"\n";
    std::fs::write(fixture.root.join("config/ocean.toml"), settings).unwrap();
    let project = fixture.root.join("project");
    std::fs::create_dir(&project).unwrap();
    let daemon = fixture.daemon().await;
    let record = || {
        let walls = folders(&fixture.root.join(".local/state/ocean/walls"), 1);
        let text = std::fs::read(walls.first()?.join("record.json")).ok()?;
        serde_json::from_slice::<Value>(&text).ok()
    };
    let turn = async |number: usize| {
        let command = format!(
            "mkdir -p ../outside && echo $((1000 + {number}))-printed > ../outside/file && \
             cat ../outside/file; ps -p $$ > /dev/null && echo $((40 + 2))-ps; false | cat"
        );
        let body = json!({
            "prompt": format!("RUN{}END", json!([{ "command": command }])),
            "cwd": project,
            "client_type": "factory",
        });
        let turn = send(&daemon, "/v1/agent/turns", body).await;
        wait_until_completed(&daemon, turn["session_id"].as_str().unwrap()).await;
        let asked = fixture.asked();
        for part in [&format!("{}-printed", 1000 + number), "42-ps"] {
            assert!(asked.contains(part), "{part}: {asked}");
        }
    };
    turn(0).await;
    if !records {
        let record = wait_for("the record", async || record()).await;
        assert!(record["problem"].is_string(), "{record}");
        return;
    }
    // `log stream` needs a moment, and the daemon saves twice a minute.
    for number in 1..60 {
        turn(number).await;
        sleep(Duration::from_secs(2)).await;
        let Some(record) = record() else {
            continue;
        };
        assert_eq!(record["problem"], Value::Null);
        assert!(record["until"].is_string(), "{record}");
        let deeds = record["deeds"].as_array().unwrap();
        let has = |what: &str, whom: &str| {
            deeds
                .iter()
                .any(|deed| deed["what"] == what && deed["whom"] == whom)
        };
        if has("write", "~/outside") && has("start", "/bin/ps") {
            assert!(!has("write", "~/project"), "{record}");
            assert!(!has("write", "~/.local/state"), "{record}");
            return;
        }
    }
    panic!("nothing was counted: {:?}", record());
}

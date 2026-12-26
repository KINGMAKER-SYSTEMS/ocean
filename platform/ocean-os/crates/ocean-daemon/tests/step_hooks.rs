//! What a hook can do to a turn of the real daemon that asks for no approval.
#![cfg(unix)]

mod fixture_daemon;

use std::{path::Path, time::Duration};

use fixture_daemon::{fixture_root, start, Daemon};
use futures::StreamExt as _;
use serde_json::{json, Value};

/// A daemon that skips every approval. Its fake model writes one file.
async fn start_that_skips(root: &Path, settings: &str) -> Daemon {
    std::fs::write(root.join("config/ocean.toml"), settings).unwrap();
    start(root, |command| {
        command.env("OCEAN_YOLO", "1");
    })
    .await
}

fn hook(event: &str, script: &str) -> String {
    format!("[[hooks.{event}]]\nname = 'check'\ncommand = '/bin/sh'\nargs = ['-c', '{script}']\n")
}

async fn start_turn(daemon: &Daemon, root: &Path) -> Value {
    let request = daemon
        .client
        .post(format!("{}/v1/agent/turns", daemon.base))
        .json(&json!({
            "prompt": "write",
            "cwd": root,
            "client_type": "tui",
            "model_id": "fake-tool",
            "decision_token": "secret",
        }));
    let turn: Value = request.send().await.unwrap().json().await.unwrap();
    assert_eq!(turn["ok"], true, "{turn}");
    turn
}

const REFUSED: &str = "permission denied: hook `check`: not here";

/// Wait until the turn has ended, and return its session.
async fn ended(daemon: &Daemon, turn: &Value) -> Value {
    let path = format!("/v1/sessions/{}", turn["session_id"].as_str().unwrap());
    for _ in 0..600 {
        let session = daemon.get(&path).await.unwrap()["session"].clone();
        if !matches!(session["last_turn_status"].as_str(), None | Some("running")) {
            return session;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the turn does not end");
}

#[tokio::test]
async fn a_hook_refuses_a_tool_or_has_a_person_asked_when_nothing_else_would() {
    let home = tempfile::tempdir().unwrap();
    let root = &fixture_root(&home);
    let told = root.join("told").display().to_string();
    let refuse = format!("cat > {told}; echo not here >&2; exit 2");
    let daemon = start_that_skips(root, &hook("PreToolUse", &refuse)).await;
    let turn = start_turn(&daemon, root).await;
    let session = ended(&daemon, &turn).await;
    assert_eq!(session["last_turn_status"], "completed");
    assert!(session.to_string().contains(REFUSED), "{session}");
    let told: Value = serde_json::from_slice(&std::fs::read(told).unwrap()).unwrap();
    assert_eq!(told["tool_name"], "Write");
    assert_eq!(
        told["tool_input"]["file_path"],
        "/tmp/ocean-fake-tool-test.txt"
    );
    assert_eq!(told["permission_mode"], "bypassPermissions");
    assert_eq!(told["kind"], "chat");
    assert_eq!(told["session_id"], turn["session_id"]);

    // The change counts for the next turn, without a restart.
    let ask = r#"echo "{\"hookSpecificOutput\": {\"permissionDecision\": \"ask\"}}""#;
    std::fs::write(root.join("config/ocean.toml"), hook("PreToolUse", ask)).unwrap();
    let turn = start_turn(&daemon, root).await;
    let mut asked = Value::Null;
    for _ in 0..600 {
        let waiting = daemon.get("/v1/permissions").await.unwrap();
        asked = waiting["permissions"][0].clone();
        if !asked.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(asked["person_required"], true, "{asked}");
    assert_eq!(asked["args"]["hook"], "hook `check` gave no reason");
    let id = asked["permission_id"].as_str().unwrap();
    let answer = format!("{}/v1/permissions/{id}/decision", daemon.base);
    let allow = json!({
        "permission_id": id,
        "decision": "allow",
        "decision_token": "secret",
        "by_person": true,
    });
    let answer = daemon
        .client
        .post(answer)
        .json(&allow)
        .send()
        .await
        .unwrap();
    assert!(answer.status().is_success(), "{answer:?}");
    let session = ended(&daemon, &turn).await;
    assert_eq!(session["last_turn_status"], "completed");
    assert!(
        !session.to_string().contains("permission denied"),
        "{session}"
    );

    std::fs::write(
        root.join("config/ocean.toml"),
        hook("UserPromptSubmit", "echo not today >&2; exit 2"),
    )
    .unwrap();
    let turn = start_turn(&daemon, root).await;
    let session = ended(&daemon, &turn).await;
    assert_eq!(session["last_turn_status"], "failed");
    let why = session["last_turn_error"].as_str().unwrap();
    assert!(why.contains("hook `check`: not today"), "{why}");

    // People see the message in the chat, and what the hook said to it.
    let id = turn["session_id"].as_str().unwrap();
    let window = daemon.get(&format!("/v1/sessions/{id}?limit=9")).await;
    let shown = window.unwrap()["session"]["transcript"].clone();
    assert_eq!(shown[0]["role"], "user", "{shown}");
    assert_eq!(shown[0]["text"], "write", "{shown}");
    assert_eq!(shown[1]["role"], "notice", "{shown}");
    assert_eq!(session["messages"], json!([]));
}

#[tokio::test]
async fn followers_see_that_a_hook_failed_and_not_what_it_runs_or_prints() {
    let home = tempfile::tempdir().unwrap();
    let root = &fixture_root(&home);
    let settings = "[[hooks.PreToolUse]]\ncommand = '/bin/sh'\n\
                    args = ['-c', 'echo canary >&2; exit 3']\non_failure = 'block'\n\
                    [[hooks.Stop]]\ncommand = '/opt/canary'\n";
    let daemon = start_that_skips(root, settings).await;
    let listed = daemon.get("/v1/hooks").await.unwrap();
    assert_eq!(
        listed,
        json!({
            "hooks": [
                {
                    "event": "PreToolUse", "name": "PreToolUse#1", "match": [],
                    "on_failure": "block", "enabled": true,
                },
                {
                    "event": "Stop", "name": "Stop#1", "match": [],
                    "on_failure": "continue", "enabled": true,
                },
            ],
            "settings_problems": [],
            "runs": [],
        })
    );

    let url = format!("{}/v1/agent/events?all=1", daemon.base);
    let stream = daemon.client.get(url).send().await.unwrap();
    let mut stream = stream.error_for_status().unwrap().bytes_stream();
    let turn = start_turn(&daemon, root).await;
    let mut events = String::new();
    let read = async {
        while !events.contains("event: turn_finished") && !events.contains("event:turn_finished") {
            let piece = stream.next().await.expect("the stream goes on").unwrap();
            events += &String::from_utf8_lossy(&piece);
        }
    };
    let limit = Duration::from_secs(25);
    let read = tokio::time::timeout(limit, read).await;
    assert!(read.is_ok(), "{events}");
    let shown = events.lines().filter_map(|line| {
        let event: Value = serde_json::from_str(line.strip_prefix("data:")?).ok()?;
        (event["type"] == "hook_ran").then_some(event)
    });
    let shown: Vec<_> = shown.collect();
    let event = |hook: &str, event: &str, result: &str, message: &str| {
        json!({
            "type": "hook_ran",
            "session_id": turn["session_id"],
            "turn_id": turn["turn_id"],
            "hook": hook,
            "event": event,
            "result": result,
            "message": message,
        })
    };
    let expected = [
        event(
            "PreToolUse#1",
            "PreToolUse",
            "blocked",
            "Hook `PreToolUse#1` stopped Write: it exited with status 3",
        ),
        event(
            "Stop#1",
            "Stop",
            "failed",
            "Hook `Stop#1` for Stop failed: it did not start",
        ),
    ];
    assert_eq!(shown, expected, "{events}");

    let session = ended(&daemon, &turn).await;
    let listed = daemon.get("/v1/hooks").await.unwrap();
    let runs = listed["runs"].as_array().unwrap();
    let results: Vec<_> = runs.iter().map(|run| &run["result"]).collect();
    assert_eq!(results, ["blocked", "failed"]);
    assert_eq!(runs[0]["session_id"], turn["session_id"]);
    assert_eq!(runs[0]["subject"], "Write");
    let log = std::fs::read_to_string(root.join("daemon.log")).unwrap();
    assert!(log.contains("a hook failed"), "{log}");
    for text in [events, session.to_string(), listed.to_string(), log] {
        assert!(!text.contains("canary"), "{text}");
    }
}

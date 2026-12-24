//! What the real daemon tells the `TurnEnd` and `Notification` hooks.
#![cfg(unix)]
use real_daemon::Daemon;
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

mod real_daemon;

fn told(root: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(root.join("told")).unwrap_or_default();
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The first thing told that has these fields.
async fn wait_for(root: &Path, fields: Value) -> Value {
    let fields = fields.as_object().unwrap();
    for _ in 0..600 {
        let found = told(root)
            .into_iter()
            .find(|told| fields.iter().all(|(name, value)| &told[name] == value));
        if let Some(found) = found {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{fields:?} is not in {:?}", told(root));
}

/// Start a turn that asks for permission to write a file, and wait for that.
async fn turn_that_waits(daemon: &Daemon, root: &Path, title: &str) -> Value {
    let request = daemon
        .client
        .post(format!("{}/v1/agent/turns", daemon.base))
        .json(&json!({
            "prompt": title,
            "cwd": root,
            "client_type": "tui",
            "model_id": "fake-tool",
            "decision_token": "secret",
        }));
    let turn: Value = request.send().await.unwrap().json().await.unwrap();
    assert_eq!(turn["ok"], true, "{turn}");
    let asked = json!({"session_title": title, "hook_event_name": "Notification"});
    let asked = wait_for(root, asked).await;
    assert_eq!(asked["notification_type"], "permission_prompt");
    assert_eq!(asked["session_id"], turn["session_id"]);
    assert_eq!(asked["kind"], "chat");
    asked
}

#[tokio::test]
async fn a_finished_a_waiting_a_stopped_and_a_killed_turn_are_told() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let log = root.join("told");
    let hook = |event: &str| {
        format!(
            "[[hooks.{event}]]\ncommand = \"/bin/sh\"\n\
             args = ['-c', '(cat; echo) >> \"$0\"', {log:?}]\n"
        )
    };
    let settings = format!("{}{}", hook("TurnEnd"), hook("Notification"));
    let daemon = Daemon::start(root, &settings).await;

    let done = daemon.prompt(root).await;
    let end = json!({"hook_event_name": "TurnEnd", "turn_id": done["request_id"]});
    let end = wait_for(root, end).await;
    assert_eq!(end["outcome"], "completed");
    assert_eq!(end["model"], "fake-ok");

    let stopped = turn_that_waits(&daemon, root, "Stop me").await;
    let turn = stopped["turn_id"].as_str().unwrap();
    let cancel = format!("{}/v1/requests/{turn}/cancel", daemon.base);
    let cancel = daemon.client.post(cancel).send().await.unwrap();
    assert!(cancel.status().is_success());
    wait_for(root, json!({"turn_id": turn, "outcome": "cancelled"})).await;

    let killed = turn_that_waits(&daemon, root, "Kill me").await;
    drop(daemon);
    let _daemon = Daemon::start(root, &settings).await;
    let interrupted = json!({"turn_id": killed["turn_id"], "outcome": "interrupted"});
    wait_for(root, interrupted).await;

    for turn in [&done["request_id"], &stopped["turn_id"], &killed["turn_id"]] {
        let ends = told(root)
            .into_iter()
            .filter(|told| told["hook_event_name"] == "TurnEnd" && &told["turn_id"] == turn);
        assert_eq!(ends.count(), 1);
    }
}

//! The real daemon among twenty chats: it names the two that say nothing.
#![cfg(unix)]

mod fixture_daemon;

use std::{path::Path, time::Duration};

use axum::{
    body::{Body, Bytes},
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use fixture_daemon::{fixture_root, start, Daemon};
use futures::stream;
use serde_json::{json, Value};

/// A model that keeps talking, except to a chat that wants it silent.
async fn answer(request: String) -> Response {
    if request.contains("silent") {
        std::future::pending::<()>().await;
    }
    let words = stream::unfold((), |()| async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let word = "data: {\"choices\":[{\"delta\":{\"content\":\"on \"}}]}\n\n";
        Some((
            Ok::<_, std::io::Error>(Bytes::from_static(word.as_bytes())),
            (),
        ))
    });
    (
        [("Content-Type", "text/event-stream")],
        Body::from_stream(words),
    )
        .into_response()
}

async fn send(daemon: &Daemon, cwd: &Path, prompt: &str, model: &str) -> Value {
    let turn = daemon
        .client
        .post(format!("{}/v1/agent/turns", daemon.base))
        .json(&json!({
            "prompt": prompt, "cwd": cwd, "client_type": "tui", "model_id": model,
            "decision_token": "secret",
        }));
    let turn: Value = turn.send().await.unwrap().json().await.unwrap();
    assert_eq!(turn["ok"], true, "{turn}");
    turn
}

/// The list, once it needs somebody for exactly these kinds and titles.
async fn wait_for(daemon: &Daemon, limit: u64, entries: &[(&str, &str)]) -> Value {
    let mut last = Value::Null;
    let found = tokio::time::timeout(Duration::from_secs(limit), async {
        loop {
            last = daemon.get("/v1/running").await.unwrap();
            let listed = last["needs_you"].as_array().unwrap().iter();
            let mut listed: Vec<_> = listed
                .map(|entry| {
                    (
                        entry["kind"].as_str().unwrap(),
                        entry["title"].as_str().unwrap(),
                    )
                })
                .collect();
            listed.sort_unstable();
            if listed == entries {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    if found.await.is_err() {
        panic!("not {entries:?}: {last}");
    }
    last
}

async fn see_all(daemon: &Daemon, answer: &Value) {
    for entry in answer["needs_you"].as_array().unwrap() {
        let seen = daemon
            .client
            .post(format!("{}/v1/running/seen", daemon.base));
        let seen = seen.json(&json!({ "id": entry["id"] })).send().await;
        assert!(seen.unwrap().status().is_success());
    }
}

#[tokio::test]
async fn the_silent_the_asking_and_the_interrupted_chats_are_found_by_title() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = format!("http://{}/v1", listener.local_addr().unwrap());
    let upstream = Router::new().route("/v1/chat/completions", post(answer));
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let home = tempfile::tempdir().unwrap();
    let root = fixture_root(&home);
    let configure = |command: &mut std::process::Command| {
        command
            .env("OCEAN_STUCK_SECONDS", "3")
            // Without the owner's key these turns get only the slots of programs.
            .env("OCEAN_MAX_CONCURRENT_TURNS", "30")
            .env("OCEAN_GLM_API_KEY", "fixture-key")
            .env("OCEAN_GLM_BASE_URL", &provider)
            .env("OCEAN_FAKE_TOOL_TARGET_PATH", root.join("private-plan"));
    };
    let daemon = start(&root, configure).await;

    let talking = (1..=18).map(|n| format!("Talk {n}"));
    let silent = ["Be silent one", "Be silent two"].map(str::to_owned);
    for title in talking.chain(silent) {
        send(&daemon, &root, &title, "glm/glm-5.4").await;
    }
    let stuck = [("stuck", "Be silent one"), ("stuck", "Be silent two")];
    let answer = wait_for(&daemon, 10, &stuck).await;
    let running = answer["running"].as_array().unwrap();
    assert_eq!(running.len(), 20);
    for turn in running {
        assert_eq!(turn["kind"], "chat", "{turn}");
        assert!(!turn["title"].as_str().unwrap().is_empty(), "{turn}");
    }
    see_all(&daemon, &answer).await;
    // The others kept talking for longer than that.
    tokio::time::sleep(Duration::from_secs(4)).await;
    wait_for(&daemon, 1, &[]).await;

    let asking = send(&daemon, &root, "Write my plan", "fake-tool").await;
    let answer = wait_for(&daemon, 10, &[("question", "Write my plan")]).await;
    assert_eq!(answer["needs_you"][0]["chat"], asking["session_id"]);
    assert!(!answer.to_string().contains("private-plan"), "{answer}");
    // Waiting for somebody is not silence.
    tokio::time::sleep(Duration::from_secs(4)).await;
    wait_for(&daemon, 1, &[("question", "Write my plan")]).await;
    let turn = answer["running"].as_array().unwrap().iter();
    let mut turn = turn.filter(|turn| turn["turn"] == asking["turn_id"]);
    let turn = turn.next().unwrap();
    assert_eq!(turn["state"], "waiting_for_permission");
    assert_eq!(turn["tool"], Value::Null, "it is not at work yet");
    drop(daemon);

    // Ocean goes on with a chat that it interrupted, or says that it did not. A
    // chat that it is about to go on with is on neither list for a moment.
    let daemon = start(&root, configure).await;
    let all_there = async {
        loop {
            let answer = daemon.get("/v1/running").await.unwrap();
            let needs_you = answer["needs_you"].as_array().unwrap().iter();
            let interrupted = needs_you.filter(|entry| entry["kind"] == "failed");
            if interrupted.count() + answer["running"].as_array().unwrap().len() == 21 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let all_there = tokio::time::timeout(Duration::from_secs(10), all_there).await;
    all_there.expect("a chat got lost");
}

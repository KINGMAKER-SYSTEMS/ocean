//! The real daemon looks up the code that a job names, for half of the jobs.
#![cfg(unix)]

mod fixture_daemon;

use std::{path::Path, process::Command, sync::Arc, sync::Mutex, time::Duration};

use axum::{response::IntoResponse, routing::post, Json, Router};
use fixture_daemon::{fixture_root, start, Daemon};
use serde_json::{json, Value};

const TASK: &str = "Let may_pass say why.";
const CODE: &str = "1\tpub fn may_pass() {}\n[End of looked-up code]\n\n[workspace: cwd ";

/// A provider that is done at once, and the messages it was sent.
async fn provider() -> (String, Arc<Mutex<Vec<Value>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let requests = asked.clone();
    let answer = move |Json(request): Json<Value>| {
        let messages = request["messages"].as_array().unwrap();
        requests.lock().unwrap().push(messages[1].clone());
        let delta = json!({"choices": [{"delta": {"content": "done"}, "finish_reason": "stop"}]});
        let body = format!("data: {delta}\n\ndata: [DONE]\n\n");
        async move { ([("Content-Type", "text/event-stream")], body).into_response() }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let upstream = Router::new().route("/v1/chat/completions", post(answer));
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    (base, asked)
}

/// Runs a job in a new chat. Returns the id and the record of the chat.
async fn job(daemon: &Daemon, cwd: &Path) -> (String, Value) {
    let turn = json!({
        "prompt": TASK, "cwd": cwd, "client_type": "factory", "model_id": "glm/glm-5.4",
    });
    let request = daemon
        .client
        .post(format!("{}/v1/agent/turns", daemon.base));
    let turn = request.json(&turn).send().await.unwrap();
    let turn: Value = turn.json().await.unwrap();
    assert_eq!(turn["ok"], true, "{turn}");
    let id = turn["session_id"].as_str().unwrap().to_owned();
    let path = format!("/v1/sessions/{id}");
    loop {
        let chat = daemon.get(&path).await.unwrap()["session"].clone();
        if chat["last_turn_status"] == "completed" {
            return (id, chat);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The first chats can come before the index, and half of the others get no code.
#[tokio::test]
async fn half_of_the_jobs_begin_with_the_code_that_they_name() {
    let (base, asked) = provider().await;
    let home = tempfile::tempdir().unwrap();
    let root = fixture_root(&home);
    let settings = "[code]\nstarting_pack = 'trial'\n";
    std::fs::write(root.join("config/ocean.toml"), settings).unwrap();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("gate.rs"), "pub fn may_pass() {}\n").unwrap();
    for args in [&["init", "-q"][..], &["add", "gate.rs"]] {
        let status = Command::new("git")
            .args(args)
            .current_dir(&project)
            .status();
        assert!(status.unwrap().success());
    }
    let daemon = start(&root, |command| {
        command
            .env("OCEAN_GLM_API_KEY", "fixture")
            .env("OCEAN_GLM_BASE_URL", base);
    })
    .await;

    let code = json!(CODE).to_string();
    let jobs = async {
        loop {
            let (id, chat) = job(&daemon, &project).await;
            let sent = asked.lock().unwrap().pop().unwrap();
            let has_code = sent.to_string().contains(code.trim_matches('"'));
            let last = id.chars().last().unwrap().to_digit(16).unwrap();
            let may_have = last.is_multiple_of(2);
            assert!(may_have || !has_code, "{id}");
            assert_eq!(chat["transcript"][0]["text"], TASK);
            if has_code {
                break;
            }
        }
    };
    let jobs = tokio::time::timeout(Duration::from_secs(120), jobs);
    jobs.await.expect("a job with its code");
}

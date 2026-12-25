//! The real daemon gives a chat a real title, and every list of chats follows.
#![cfg(unix)]

mod fixture_daemon;

use std::{path::Path, sync::Arc, sync::Mutex, time::Duration};

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use fixture_daemon::{fixture_root, start, Daemon};
use futures::StreamExt;
use serde_json::{json, Value};

const TITLE: &str = "Repaint the lighthouse";
const PROMPT: &str = "could you have a look at this";

/// A provider that answers every turn, and every title call with a title or a
/// refusal. Also what the title calls sent to it.
async fn provider(refuses_titles: bool) -> (String, Arc<Mutex<Vec<Value>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let calls = asked.clone();
    let answer = move |Json(request): Json<Value>| {
        let calls = calls.clone();
        async move { reply(request, &calls, refuses_titles) }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let upstream = Router::new().route("/v1/chat/completions", post(answer));
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    (base, asked)
}

fn reply(request: Value, calls: &Mutex<Vec<Value>>, refuses_titles: bool) -> Response {
    let system = request["messages"][0]["content"].to_string();
    let words = if system.contains("You write titles") {
        calls.lock().unwrap().push(request);
        if refuses_titles {
            return (StatusCode::TOO_MANY_REQUESTS, "slow down").into_response();
        }
        json!({ "title": TITLE }).to_string()
    } else {
        "done".to_owned()
    };
    let delta = json!({"choices": [{"delta": {"content": words}, "finish_reason": "stop"}]});
    let body = format!("data: {delta}\n\ndata: [DONE]\n\n");
    ([("Content-Type", "text/event-stream")], body).into_response()
}

async fn send(daemon: &Daemon, cwd: &Path, fields: Value) -> String {
    let mut turn = json!({"prompt": PROMPT, "cwd": cwd, "model_id": "glm/glm-5.4"});
    turn.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let request = daemon
        .client
        .post(format!("{}/v1/agent/turns", daemon.base));
    let turn: Value = request
        .json(&turn)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turn["ok"], true, "{turn}");
    turn["session_id"].as_str().unwrap().to_owned()
}

async fn until<T>(what: &str, mut look: impl AsyncFnMut() -> Option<T>) -> T {
    let found = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(found) = look().await {
                break found;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    found.await.unwrap_or_else(|_| panic!("never: {what}"))
}

async fn done(daemon: &Daemon, chat: &str) {
    let path = format!("/v1/sessions/{chat}");
    until("the end of the turn", async || {
        let session = daemon.get(&path).await?;
        (session["session"]["last_turn_status"] == "completed").then_some(())
    })
    .await;
}

/// The title of a chat, and where it comes from.
async fn title(daemon: &Daemon, chat: &str) -> (Value, Value) {
    let path = format!("/v1/agent/sessions/{chat}/config");
    let config = daemon.get(&path).await.unwrap();
    (config["title"].clone(), config["title_source"].clone())
}

/// The first title that the chat's own event stream tells.
async fn told(daemon: &Daemon, chat: &str) -> Value {
    let url = format!("{}/v1/agent/events?session_id={chat}&replay=1", daemon.base);
    let mut events = daemon.client.get(url).send().await.unwrap().bytes_stream();
    let mut heard = String::new();
    while let Some(bytes) = events.next().await {
        heard.push_str(std::str::from_utf8(&bytes.unwrap()).unwrap());
        let mut lines = heard.lines().filter_map(|line| line.strip_prefix("data:"));
        let title = lines.find(|line| line.contains("ocean.session_title_changed"));
        if let Some(event) = title.and_then(|line| serde_json::from_str::<Value>(line).ok()) {
            return event;
        }
    }
    panic!("no title in {heard}");
}

#[tokio::test]
async fn a_new_title_reaches_every_list_and_no_log() {
    let (base, asked) = provider(false).await;
    let home = tempfile::tempdir().unwrap();
    let root = fixture_root(&home);
    let hook = format!(
        "[[hooks.TurnEnd]]\ncommand = \"/bin/sh\"\nargs = ['-c', 'printf \"%s\\n\" \"$(cat)\" >> \"$0\"', {:?}]\n",
        root.join("told")
    );
    std::fs::write(root.join("config/ocean.toml"), hook).unwrap();
    let mut daemon = start(&root, |command| {
        command
            .env("OCEAN_GLM_API_KEY", "fixture-key")
            .env("OCEAN_GLM_BASE_URL", &base)
            .env("RUST_LOG", "debug");
    })
    .await;

    let chat = send(&daemon, &root, json!({"client_type": "tui"})).await;
    let event = told(&daemon, &chat).await.to_string();
    assert!(event.contains(TITLE) && event.contains("auto"), "{event}");
    assert_eq!(title(&daemon, &chat).await, (json!(TITLE), json!("auto")));
    let sessions = daemon.get("/v1/sessions").await.unwrap().to_string();
    assert!(sessions.contains(TITLE), "{sessions}");
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0]["model"], "glm-5.3-flash");
        assert!(asked[0].to_string().contains(PROMPT));
    }

    // The hook of the next turn calls the chat by its new title.
    let next = json!({"client_type": "tui", "session_id": chat});
    send(&daemon, &root, next).await;
    until("the hook of the second turn", async || {
        let told = std::fs::read_to_string(root.join("told")).unwrap_or_default();
        told.lines()
            .filter(|line| line.contains(&chat))
            .any(|line| line.contains(TITLE))
            .then_some(())
    })
    .await;

    // An issue's title counts as a person's, and stays when it changes there.
    let work = json!({"client_type": "agentsworld-chat", "title": "Issue 7: paint"});
    let work = send(&daemon, &root, work).await;
    done(&daemon, &work).await;
    let given = (json!("Issue 7: paint"), json!("user"));
    assert_eq!(title(&daemon, &work).await, given);
    let again = json!({"client_type": "agentsworld-chat", "title": "Other", "session_id": work});
    send(&daemon, &root, again).await;
    done(&daemon, &work).await;
    assert_eq!(title(&daemon, &work).await, given);

    // Nobody leads this one, so its first words have to do.
    let factory = send(&daemon, &root, json!({"client_type": "factory"})).await;
    done(&daemon, &factory).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(title(&daemon, &factory).await.0, PROMPT);
    assert_eq!(asked.lock().unwrap().len(), 1);

    daemon.stop().await;
    let log = std::fs::read_to_string(root.join("daemon.log")).unwrap();
    assert!(log.contains("asked for a title"), "{log}");
    let observatory = walk(&root).into_iter().filter(|file| {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        name.starts_with("observatory")
    });
    let observatory: Vec<_> = observatory
        .map(|file| std::fs::read(file).unwrap())
        .collect();
    assert!(!observatory.is_empty());
    for title in [TITLE, "Issue 7: paint"] {
        assert!(!log.contains(title), "{log}");
        for file in &observatory {
            let words = title.as_bytes();
            assert!(!file.windows(words.len()).any(|part| part == words));
        }
    }
}

/// The small model has limits of its own, and the chat's model works.
#[tokio::test]
async fn a_refused_title_leaves_the_provider_and_its_logins_ready() {
    let (base, asked) = provider(true).await;
    let home = tempfile::tempdir().unwrap();
    let root = fixture_root(&home);
    let spare = json!({"glm#spare": {"api_key": "spare-key"}});
    std::fs::write(root.join("auth.json"), spare.to_string()).unwrap();
    let daemon = start(&root, |command| {
        command
            .env("OCEAN_MODEL", "glm/glm-5.4")
            .env("OCEAN_GLM_API_KEY", "fixture-key")
            .env("OCEAN_GLM_BASE_URL", &base);
    })
    .await;

    let chat = send(&daemon, &root, json!({"client_type": "tui"})).await;
    until("the refused title call", async || {
        let log = std::fs::read_to_string(root.join("daemon.log")).unwrap();
        log.contains("the title call failed").then_some(())
    })
    .await;
    assert_eq!(asked.lock().unwrap().len(), 1, "no second login is asked");
    assert_eq!(title(&daemon, &chat).await.0, PROMPT);
    let ready = daemon.get("/ready").await.unwrap();
    assert_eq!(ready["ok"], true, "{ready}");
    let models = daemon.get("/v1/models").await.unwrap();
    let logins = &models["provider_accounts"]["glm"];
    assert_eq!(logins.as_array().unwrap().len(), 2, "{logins}");
    for login in logins.as_array().unwrap() {
        assert_eq!(login["status"], "ready", "{logins}");
    }
}

fn walk(folder: &Path) -> Vec<std::path::PathBuf> {
    let entries = std::fs::read_dir(folder).unwrap().flatten();
    entries
        .flat_map(|entry| match entry.file_type().unwrap().is_dir() {
            true => walk(&entry.path()),
            false => vec![entry.path()],
        })
        .collect()
}

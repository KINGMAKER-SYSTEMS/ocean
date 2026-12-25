//! A chat of the real `ocean-daemon` that waits for helpers while the daemon is killed or
//! stopped.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::State, http::header::CONTENT_TYPE, response::IntoResponse, routing::post, Json, Router,
};
use fixture_daemon::{fixture_root, start, Daemon};
use serde_json::{json, Value};
use tokio::time::{sleep, timeout};

/// Who gets no answer from the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Silent {
    Nobody,
    Helpers,
    /// The turn that has sent them.
    Sender,
    Wake,
}

/// The chat sends two helpers, and each of them reports.
struct Model {
    silent: Silent,
    /// How many requests got no answer.
    ignored: usize,
    /// The messages of the last request of the chat.
    asked: String,
}

type SharedModel = Arc<Mutex<Model>>;

async fn answer(State(model): State<SharedModel>, Json(request): Json<Value>) -> impl IntoResponse {
    let Some(choice) = reply(&mut model.lock().unwrap(), &request) else {
        return std::future::pending().await;
    };
    let body = json!({ "choices": [choice] });
    let body = format!("data: {body}\n\ndata: [DONE]\n\n");
    ([(CONTENT_TYPE, "text/event-stream")], body)
}

fn reply(model: &mut Model, request: &Value) -> Option<Value> {
    let messages = request["messages"].as_array().unwrap();
    let last = messages.last().unwrap()["content"].to_string();
    let says = |text: &str| Some(json!({"delta": {"content": text}, "finish_reason": "stop"}));
    // Ocean asks for a title too, without tools.
    if !request["tools"].is_array() {
        return says("a title");
    }
    let (who, answer) = if request.to_string().contains("This chat is a helper") {
        // After a restart only an earlier message has the whole task.
        let task = if request.to_string().contains("look here") {
            41
        } else {
            42
        };
        (Silent::Helpers, says(&format!("{task}-report")))
    } else {
        model.asked = Value::from(messages.clone()).to_string();
        if last.contains("BEGIN") && !last.contains(ocean_core::CONTINUATION_MARKER) {
            let calls = ["look here", "look there"].iter().enumerate();
            let calls = calls.map(|(index, text)| {
                let arguments = json!({"agent": "reader", "text": text}).to_string();
                json!({
                    "index": index, "id": format!("call-{index}"), "type": "function",
                    "function": {"name": "session_send", "arguments": arguments},
                })
            });
            let calls: Vec<_> = calls.collect();
            return Some(json!({"delta": {"tool_calls": calls}, "finish_reason": "tool_calls"}));
        }
        let who = match last.contains(ocean_core::wake::MARKER) {
            true => Silent::Wake,
            false => Silent::Sender,
        };
        (who, says("done"))
    };
    if who == model.silent {
        model.ignored += 1;
        return None;
    }
    answer
}

async fn daemon(root: &std::path::Path, upstream: &str) -> Daemon {
    start(root, |command| {
        command
            .env("OCEAN_MODEL", "glm/glm-5.4")
            .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
            .env("OCEAN_GLM_API_KEY", "fixture-key")
            .env("OCEAN_GLM_BASE_URL", upstream)
            .env("OCEAN_AGENTS_DIR", root.join("agents"))
            .env("OCEAN_LONGHOUSE_PREPARE", "0")
            .env("OCEAN_SHUTDOWN_GRACE_SECS", "1");
    })
    .await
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

async fn messages(daemon: &Daemon) -> Vec<Value> {
    let answer = daemon.get("/v1/messages").await.unwrap();
    answer["messages"].as_array().unwrap().clone()
}

#[tokio::test]
async fn a_chat_gets_every_result_once_whenever_the_daemon_ends() {
    let model = SharedModel::new(Mutex::new(Model {
        silent: Silent::Nobody,
        ignored: 0,
        asked: String::new(),
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(answer))
        .with_state(model.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    for (silent, ignored, is_planned) in [
        (Silent::Helpers, 2, false),
        (Silent::Sender, 1, false),
        (Silent::Wake, 1, false),
        (Silent::Wake, 1, true),
    ] {
        let case = format!("silent: {silent:?}, planned: {is_planned}");
        let dir = tempfile::tempdir().unwrap();
        let root: PathBuf = fixture_root(&dir);
        std::fs::create_dir_all(root.join("agents/reader")).unwrap();
        std::fs::write(root.join("agents/reader/agent.toml"), "tools = ['read']\n").unwrap();
        *model.lock().unwrap() = Model {
            silent,
            ignored: 0,
            asked: String::new(),
        };
        let mut first = daemon(&root, &upstream).await;
        let turn = json!({"prompt": "BEGIN", "cwd": root, "client_type": "tui"});
        let turn = first
            .client
            .post(format!("{}/v1/agent/turns", first.base))
            .json(&turn);
        let turn: Value = turn.send().await.unwrap().json().await.unwrap();
        assert_eq!(turn["ok"], true, "{case}: {turn}");
        wait_for("the moment to end the daemon", async || {
            let all = messages(&first).await;
            let helpers = all.iter().filter(|row| !row["parent_id"].is_null());
            let ended = helpers.filter(|row| row["state"] == "done").count();
            let is_silent = model.lock().unwrap().ignored == ignored;
            (is_silent && (silent == Silent::Helpers || ended == 2)).then_some(())
        })
        .await;
        if is_planned {
            first.stop().await;
        }
        // Otherwise SIGKILL.
        drop(first);
        model.lock().unwrap().silent = Silent::Nobody;

        let second = daemon(&root, &upstream).await;
        let all = wait_for("the end of everything", async || {
            let all = messages(&second).await;
            let is_over = all.iter().all(|row| row["state"] == "done");
            is_over.then_some(all)
        })
        .await;
        assert_eq!(all.len(), 3, "{case}: {all:?}");
        let asked = model.lock().unwrap().asked.clone();
        for report in ["41-report", "42-report"] {
            assert_eq!(asked.matches(report).count(), 1, "{case}: {asked}");
        }
        let chat = turn["session_id"].as_str().unwrap();
        let session = second.get(&format!("/v1/sessions/{chat}")).await.unwrap();
        assert_eq!(
            session["session"]["last_turn_status"], "completed",
            "{case}"
        );
    }
}

/// What the last requests of the chat and of the helper had.
#[derive(Default)]
struct Asked {
    chat: String,
    helper: String,
}

/// The chat sends one helper, which asks something before it reports.
async fn asks_first(
    State(asked): State<Arc<Mutex<Asked>>>,
    Json(request): Json<Value>,
) -> impl IntoResponse {
    let messages = request["messages"].to_string();
    let last = request["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
    let says = |text: &str| json!({"delta": {"content": text}, "finish_reason": "stop"});
    let calls = |name: &str, arguments: Value| {
        let call = json!({
            "index": 0, "id": format!("call-{name}"), "type": "function",
            "function": {"name": name, "arguments": arguments.to_string()},
        });
        json!({"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"})
    };
    let choice = if !request["tools"].is_array() {
        says("a title")
    } else if request.to_string().contains("This chat is a helper") {
        asked.lock().unwrap().helper.clone_from(&messages);
        match messages.contains("the second one") {
            true => says("41-report"),
            false => calls("session_ask", json!({"text": "which one?"})),
        }
    } else {
        asked.lock().unwrap().chat = messages;
        match last.contains("BEGIN") {
            true => calls("session_send", json!({"agent": "asker", "text": "look"})),
            false => says("done"),
        }
    };
    let body = json!({ "choices": [choice] });
    let body = format!("data: {body}\n\ndata: [DONE]\n\n");
    ([(CONTENT_TYPE, "text/event-stream")], body)
}

/// The daemon ends while the question is open, and again right after the answer.
#[tokio::test]
async fn a_question_and_its_answer_outlive_the_daemon() {
    let asked = Arc::<Mutex<Asked>>::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(asks_first))
        .with_state(asked.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for is_planned in [false, true] {
        let end = async |mut daemon: Daemon| {
            if is_planned {
                daemon.stop().await;
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let root: PathBuf = fixture_root(&dir);
        std::fs::create_dir_all(root.join("agents/asker")).unwrap();
        let agent = "tools = ['read', 'session_ask']\n";
        std::fs::write(root.join("agents/asker/agent.toml"), agent).unwrap();

        let first = daemon(&root, &upstream).await;
        let send = async |daemon: &Daemon, path: &str, body: Value| -> Value {
            let request = daemon.client.post(format!("{}{path}", daemon.base));
            let answer = request.json(&body).send().await.unwrap();
            answer.json().await.unwrap()
        };
        let turn = json!({"prompt": "BEGIN", "cwd": root, "client_type": "tui"});
        let turn = send(&first, "/v1/agent/turns", turn).await;
        assert_eq!(turn["ok"], true, "{turn}");
        let open = async |daemon: &Daemon| {
            let all = messages(daemon).await;
            let task = all.iter().find(|row| row["reason"] == "question")?;
            let path = format!("/v1/messages/{}", task["id"].as_str()?);
            Some(daemon.get(&path).await.unwrap())
        };
        let task = wait_for("the question", async || open(&first).await).await;
        end(first).await;

        let second = daemon(&root, &upstream).await;
        let again = wait_for("the question again", async || open(&second).await).await;
        for field in ["id", "question", "deadline_ms"] {
            assert_eq!(again[field], task[field], "{is_planned}: {field}");
        }
        let question = again["question"]["id"].as_str().unwrap();
        let path = format!("/v1/messages/{question}/answer");
        let answer = send(&second, &path, json!({"text": "the second one"})).await;
        assert_eq!(answer["answer"], "the second one", "{answer}");
        end(second).await;

        let third = daemon(&root, &upstream).await;
        let all = wait_for("the end of everything", async || {
            let all = messages(&third).await;
            let is_over = all.iter().all(|row| row["state"] == "done");
            is_over.then_some(all)
        })
        .await;
        assert_eq!(all.len(), 3, "{is_planned}: {all:?}");
        let asked = asked.lock().unwrap();
        assert_eq!(asked.helper.matches("the second one").count(), 1);
        assert_eq!(asked.chat.matches("41-report").count(), 1);
    }
}

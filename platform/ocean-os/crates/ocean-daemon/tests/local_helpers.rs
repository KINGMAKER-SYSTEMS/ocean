//! Helpers of chats that stay on their owner's own computers, in the real `ocean-daemon`.
//! A hosted model is there for everything that could ask one.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::State,
    http::{header::CONTENT_TYPE, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use fixture_daemon::{fixture_root, start, Daemon};
use ocean_core::wake::MARKER;
use serde_json::{json, Value};

const HERE: &str = "ollama/qwen4:35b";
const ELSEWHERE: &str = "glm/glm-5.4";
/// What the model of every helper is told about its client.
const HELPER: &str = "This chat is a helper";

#[derive(Default)]
struct Servers {
    /// The requests to the hosted model.
    hosted: Vec<String>,
    /// The local model leaves helpers without an answer.
    held: bool,
    /// The local model refuses a request that has these words.
    refused: Option<&'static str>,
}

type Shared = Arc<Mutex<Servers>>;

/// Both models do what the last message says. A chat sends each JSON after `SEND`; a
/// helper reports, or asks first if its task says `ASK`.
fn answered(request: &Value) -> Response {
    let calls = |calls: Vec<(&str, Value)>| {
        let calls = calls.into_iter().enumerate();
        let calls = calls.map(|(index, (name, arguments))| {
            json!({
                "index": index, "id": format!("call-{index}"), "type": "function",
                "function": {"name": name, "arguments": arguments.to_string()},
            })
        });
        let calls: Vec<_> = calls.collect();
        json!({"delta": {"tool_calls": calls}, "finish_reason": "tool_calls"})
    };
    let says = |text: &str| json!({"delta": {"content": text}, "finish_reason": "stop"});
    let all = request.to_string();
    let last = &request["messages"].as_array().unwrap().last().unwrap()["content"];
    let last = last.as_str().map_or(last.to_string(), str::to_owned);
    let choice = if all.contains(HELPER) {
        match all.contains("ASK") {
            true => calls(vec![(
                "session_ask",
                json!({"text": "the secret question"}),
            )]),
            false => says("the secret report"),
        }
    } else if let Some((_, tasks)) = last.split_once("SEND ") {
        let tasks = serde_json::Deserializer::from_str(tasks).into_iter::<Value>();
        let tasks = tasks.map_while(Result::ok);
        calls(tasks.map(|task| ("session_send", task)).collect())
    } else {
        says("done")
    };
    let body = format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [choice]}));
    ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
}

async fn hosted(State(shared): State<Shared>, Json(request): Json<Value>) -> Response {
    shared.lock().unwrap().hosted.push(request.to_string());
    answered(&request)
}

async fn local(State(shared): State<Shared>, Json(request): Json<Value>) -> Response {
    let all = request.to_string();
    while all.contains(HELPER) && shared.lock().unwrap().held {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let refused = shared.lock().unwrap().refused;
    match refused.is_some_and(|words| all.contains(words)) {
        true => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        false => answered(&request),
    }
}

async fn loaded() -> Json<Value> {
    let model = json!({"name": "qwen4:35b", "model": "qwen4:35b", "context_length": 65_536});
    Json(json!({"models": [model]}))
}

async fn shown() -> Json<Value> {
    Json(json!({
        "capabilities": ["completion", "tools"],
        "details": {"format": "gguf"},
    }))
}

struct Fixture {
    daemon: Daemon,
    servers: Shared,
    root: PathBuf,
    _folder: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_settings("").await
    }

    /// With this as the `ocean.toml` of the daemon.
    async fn with_settings(settings: &str) -> Self {
        let servers = Shared::default();
        let routes = Router::new()
            .route("/hosted/chat/completions", post(hosted))
            .route("/ollama/v1/chat/completions", post(local))
            .route("/ollama/api/show", post(shown))
            .route("/ollama/api/ps", get(loaded))
            .with_state(servers.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let root = fixture_root(&folder);
        std::fs::create_dir(root.join("project")).unwrap();
        for (agent, model, local_only) in [
            ("reader", None, false),
            ("cloud", Some(ELSEWHERE), false),
            ("here", Some(HERE), false),
            ("private", Some(HERE), true),
        ] {
            let folder = root.join("agents").join(agent);
            std::fs::create_dir_all(&folder).unwrap();
            let model = model.map(|model| format!("model = '{model}'\n"));
            let config = format!(
                "tools = ['read', 'session_ask']\nlocal_only = {local_only}\n{}",
                model.unwrap_or_default()
            );
            std::fs::write(folder.join("agent.toml"), config).unwrap();
        }
        std::fs::write(root.join("config/ocean.toml"), settings).unwrap();
        let daemon = start(&root, |command| {
            command
                .env("OCEAN_MODEL", HERE)
                .env("OCEAN_OLLAMA_BASE_URL", format!("{base}/ollama/v1"))
                .env("OCEAN_LOCAL_GATE_DIR", root.join("gate"))
                .env("OCEAN_LOCAL_PARALLEL", format!("{base}/ollama/v1=4"))
                .env("OCEAN_PROVIDER_FALLBACK", ELSEWHERE)
                .env("OCEAN_LOCAL_FALLBACK", ELSEWHERE)
                .env("OCEAN_GLM_API_KEY", "fixture-key")
                .env("OCEAN_GLM_BASE_URL", format!("{base}/hosted"))
                .env("OCEAN_AGENTS_DIR", root.join("agents"))
                .env("OCEAN_LONGHOUSE_PREPARE", "0");
        })
        .await;
        Self {
            daemon,
            servers,
            root,
            _folder: folder,
        }
    }

    fn servers(&self, change: impl FnOnce(&mut Servers)) {
        change(&mut self.servers.lock().unwrap());
    }

    /// All that the hosted model was sent since the last time.
    fn hosted(&self) -> String {
        std::mem::take(&mut self.servers.lock().unwrap().hosted).concat()
    }

    async fn send(&self, request: reqwest::RequestBuilder, body: Value) -> Value {
        let answer = request.json(&body).send().await.unwrap();
        answer.json().await.unwrap()
    }

    /// A turn of a person's chat, a new one without an id, until it has ended well. It
    /// sends these tasks or answers. Returns the chat and what was saved of it.
    async fn sends(
        &self,
        chat: Option<&str>,
        tasks: &[Value],
        model: Option<&str>,
    ) -> (String, String) {
        let tasks: Vec<_> = tasks.iter().map(Value::to_string).collect();
        let turn = json!({
            "prompt": format!("SEND {}", tasks.join(" ")), "session_id": chat, "model_id": model,
            "title": "work", "client_type": "tui", "cwd": self.root.join("project"),
        });
        let url = format!("{}/v1/agent/turns", self.daemon.base);
        let ack = self.send(self.daemon.client.post(url), turn).await;
        assert_eq!(ack["ok"], true, "{ack}");
        let chat = ack["session_id"].as_str().unwrap().to_owned();
        let turn = &ack["turn_id"];
        let path = format!("/v1/sessions/{chat}");
        let answer = self.once(&path, |answer| {
            let session = &answer["session"];
            assert_ne!(session["last_turn_status"], "failed", "{session}");
            session["durable_turn"]["request_id"] == *turn
                && session["last_turn_status"] == "completed"
        });
        let saved = answer.await.to_string();
        (chat, saved)
    }

    /// The person chooses a model for the chat itself.
    async fn choose(&self, chat: &str, model: &str) {
        let url = format!("{}/v1/agent/sessions/{chat}/config", self.daemon.base);
        let mut answer = Value::Null;
        // The last turn has saved its end, and may hold the chat for a moment longer.
        for _ in 0..100 {
            let request = self.daemon.client.patch(&url);
            answer = self.send(request, json!({ "model": model })).await;
            let error = answer["error"].as_str().unwrap_or_default();
            if !error.contains("active operation") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(answer["local_only"], model == HERE, "{answer}");
    }

    /// The answer once it is as `wanted`.
    async fn once(&self, path: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        for _ in 0..1200 {
            last = self.daemon.get(path).await.unwrap();
            if wanted(&last) {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{path} never came to that: {last}");
    }

    /// The tasks of all helpers so far, newest first.
    async fn tasks(&self) -> Vec<Value> {
        let answer = self.daemon.get("/v1/messages").await.unwrap();
        let all = answer["messages"].as_array().unwrap().iter();
        let is_task = |row: &&Value| row["kind"] == "task" && !row["parent_id"].is_null();
        all.filter(is_task).cloned().collect()
    }

    /// Wait until no message is open.
    async fn is_over(&self) {
        self.once("/v1/messages", |answer| {
            let all = answer["messages"].as_array().unwrap();
            all.iter().all(|row| !row["finished_ms"].is_null())
        })
        .await;
    }

    async fn saved(&self, chat: &str) -> String {
        let chat = self.daemon.get(&format!("/v1/sessions/{chat}")).await;
        chat.unwrap().to_string()
    }
}

fn task(agent: &str, text: &str) -> Value {
    json!({ "agent": agent, "text": text })
}

/// The whole work of the chat stays: a helper on the model of the chat, also when its
/// model is out of order, and the wake with its result.
#[tokio::test]
async fn a_helper_stays_where_its_chat_stays_whatever_its_agent_says() {
    let fixture = Fixture::new().await;
    let (chat, saved) = fixture.sends(None, &[task("cloud", "look")], None).await;
    let why = "this chat stays on the person's own computers";
    assert!(saved.contains(why) && saved.contains(ELSEWHERE), "{saved}");
    assert_eq!(fixture.tasks().await.len(), 0);

    fixture
        .sends(Some(&chat), &[task("reader", "look")], None)
        .await;
    fixture.is_over().await;
    let saved = fixture.saved(&chat).await;
    assert!(saved.contains("the secret report"), "{saved}");
    let helper = fixture.tasks().await[0]["session_id"].clone();
    let helper = helper.as_str().unwrap();
    let config = format!("/v1/agent/sessions/{helper}/config");
    let config = fixture.daemon.get(&config).await.unwrap().to_string();
    assert!(config.contains("\"local_only\":true"), "{config}");

    // The stand-ins that are set for such a case are hosted.
    fixture.servers(|servers| servers.refused = Some(HELPER));
    fixture
        .sends(Some(&chat), &[task("private", "look again")], None)
        .await;
    fixture.is_over().await;
    assert_eq!(fixture.tasks().await[0]["state"], "failed");
    fixture.servers(|servers| servers.refused = Some(MARKER));
    let (other, _) = fixture.sends(None, &[task("reader", "look")], None).await;
    let path = format!("/v1/sessions/{other}");
    fixture
        .once(&path, |answer| {
            answer["session"]["last_turn_status"] == "failed"
        })
        .await;
    assert_eq!(fixture.hosted(), "");
}

/// The model that the owner has chosen for helpers is hosted.
#[tokio::test]
async fn the_model_for_all_helpers_is_none_for_a_chat_that_stays() {
    let settings = format!("[roles]\nhelper = '{ELSEWHERE}'\n");
    let fixture = Fixture::with_settings(&settings).await;
    let look = [task("reader", "look")];
    let (chat, _) = fixture.sends(None, &look, None).await;
    fixture.is_over().await;
    let saved = fixture.saved(&chat).await;
    assert!(saved.contains("the secret report"), "{saved}");
    assert_eq!(fixture.hosted(), "");

    fixture.choose(&chat, ELSEWHERE).await;
    fixture.sends(Some(&chat), &look, None).await;
    fixture.is_over().await;
    assert!(fixture.hosted().contains(HELPER));
}

/// A report becomes a part of the next request of its chat.
#[tokio::test]
async fn a_helper_that_stays_tells_nothing_to_a_chat_that_does_not() {
    let fixture = Fixture::new().await;
    fixture.servers(|servers| servers.held = true);
    let tasks = [task("reader", "look"), task("reader", "ASK about it")];
    let (chat, _) = fixture.sends(None, &tasks, None).await;
    assert_eq!(fixture.hosted(), "");
    // The person lets the chat leave while both are at work.
    fixture.choose(&chat, ELSEWHERE).await;
    fixture.servers(|servers| servers.held = false);
    let withheld = "What it says stays on the person's own computers";
    let session = fixture
        .once(&format!("/v1/sessions/{chat}"), |answer| {
            answer.to_string().matches(withheld).count() == 2
        })
        .await;
    assert!(!session.to_string().contains("the secret"), "{session}");
    fixture
        .once("/v1/running", |answer| answer["running"] == json!([]))
        .await;
    let hosted = fixture.hosted();
    assert!(hosted.contains(withheld), "{hosted}");
    assert!(!hosted.contains("the secret"), "{hosted}");

    let helper = &fixture.tasks().await[0]["session_id"];
    let more = json!({ "session_id": helper, "text": "more" });
    for again in [more, task("private", "look")] {
        let (_, saved) = fixture.sends(Some(&chat), &[again], None).await;
        let why = "so its report must not come here";
        assert!(saved.contains(why), "{saved}");
    }
    assert_eq!(fixture.tasks().await.len(), 2);
}

/// That its model is a local one is no mark. What it reports may go where its chat is.
#[tokio::test]
async fn a_helper_that_only_runs_here_works_for_any_chat() {
    let fixture = Fixture::new().await;
    let (chat, _) = fixture
        .sends(None, &[task("here", "look")], Some(ELSEWHERE))
        .await;
    fixture.is_over().await;
    let hosted = fixture.hosted();
    assert!(hosted.contains("the secret report"), "{hosted}");
    let helper = &fixture.tasks().await[0]["session_id"];
    let more = json!({ "session_id": helper, "text": "look again" });
    fixture.sends(Some(&chat), &[more], None).await;
    fixture.is_over().await;
    let tasks = fixture.tasks().await;
    let states: Vec<_> = tasks.iter().map(|task| &task["state"]).collect();
    assert_eq!(states, ["done", "done"]);
}

#[tokio::test]
async fn an_answer_does_not_leave_with_a_helper_that_runs_elsewhere() {
    let fixture = Fixture::new().await;
    let (chat, _) = fixture
        .sends(None, &[task("cloud", "ASK about it")], Some(ELSEWHERE))
        .await;
    let task = fixture.tasks().await[0]["id"].clone();
    let path = format!("/v1/messages/{}", task.as_str().unwrap());
    let asked = |message: &Value| !message["question"].is_null();
    let question = fixture.once(&path, asked).await["question"]["id"].clone();
    fixture
        .once("/v1/running", |answer| answer["running"] == json!([]))
        .await;
    fixture.choose(&chat, HERE).await;
    fixture.hosted();

    let answer = json!({ "reply_to": question, "text": "the secret answer" });
    let (_, saved) = fixture.sends(Some(&chat), &[answer], None).await;
    assert!(saved.contains("an answer would leave them"), "{saved}");
    assert_eq!(fixture.hosted(), "");
}

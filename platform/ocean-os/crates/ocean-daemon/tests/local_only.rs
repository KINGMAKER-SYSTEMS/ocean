//! Chats and rooms that stay on their owner's own computers, in the real
//! `ocean-daemon`. A hosted model is there for everything that could ask one.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::{Path, State},
    http::{header::CONTENT_TYPE, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get, post},
    Json, Router,
};
use fixture_daemon::{fixture_root, start, Daemon};
use serde_json::{json, Value};

const HERE: &str = "ollama/qwen4:35b";
const ELSEWHERE: &str = "glm/glm-5.4";

#[derive(Default)]
struct Servers {
    /// The paths of all requests to the hosted provider, and what they said.
    hosted: Vec<(String, Value)>,
    /// The requests to the local model.
    local: Vec<Value>,
    /// The local server is out of order.
    broken: bool,
    /// The window with which the local model is loaded, and with which it is loaded
    /// again after its next answer.
    window: usize,
    next_window: Option<usize>,
    /// Requests with more than the window had room for. Ollama says nothing of them.
    cut: usize,
}

type Shared = Arc<Mutex<Servers>>;

fn answered(text: &str) -> Response {
    let choice = json!({"delta": {"content": text}, "finish_reason": "stop"});
    streamed(choice)
}

fn streamed(choice: Value) -> Response {
    let body = format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [choice]}));
    ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
}

async fn hosted(State(shared): State<Shared>, Path(path): Path<String>, body: String) -> Response {
    let body = serde_json::from_str(&body).unwrap_or_default();
    shared.lock().unwrap().hosted.push((path, body));
    answered("the hosted model says so")
}

/// The local model runs one command when it is asked to work, and then answers.
async fn local(State(shared): State<Shared>, Json(request): Json<Value>) -> Response {
    let mut shared = shared.lock().unwrap();
    shared.local.push(request.clone());
    if shared.broken {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    // Four characters to a token, which is less than most text has.
    if request.to_string().len() / 4 > shared.window {
        shared.cut += 1;
    }
    if let Some(window) = shared.next_window.take() {
        shared.window = window;
    }
    let format = &request["response_format"]["json_schema"];
    if format["name"] == "chat_title" {
        return answered(r#"{"title": "Paint the lighthouse"}"#);
    }
    let messages = request["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    let asked = last["role"] == "user" && last.to_string().contains("please work");
    if !asked || request["tools"].is_null() {
        return answered("all done");
    }
    let arguments = json!({"command": "echo ran >> ran.txt"}).to_string();
    let function = json!({"name": "bash", "arguments": arguments});
    let call = json!({"index": 0, "id": "call_1", "type": "function", "function": function});
    streamed(json!({"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}))
}

async fn loaded(State(shared): State<Shared>) -> Json<Value> {
    let window = shared.lock().unwrap().window;
    let model = json!({"name": "qwen4:35b", "model": "qwen4:35b", "context_length": window});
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
        let servers = Shared::default();
        servers.lock().unwrap().window = 65_536;
        let routes = Router::new()
            .route("/hosted/{*path}", any(hosted))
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
        // Everything that asks a model of its own asks the hosted one.
        let roles = format!(
            "[roles]\nadvisor = \"{ELSEWHERE}\"\nsummarize = \"{ELSEWHERE}\"\nfast = \"{ELSEWHERE}\"\n"
        );
        std::fs::write(root.join("config/ocean.toml"), roles).unwrap();
        let daemon = start(&root, |command| {
            command
                .env("OCEAN_MODEL", HERE)
                .env("OCEAN_OLLAMA_BASE_URL", format!("{base}/ollama/v1"))
                .env("OCEAN_LOCAL_GATE_DIR", root.join("gate"))
                .env("OCEAN_PROVIDER_FALLBACK", ELSEWHERE)
                .env("OCEAN_LOCAL_FALLBACK", ELSEWHERE)
                .env("OCEAN_GLM_API_KEY", "fixture-key")
                .env("OCEAN_GLM_BASE_URL", format!("{base}/hosted"))
                .env("OCEAN_YOLO", "1");
        })
        .await;
        Self {
            daemon,
            servers,
            root,
            _folder: folder,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.daemon.base)
    }

    async fn send(&self, request: reqwest::RequestBuilder, body: Value) -> (u16, Value) {
        let answer = request.json(&body).send().await.unwrap();
        (answer.status().as_u16(), answer.json().await.unwrap())
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let request = self.daemon.client.post(self.url(path));
        self.send(request, body).await
    }

    /// A turn of a person's chat, a new one without an id, until it ended. Returns the
    /// chat as it is then.
    async fn turn(&self, chat: Option<&str>, prompt: &str, more: Value) -> Value {
        let mut turn = json!({
            "prompt": prompt,
            "cwd": self.root.join("project"),
            "client_type": "tui",
            "session_id": chat,
        });
        let more = more.as_object().cloned().unwrap_or_default();
        turn.as_object_mut().unwrap().extend(more);
        let (_, ack) = self.post("/v1/agent/turns", turn).await;
        assert_eq!(ack["ok"], true, "{ack}");
        let path = format!("/v1/sessions/{}", ack["session_id"].as_str().unwrap());
        let ended = |answer: &Value| answer["session"]["last_turn_status"] != "running";
        self.once(&path, ended).await["session"].clone()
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

    /// Wait until so many advisors of finished turns were refused.
    async fn refused_advisors(&self, count: usize) {
        let line = format!("ocean_advisor_outcomes_total{{outcome=\"provider_error\"}} {count}\n");
        for _ in 0..1200 {
            let metrics = self.daemon.client.get(self.url("/metrics")).send().await;
            if metrics.unwrap().text().await.unwrap().contains(&line) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the advisor was not refused {count} times");
    }

    fn hosted(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut self.servers.lock().unwrap().hosted)
    }

    fn nothing_left(&self) {
        let hosted = self.hosted();
        assert!(hosted.is_empty(), "{hosted:?}");
    }

    /// What the owner is told of the mark while `doing` runs.
    async fn told(&self, doing: impl std::future::Future<Output = ()>) -> Vec<String> {
        let events = self.daemon.client.get(self.url("/v1/agent/events?all=1"));
        let mut events = events.send().await.unwrap();
        doing.await;
        let mut text = String::new();
        while let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_secs(2), events.chunk()).await
        {
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
        let lines = text
            .lines()
            .filter(|line| line.contains("ocean.local_only"));
        let texts = lines.filter_map(|line| {
            let event: Value = serde_json::from_str(line.strip_prefix("data:")?).ok()?;
            let event = if event["event"].is_object() {
                event["event"].clone()
            } else {
                event
            };
            Some(event["payload"]["text"].as_str()?.to_owned())
        });
        texts.collect()
    }
}

/// Its title comes from its own model. Its advisor, a stand-in and a role that name a
/// hosted model get nothing.
#[tokio::test]
async fn a_local_chat_makes_no_hosted_request() {
    let fixture = Fixture::new().await;
    let chat = fixture.turn(None, "secrets: please work", json!({})).await;
    assert_eq!(chat["last_turn_status"], "completed", "{chat}");
    let id = chat["id"].as_str().unwrap().to_owned();
    let path = format!("/v1/sessions/{id}");
    let titled = |answer: &Value| answer["session"]["title"] == "Paint the lighthouse";
    fixture.once(&path, titled).await;
    fixture.refused_advisors(1).await;
    let config = format!("/v1/agent/sessions/{id}/config");
    let config = fixture.daemon.get(&config).await.unwrap();
    assert!(
        config.to_string().contains("\"local_only\":true"),
        "{config}"
    );

    // A role that a program sends is no choice of a person.
    let chat = fixture
        .turn(Some(&id), "more secrets", json!({"role": "fast"}))
        .await;
    assert_eq!(chat["last_turn_status"], "failed", "{chat}");

    // A voice chat about it would tell its model what the chat says.
    for path in ["client-secret", "session"] {
        let body = json!({"session_id": id, "offer_sdp": "v=0"});
        let path = format!("/v1/voice/realtime/{path}");
        let (status, answer) = fixture.post(&path, body).await;
        assert_eq!(status, 409, "{answer}");
        assert!(answer["error"].to_string().contains("stays on your own"));
    }

    fixture.servers.lock().unwrap().broken = true;
    let chat = fixture.turn(Some(&id), "more secrets", json!({})).await;
    assert_eq!(chat["last_turn_status"], "failed", "{chat}");
    fixture.nothing_left();
}

#[tokio::test]
async fn a_person_who_chooses_a_hosted_model_lets_the_chat_leave() {
    let fixture = Fixture::new().await;
    let mut id = String::new();
    let told = fixture.told(async {
        let chat = fixture.turn(None, "secrets: please work", json!({})).await;
        id = chat["id"].as_str().unwrap().to_owned();
    });
    let told = told.await;
    assert_eq!(told, ["This chat stays on your own computers."]);
    fixture.refused_advisors(1).await;
    fixture.nothing_left();

    // The model that a client still has from another chat is no choice for this one.
    let chat = fixture
        .turn(Some(&id), "go on", json!({"model_id": ELSEWHERE}))
        .await;
    assert_eq!(chat["last_turn_status"], "failed", "{chat}");
    let error = chat["last_turn_error"].to_string();
    assert!(
        error.contains("choose a hosted one to let the chat leave"),
        "{chat}"
    );
    fixture.nothing_left();

    let choose = async |model: &str| {
        let config = fixture.url(&format!("/v1/agent/sessions/{id}/config"));
        let request = fixture.daemon.client.patch(config);
        let (status, answer) = fixture.send(request, json!({ "model": model })).await;
        assert_eq!(status, 200, "{answer}");
    };
    let told = fixture.told(choose(ELSEWHERE)).await;
    assert_eq!(told, ["This chat no longer stays on your own computers."]);
    let chat = fixture.turn(Some(&id), "go on", json!({})).await;
    assert_eq!(chat["last_turn_status"], "completed", "{chat}");
    let hosted = fixture.hosted();
    let asked = hosted.iter().any(|(path, body)| {
        path == "chat/completions" && body.to_string().contains("secrets: please work")
    });
    assert!(asked, "{hosted:?}");
    let voice = json!({"session_id": id, "offer_sdp": "v=0"});
    let (status, answer) = fixture.post("/v1/voice/realtime/session", voice).await;
    assert_eq!(status, 502, "only a login is missing: {answer}");
    let told = fixture.told(choose(HERE)).await;
    assert_eq!(told, ["This chat stays on your own computers."]);
}

#[tokio::test]
async fn a_room_that_stays_is_not_summarized_elsewhere() {
    let fixture = Fixture::new().await;
    let room = json!({"key": "den", "name": "Den"});
    let (status, answer) = fixture.post("/v1/rooms/persistent", room).await;
    assert!((200..300).contains(&status), "{answer}");
    let prefs = fixture.url("/v1/rooms/persistent/den/prefs");
    let mark = |local_only: bool| {
        let request = fixture.daemon.client.put(&prefs);
        fixture.send(request, json!({"local_only": local_only}))
    };
    let summarize = || {
        let body = json!({"requested_by": "nobody"});
        fixture.post("/v1/rooms/persistent/den/summarize", body)
    };
    assert_eq!(mark(true).await.1["prefs"]["local_only"], true);
    let (status, answer) = summarize().await;
    assert_eq!((status, &answer["code"]), (409, &json!("local_only")));
    let error = answer["error"].as_str().unwrap();
    assert!(error.contains("glm/glm-5.4 runs elsewhere"), "{error}");
    // Without the mark only the unknown requester is in the way.
    mark(false).await;
    assert_ne!(summarize().await.1["code"], "local_only");
    fixture.nothing_left();
}

/// The model is unloaded while a command runs, and comes back with less room.
#[tokio::test]
async fn a_turn_fits_its_history_to_a_model_that_was_loaded_again_with_less_room() {
    let fixture = Fixture::new().await;
    let long = "an old story about a lighthouse ".repeat(1_200);
    let mut id = None;
    for _ in 0..4 {
        let chat = fixture.turn(id.as_deref(), &long, json!({})).await;
        assert_eq!(chat["last_turn_status"], "completed", "{chat}");
        id = chat["id"].as_str().map(str::to_owned);
    }
    {
        let mut servers = fixture.servers.lock().unwrap();
        servers.local.clear();
        servers.next_window = Some(24_576);
    }
    let chat = fixture.turn(id.as_deref(), "please work", json!({})).await;
    assert_eq!(chat["last_turn_status"], "completed", "{chat}");
    let ran = std::fs::read_to_string(fixture.root.join("project/ran.txt")).unwrap();
    assert_eq!(ran, "ran\n", "a finished round is not run again");
    let servers = fixture.servers.lock().unwrap();
    let sizes: Vec<_> = servers
        .local
        .iter()
        .map(|it| it.to_string().len())
        .collect();
    assert_eq!(servers.cut, 0, "{sizes:?}");
    assert!(
        sizes[0] / 4 > 24_576,
        "the test needs a longer history: {sizes:?}"
    );
}

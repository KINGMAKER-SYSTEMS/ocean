//! #2838 — a prompt whose turn POST fails before the turn starts is sent again under its
//! `message_id`; a refusal from the daemon is not. The real `ocean-acp` talks to a fake
//! daemon over stdio, as in `editor_permissions.rs`.

use std::{
    convert::Infallible,
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{
    body::Body,
    http::StatusCode,
    response::{sse::Event, IntoResponse, Response, Sse},
    routing::{get, post},
    Json, Router,
};
use ocean_agent_sdk::{AgentSessionId, AgentTurnEvent, AgentTurnId, AgentTurnStatus};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{broadcast, mpsc},
    time::timeout,
};
use tokio_stream::{wrappers::BroadcastStream, StreamExt as _};
use uuid::Uuid;

const SESSION: Uuid = Uuid::from_u128(1);
const TURN: Uuid = Uuid::from_u128(2);

async fn soon<T>(what: impl std::future::Future<Output = T>) -> T {
    timeout(Duration::from_secs(20), what)
        .await
        .expect("nothing came")
}

/// How the daemon answers the first POST of a turn. Every later one completes the turn.
#[derive(Clone, Copy)]
enum First {
    /// The connection breaks before an answer is complete.
    Breaks,
    /// The daemon refuses the turn.
    Refuses,
}

fn event(event: &AgentTurnEvent) -> String {
    serde_json::to_string(event).unwrap()
}

async fn daemon(first: First) -> (String, mpsc::UnboundedReceiver<Value>) {
    let (agent, _) = broadcast::channel::<String>(16);
    let (control, _) = broadcast::channel::<String>(16);
    let (turn_tx, turns) = mpsc::unbounded_channel();
    let posts = Arc::new(AtomicUsize::new(0));
    let feed =
        |events: &broadcast::Sender<String>| {
            let events = events.clone();
            get(move || async move {
                Sse::new(BroadcastStream::new(events.subscribe()).map(|event| {
                    Ok::<_, Infallible>(Event::default().data(event.expect("no lag")))
                }))
            })
        };
    let events = agent.clone();
    let turn = move |Json(turn): Json<Value>| async move {
        turn_tx.send(turn).unwrap();
        if posts.fetch_add(1, Ordering::SeqCst) == 0 {
            return match first {
                First::Breaks => {
                    let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
                    let lost = tokio_stream::iter([Err::<Vec<u8>, _>(reset)]);
                    Response::new(Body::from_stream(lost))
                }
                First::Refuses => (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "cwd is not a workspace" })),
                )
                    .into_response(),
            };
        }
        let (turn_id, session_id) = (AgentTurnId(TURN), AgentSessionId(SESSION));
        let started = AgentTurnEvent::TurnStarted {
            turn_id,
            session_id,
            model: None,
        };
        let finished = AgentTurnEvent::TurnFinished {
            session_id,
            turn_id,
            status: AgentTurnStatus::Completed,
            error: None,
            stop_reason: None,
            model_rounds: None,
            wall_ms: None,
            output_tokens: None,
            input_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: None,
            tokens_per_second: None,
            context_usage: None,
        };
        for ev in [started, finished] {
            events.send(event(&ev)).unwrap();
        }
        Json(json!({
            "ok": true, "turn_id": TURN, "session_id": SESSION,
            "status": "completed", "event_id_prefix": "fixture",
        }))
        .into_response()
    };
    let app = Router::new()
        .route("/v1/agent/events", feed(&agent))
        .route("/v1/events", feed(&control))
        .route(
            "/v1/agent/sessions",
            post(|| async { Json(json!({ "session_id": SESSION, "cwd": "/proj" })) }),
        )
        .route("/v1/agent/turns", post(turn));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, turns)
}

struct Editor {
    _bridge: Child,
    to_bridge: ChildStdin,
    from_bridge: Lines<BufReader<ChildStdout>>,
}

impl Editor {
    fn start(url: &str, config: &Path) -> Self {
        let mut bridge = Command::new(env!("CARGO_BIN_EXE_ocean-acp"))
            .args(["--daemon-url", url])
            .env("NO_PROXY", "*")
            .env("OCEAN_CONFIG_DIR", config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Self {
            to_bridge: bridge.stdin.take().unwrap(),
            from_bridge: BufReader::new(bridge.stdout.take().unwrap()).lines(),
            _bridge: bridge,
        }
    }

    async fn send(&mut self, mut message: Value) {
        message["jsonrpc"] = "2.0".into();
        self.to_bridge
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn receive(&mut self) -> Value {
        let line = soon(self.from_bridge.next_line()).await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({ "id": id, "method": method, "params": params }))
            .await;
        loop {
            let answer = self.receive().await;
            if answer["id"] == id {
                return answer;
            }
        }
    }

    /// Open a chat and write one prompt in it; return the answer to the prompt.
    async fn prompt(&mut self) -> Value {
        let client = json!({ "protocolVersion": 1, "clientCapabilities": {} });
        self.call(1, "initialize", client).await;
        let chat = json!({ "cwd": "/proj", "mcpServers": [] });
        let session = self.call(2, "session/new", chat).await["result"]["sessionId"].clone();
        let prompt = [json!({ "type": "text", "text": "land it" })];
        let params = json!({ "sessionId": session, "prompt": prompt });
        self.call(3, "session/prompt", params).await
    }
}

#[tokio::test]
async fn a_turn_post_lost_before_the_turn_started_is_sent_again_under_its_id() {
    let (url, mut turns) = daemon(First::Breaks).await;
    let config = tempfile::tempdir().unwrap();
    let answer = Editor::start(&url, config.path()).prompt().await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");

    let first = soon(turns.recv()).await.unwrap();
    let again = soon(turns.recv()).await.unwrap();
    assert!(first["message_id"].is_string(), "{first}");
    assert!(first["decision_token"].is_string(), "{first}");
    assert_eq!(again["message_id"], first["message_id"]);
    assert_eq!(again["decision_token"], first["decision_token"]);
    assert_eq!(again["prompt"], "land it");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        turns.try_recv().is_err(),
        "the prompt is sent twice at most"
    );
}

#[tokio::test]
async fn a_refused_turn_is_reported_without_a_second_post() {
    let (url, mut turns) = daemon(First::Refuses).await;
    let config = tempfile::tempdir().unwrap();
    let answer = Editor::start(&url, config.path()).prompt().await;
    assert_eq!(answer["result"]["stopReason"], "refusal", "{answer}");

    soon(turns.recv()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(turns.try_recv().is_err(), "a refusal is not sent again");
}

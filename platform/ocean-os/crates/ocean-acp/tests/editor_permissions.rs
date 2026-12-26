//! What the editor sees of a permission question, and what the daemon hears back and
//! hears of a chosen model, with the real `ocean-acp` between them over stdio.

use std::{
    convert::Infallible,
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{
    extract::Path as UrlPath,
    http::{HeaderMap, StatusCode, Uri},
    response::sse::{Event, Sse},
    routing::{get, post},
    Json, Router,
};
use ocean_agent_sdk::{
    AgentSessionId, AgentTurnEvent, AgentTurnId, AgentTurnStatus, ToolCall, ToolCallId,
};
use ocean_core::{EventEnvelope, OceanEvent};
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
const FIRST: Uuid = Uuid::from_u128(3);
const SECOND: Uuid = Uuid::from_u128(4);
const THIRD: Uuid = Uuid::from_u128(7);

async fn soon<T>(what: impl std::future::Future<Output = T>) -> T {
    timeout(Duration::from_secs(20), what)
        .await
        .expect("nothing came")
}

struct Daemon {
    url: String,
    agent: broadcast::Sender<String>,
    control: broadcast::Sender<String>,
    turns: mpsc::UnboundedReceiver<Value>,
    decisions: mpsc::UnboundedReceiver<Value>,
    /// The models that were chosen for the chat.
    chosen: mpsc::UnboundedReceiver<Value>,
}

impl Daemon {
    async fn start() -> Self {
        let (agent, _) = broadcast::channel(16);
        let (control, _) = broadcast::channel(16);
        let (turn_tx, turns) = mpsc::unbounded_channel();
        let (decision_tx, decisions) = mpsc::unbounded_channel();
        let (chosen_tx, chosen) = mpsc::unbounded_channel();
        let busy = Arc::new(AtomicBool::new(true));
        // The last turn has not quite left the chat.
        let choose = move |Json(choice): Json<Value>| async move {
            if busy.swap(false, Ordering::SeqCst) {
                return StatusCode::CONFLICT;
            }
            chosen_tx.send(choice).unwrap();
            StatusCode::OK
        };
        let feed = |events: &broadcast::Sender<String>| {
            let events = events.clone();
            get(move || async move {
                Sse::new(BroadcastStream::new(events.subscribe()).map(|event| {
                    Ok::<_, Infallible>(Event::default().data(event.expect("no lag")))
                }))
            })
        };
        let app = Router::new()
            .route("/v1/agent/events", feed(&agent))
            .route("/v1/events", feed(&control))
            .route(
                "/v1/agent/sessions",
                post(|| async { Json(json!({ "session_id": SESSION, "cwd": "/proj" })) }),
            )
            .route(
                "/v1/agent/sessions/{id}/config",
                get(|| async { Json(json!({ "local_only": true })) }).patch(choose),
            )
            .route(
                "/v1/agent/turns",
                // Like the daemon, which answers only when the turn is over.
                post(
                    move |headers: HeaderMap, Json(mut turn): Json<Value>| async move {
                        let key = headers.get("x-ocean-operator");
                        turn["owner_key"] = key.map(|key| key.to_str().unwrap()).into();
                        turn_tx.send(turn).unwrap();
                        std::future::pending::<()>().await
                    },
                ),
            )
            .route(
                "/v1/jobs",
                get(|uri: Uri| async move {
                    assert_eq!(
                        uri.query().unwrap(),
                        format!("session_id={SESSION}&running=true")
                    );
                    Json(json!({ "ok": true, "jobs": [{
                        "job": 12, "command": "make all", "state": "running",
                        "background": true, "started_ms": 1,
                    }] }))
                }),
            )
            .route(
                "/v1/jobs/{n}/stop",
                post(|UrlPath(number): UrlPath<i64>| async move {
                    match number {
                        12 => (
                            StatusCode::OK,
                            Json(json!({ "job": { "state": "stopped" } })),
                        ),
                        _ => (
                            StatusCode::NOT_FOUND,
                            Json(json!({ "ok": false, "error": "job_not_found" })),
                        ),
                    }
                }),
            )
            .route(
                "/v1/permissions/{id}/decision",
                post(move |Json(decision): Json<Value>| async move {
                    decision_tx.send(decision).unwrap();
                    Json(json!({ "ok": true }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            agent,
            control,
            turns,
            decisions,
            chosen,
        }
    }

    fn tell(&self, permission_id: Uuid, event: OceanEvent) {
        let mut envelope = EventEnvelope::new(event);
        envelope.request_id = Some(TURN);
        envelope.permission_id = Some(permission_id);
        self.control
            .send(serde_json::to_string(&envelope).unwrap())
            .unwrap();
    }

    fn ask(&self, permission_id: Uuid) {
        self.ask_about(permission_id, "land_pr", false);
    }

    fn ask_about(&self, permission_id: Uuid, tool: &str, can_always_allow: bool) {
        self.tell(
            permission_id,
            OceanEvent::PermissionRequest {
                tool: tool.into(),
                reason: format!("permission required for {tool}"),
                args: json!({ "number": 7 }),
                person_required: !can_always_allow,
                can_always_allow,
            },
        );
    }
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
        let answer = self.receive().await;
        assert_eq!(answer["id"], id, "{answer}");
        answer["result"].clone()
    }

    /// Open a chat, and return its id.
    async fn open(&mut self) -> Value {
        let client = json!({ "protocolVersion": 1, "clientCapabilities": {} });
        self.call(1, "initialize", client).await;
        let chat = json!({ "cwd": "/proj", "mcpServers": [] });
        let session = self.call(2, "session/new", chat).await["sessionId"].clone();
        let offered = self.receive().await;
        let update = &offered["params"]["update"];
        assert_eq!(offered["params"]["sessionId"], session, "{offered}");
        assert_eq!(update["sessionUpdate"], "available_commands_update");
        assert_eq!(update["availableCommands"][0]["name"], "jobs", "{offered}");
        session
    }

    async fn prompt(&mut self, session: &Value) {
        self.write(session, "land it").await;
    }

    async fn write(&mut self, session: &Value, text: &str) {
        let prompt = [json!({ "type": "text", "text": text })];
        let params = json!({ "sessionId": session, "prompt": prompt });
        self.send(json!({ "id": 3, "method": "session/prompt", "params": params }))
            .await;
    }

    async fn allow(&mut self, question: &Value) {
        self.choose(question, "allow_once").await;
    }

    /// Take the option of this kind, as an editor does.
    async fn choose(&mut self, question: &Value, kind: &str) {
        let mut options = question["params"]["options"].as_array().unwrap().iter();
        let option = options.find(|option| option["kind"] == kind).unwrap();
        let outcome = json!({ "outcome": "selected", "optionId": option["optionId"] });
        self.send(json!({ "id": question["id"], "result": { "outcome": outcome } }))
            .await;
    }
}

/// A chat that stays on local models may leave them once its model was chosen, and the
/// daemon takes a choice only between two turns.
#[tokio::test]
async fn a_chosen_model_reaches_the_daemon_before_the_next_turn() {
    let mut daemon = Daemon::start().await;
    let config = tempfile::tempdir().unwrap();
    let mut editor = Editor::start(&daemon.url, config.path());
    let session = editor.open().await;
    let mode = json!({ "sessionId": session, "modeId": "xai/grok-4.7" });
    editor
        .send(json!({ "id": 9, "method": "session/set_mode", "params": mode }))
        .await;
    editor.prompt(&session).await;
    let turn = soon(daemon.turns.recv()).await.unwrap();
    assert_eq!(turn["model_id"], "xai/grok-4.7", "{turn}");
    let chosen = daemon.chosen.try_recv().expect("the turn came first");
    assert_eq!(chosen, json!({ "model": "xai/grok-4.7" }));
}

/// The daemon answers `/jobs`, and no turn runs for it.
#[tokio::test]
async fn the_editor_lists_and_stops_commands_in_the_background() {
    let mut daemon = Daemon::start().await;
    let config = tempfile::tempdir().unwrap();
    let mut editor = Editor::start(&daemon.url, config.path());
    let session = editor.open().await;
    for (text, says) in [
        ("/jobs", "`make all`"),
        ("/jobs stop 12", "Job 12: stopped."),
        ("/jobs stop 13", "there is no job with this number"),
        ("/jobs please", "/jobs stop <number>"),
    ] {
        editor.write(&session, text).await;
        let said = editor.receive().await;
        let update = &said["params"]["update"];
        assert_eq!(update["sessionUpdate"], "agent_message_chunk", "{said}");
        let words = update["content"]["text"].as_str().unwrap();
        assert!(words.contains(says), "{text}: {words}");
        let answer = editor.receive().await;
        assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    }
    assert!(daemon.turns.try_recv().is_err());
}

#[tokio::test]
async fn a_question_that_ocean_closed_makes_way_for_the_next_one() {
    let mut daemon = Daemon::start().await;
    let config = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = config.path().join("operator.key");
        std::fs::write(&file, "the-key-of-the-owner").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut editor = Editor::start(&daemon.url, config.path());
    let session = editor.open().await;
    editor.prompt(&session).await;
    let turn = soon(daemon.turns.recv()).await.unwrap();
    // It proves that a person waits for this turn.
    #[cfg(unix)]
    assert_eq!(turn["owner_key"], "the-key-of-the-owner");
    let (session_id, turn_id) = (AgentSessionId(SESSION), AgentTurnId(TURN));
    // The stream starts with a command of a turn that somebody else began.
    let running = AgentTurnEvent::ToolCallStarted {
        session_id,
        turn_id: AgentTurnId(Uuid::from_u128(5)),
        call: ToolCall {
            id: ToolCallId(Uuid::from_u128(6)),
            name: "bash".into(),
            args_json: json!({}),
        },
        started_at_ms: Some(1),
    };
    let started = AgentTurnEvent::TurnStarted {
        turn_id,
        session_id,
        model: None,
    };
    for event in [running, started] {
        let event = serde_json::to_string(&event).unwrap();
        daemon.agent.send(event).unwrap();
    }

    daemon.ask(FIRST);
    let first = editor.receive().await;
    assert_eq!(first["method"], "session/request_permission", "{first}");
    assert_eq!(
        first["params"]["toolCall"]["toolCallId"],
        FIRST.to_string(),
        "{first}"
    );

    daemon.tell(
        FIRST,
        OceanEvent::PermissionDecision {
            allowed: false,
            reason: Some("nobody answered in ten minutes".into()),
            device: None,
        },
    );
    let closed = editor.receive().await;
    let update = &closed["params"]["update"];
    assert_eq!(update["sessionUpdate"], "tool_call_update", "{closed}");
    assert_eq!(update["toolCallId"], FIRST.to_string(), "{closed}");
    assert_eq!(update["status"], "failed", "{closed}");
    assert_eq!(
        update["title"], "land_pr: permission required for land_pr",
        "{closed}"
    );
    assert_eq!(
        update["content"][0]["content"]["text"], "nobody answered in ten minutes",
        "{closed}"
    );

    daemon.ask(SECOND);
    let second = editor.receive().await;
    assert_eq!(
        second["params"]["toolCall"]["toolCallId"],
        SECOND.to_string(),
        "{second}"
    );

    // The late answer goes nowhere. The one that counts reaches the daemon.
    editor.allow(&first).await;
    editor.allow(&second).await;
    let decision = soon(daemon.decisions.recv()).await.unwrap();
    assert_eq!(decision["permission_id"], SECOND.to_string(), "{decision}");
    assert_eq!(decision["decision"], "allow", "{decision}");
    assert_eq!(decision["by_person"], true, "{decision}");
    assert_eq!(decision["decision_token"], turn["decision_token"]);

    daemon.ask_about(THIRD, "bash", true);
    let third = editor.receive().await;
    let title = third["params"]["toolCall"]["title"].as_str().unwrap();
    assert!(title.starts_with("bash: Run in /proj\n"), "{third}");
    editor.choose(&third, "allow_always").await;
    let decision = soon(daemon.decisions.recv()).await.unwrap();
    assert_eq!(decision["permission_id"], THIRD.to_string(), "{decision}");
    assert_eq!(decision["decision"], "allow_session", "{decision}");
    assert_eq!(decision["by_person"], true, "{decision}");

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
    daemon
        .agent
        .send(serde_json::to_string(&finished).unwrap())
        .unwrap();
    let answer = editor.receive().await;
    assert_eq!(answer["id"], 3, "{answer}");
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    assert!(daemon.decisions.try_recv().is_err());
}

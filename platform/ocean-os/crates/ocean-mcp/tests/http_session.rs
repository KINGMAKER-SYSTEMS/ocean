//! The streamable HTTP client against a fake server on a loopback port:
//! sessions, the version header, the event stream, stopped calls, questions
//! from the server, broken replies and redirects.

use std::collections::HashMap;
use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, post};
use axum::{Json, Router};
use futures_util::{stream, StreamExt};
use ocean_mcp::{McpClient, McpProvider, McpServerConfig, McpTransportKind};
use ocean_runtime::capability::{CapabilityProvider, SessionContext, SharedTool};
use serde_json::{json, Value};
use tokio::sync::{broadcast, oneshot};

const LIMIT: Duration = Duration::from_secs(10);

/// One request as the server saw it.
#[derive(Clone, Debug)]
struct Seen {
    /// The JSON-RPC method, `GET`, or `reply` for an answer of the client.
    what: String,
    body: Value,
    session: Option<String>,
    version: Option<String>,
}

struct Fake {
    version: &'static str,
    /// Announce tool changes, on a GET stream.
    changes: bool,
    state: Mutex<FakeState>,
    announce: broadcast::Sender<()>,
}

#[derive(Default)]
struct FakeState {
    seen: Vec<Seen>,
    sessions: usize,
    session: Option<String>,
    /// Forget every session as soon as it exists.
    forgetful: bool,
    tools: Vec<&'static str>,
    runs: usize,
    questions: HashMap<String, oneshot::Sender<Value>>,
}

impl Fake {
    fn new(version: &'static str) -> Self {
        Self {
            version,
            changes: false,
            state: Mutex::new(FakeState {
                tools: vec!["run", "hang", "ask", "break_off"],
                ..Default::default()
            }),
            announce: broadcast::channel(4).0,
        }
    }

    fn seen(&self, what: &str) -> Vec<Seen> {
        let state = self.state.lock().unwrap();
        let seen = state.seen.iter().filter(|seen| seen.what == what);
        seen.cloned().collect()
    }

    async fn wait_for(&self, what: &str, count: usize) -> Vec<Seen> {
        tokio::time::timeout(LIMIT, async {
            while self.seen(what).len() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {count} x {what}"));
        self.seen(what)
    }
}

async fn serve(fake: Fake) -> (Arc<Fake>, String) {
    let fake = Arc::new(fake);
    let app = Router::new()
        .route("/mcp", post(on_post).get(on_get).delete(|| async {}))
        .with_state(fake.clone());
    (fake, listen(app).await + "/mcp")
}

/// Each test's runtime ends its servers.
async fn listen(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

fn note(fake: &Fake, headers: &HeaderMap, what: &str, body: Value) -> bool {
    let header = |name: &str| Some(headers.get(name)?.to_str().unwrap().to_string());
    let seen = Seen {
        what: what.into(),
        body,
        session: header("Mcp-Session-Id"),
        version: header("MCP-Protocol-Version"),
    };
    let mut state = fake.state.lock().unwrap();
    let known = seen.session == state.session;
    state.seen.push(seen);
    known
}

async fn on_get(State(fake): State<Arc<Fake>>, headers: HeaderMap) -> Response {
    note(&fake, &headers, "GET", Value::Null);
    if !fake.changes {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let changes = stream::unfold(fake.announce.subscribe(), |mut changes| async move {
        changes.recv().await.ok()?;
        let change = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
        Some((event(change), changes))
    });
    Sse::new(changes).into_response()
}

fn event(message: Value) -> Result<Event, Infallible> {
    Ok(Event::default().data(message.to_string()))
}

async fn on_post(
    State(fake): State<Arc<Fake>>,
    headers: HeaderMap,
    Json(message): Json<Value>,
) -> Response {
    let method = message["method"].as_str().unwrap_or("reply").to_string();
    let known = note(&fake, &headers, &method, message.clone());
    let id = message["id"].clone();
    let answer = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});

    if method == "initialize" {
        let mut state = fake.state.lock().unwrap();
        state.sessions += 1;
        let session = format!("session-{}", state.sessions);
        state.session = Some(session.clone());
        let result = json!({
            "protocolVersion": fake.version,
            "capabilities": {"tools": {"listChanged": fake.changes}},
            "serverInfo": {"name": "fake", "version": "1"},
        });
        return ([("Mcp-Session-Id", session)], Json(answer(result))).into_response();
    }
    let forgetful = fake.state.lock().unwrap().forgetful;
    if !known || (forgetful && method.starts_with("tools/")) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match (method.as_str(), message["params"]["name"].as_str()) {
        ("tools/list", _) => {
            let tools = fake.state.lock().unwrap().tools.clone();
            let tools: Vec<_> = tools
                .iter()
                .map(|name| json!({"name": name, "inputSchema": {"type": "object"}}))
                .collect();
            Json(answer(json!({ "tools": tools }))).into_response()
        }
        ("tools/call", Some("run")) => {
            fake.state.lock().unwrap().runs += 1;
            let text = json!([{"type": "text", "text": "ran"}]);
            Json(answer(json!({ "content": text }))).into_response()
        }
        ("tools/call", Some("hang")) => std::future::pending().await,
        ("tools/call", Some("break_off")) => {
            Sse::new(stream::empty::<Result<Event, Infallible>>()).into_response()
        }
        ("tools/call", Some("ask")) => {
            // The question has the id of the call itself.
            let question = json!({"jsonrpc": "2.0", "id": id, "method": "elicitation/create"});
            let (tell, told) = oneshot::channel();
            let mut state = fake.state.lock().unwrap();
            state.questions.insert(id.to_string(), tell);
            let last = stream::once(async move {
                let reply = told.await.unwrap()["error"]["code"].to_string();
                let text = json!([{"type": "text", "text": reply}]);
                event(json!({"jsonrpc": "2.0", "id": id, "result": {"content": text}}))
            });
            // Never closed by the server, as some do.
            Sse::new(
                stream::iter([event(question)])
                    .chain(last)
                    .chain(stream::pending()),
            )
            .into_response()
        }
        ("reply", _) => {
            let mut state = fake.state.lock().unwrap();
            let question = state.questions.remove(&id.to_string()).unwrap();
            question.send(message).unwrap();
            StatusCode::ACCEPTED.into_response()
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

fn config(address: &str) -> McpServerConfig {
    McpServerConfig {
        name: "fake".into(),
        transport: McpTransportKind::Http,
        command: Some(address.into()),
        args: vec![],
        env: vec![],
        timeout_secs: None,
        enabled: true,
    }
}

async fn tools(config: &McpServerConfig) -> (McpProvider, HashMap<String, SharedTool>) {
    let provider = McpProvider::connect(config, |_| None, LIMIT).await.unwrap();
    let tools = tools_of(&provider).await;
    (provider, tools)
}

async fn tools_of(provider: &McpProvider) -> HashMap<String, SharedTool> {
    let tools = provider.tools(&SessionContext::default()).await;
    let named = |tool: SharedTool| (tool.name().replace("mcp__fake__", ""), tool);
    tools.into_iter().map(named).collect()
}

async fn call(tool: &SharedTool) -> Result<String, String> {
    let result = tokio::time::timeout(LIMIT, tool.execute("call", json!({})))
        .await
        .expect("the call must end by itself")?;
    let text: Vec<_> = result.content.iter().filter_map(|c| c.as_text()).collect();
    Ok(text.join("\n"))
}

#[tokio::test]
async fn requests_after_the_handshake_name_the_session_and_the_agreed_version() {
    let (fake, address) = serve(Fake::new("2025-03-26")).await;
    let (_provider, tools) = tools(&config(&address)).await;
    call(&tools["run"]).await.unwrap();

    let first = &fake.seen("initialize")[0];
    assert_eq!((&first.session, &first.version), (&None, &None));
    for what in ["notifications/initialized", "tools/list", "tools/call"] {
        let seen = &fake.seen(what)[0];
        assert_eq!(seen.session.as_deref(), Some("session-1"), "{what}");
        assert_eq!(seen.version.as_deref(), Some("2025-03-26"), "{what}");
    }
    assert!(
        fake.seen("GET").is_empty(),
        "a server that announces nothing needs no open stream"
    );
}

#[tokio::test]
async fn a_forgotten_session_is_opened_again_once_for_all_calls() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let (_provider, tools) = tools(&config(&address)).await;
    fake.state.lock().unwrap().session = None;

    let calls = (0..10).map(|_| call(&tools["run"]));
    for result in futures_util::future::join_all(calls).await {
        assert_eq!(result.unwrap(), "ran");
    }
    assert_eq!(fake.seen("initialize").len(), 2);
    assert_eq!(fake.state.lock().unwrap().runs, 10, "no call ran twice");
    // The server may be a newer one, so its tools are listed again.
    fake.wait_for("tools/list", 2).await;
}

#[tokio::test]
async fn a_server_that_keeps_no_session_is_not_asked_forever() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let (_provider, tools) = tools(&config(&address)).await;
    fake.state.lock().unwrap().forgetful = true;

    let error = call(&tools["run"]).await.unwrap_err();
    assert!(error.contains("ended the session"), "{error}");
    assert_eq!(fake.seen("tools/call").len(), 2);
    // The tool list is tried four times within 1.4 seconds, then left alone.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(fake.seen("initialize").len() <= 6);
}

#[tokio::test]
async fn a_change_announced_on_the_event_stream_updates_the_tools() {
    let mut fake = Fake::new("2025-06-18");
    fake.changes = true;
    let (fake, address) = serve(fake).await;
    let (provider, _) = tools(&config(&address)).await;
    let stream = &fake.wait_for("GET", 1).await[0];
    assert_eq!(stream.session.as_deref(), Some("session-1"));
    assert_eq!(stream.version.as_deref(), Some("2025-06-18"));

    fake.state.lock().unwrap().tools.push("grown");
    fake.announce.send(()).unwrap();
    tokio::time::timeout(LIMIT, async {
        while !tools_of(&provider).await.contains_key("grown") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the new tool must appear");
}

#[tokio::test]
async fn a_server_that_refuses_the_event_stream_is_asked_once() {
    let gets = Arc::new(Mutex::new(0));
    let counted = gets.clone();
    let handshake = |Json(message): Json<Value>| async move {
        let result = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {"listChanged": true}},
        });
        match message.get("id") {
            Some(id) => Json(json!({"id": id, "result": result})).into_response(),
            None => StatusCode::ACCEPTED.into_response(),
        }
    };
    let refuse = move || async move {
        *counted.lock().unwrap() += 1;
        StatusCode::METHOD_NOT_ALLOWED
    };
    let app = Router::new().route("/mcp", post(handshake).get(refuse));
    let address = listen(app).await + "/mcp";
    let client = http_client(&address).await;
    client.initialize("test").await.unwrap();
    // A refused stream would be tried again after one second.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(*gets.lock().unwrap(), 1);
}

async fn http_client(address: &str) -> McpClient {
    let transport = ocean_mcp::HttpTransport::connect(address).await.unwrap();
    McpClient::new(Box::new(transport)).with_timeout(LIMIT)
}

#[tokio::test]
async fn the_server_hears_of_a_stopped_and_of_a_late_call() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let mut config = config(&address);
    config.timeout_secs = NonZeroU32::new(1);
    let (_provider, tools) = tools(&config).await;

    let stopped = tools["hang"].execute("stopped", json!({}));
    let wait = tokio::time::timeout(Duration::from_millis(500), stopped);
    assert!(wait.await.is_err());
    let error = call(&tools["hang"]).await.unwrap_err();
    assert!(error.contains("timed out"), "{error}");

    let calls = fake.seen("tools/call");
    let cancelled = fake.wait_for("notifications/cancelled", 2).await;
    for (call, cancelled) in calls.iter().zip(&cancelled) {
        assert_eq!(cancelled.body["params"]["requestId"], call.body["id"]);
    }
}

#[tokio::test]
async fn a_question_inside_a_reply_is_refused_and_the_answer_still_counts() {
    let (_fake, address) = serve(Fake::new("2025-06-18")).await;
    let (_provider, tools) = tools(&config(&address)).await;
    let text = call(&tools["ask"]).await.unwrap();
    assert!(text.starts_with("-32601\n"), "{text}");
    assert!(text.contains("`elicitation/create`"), "{text}");
}

#[tokio::test]
async fn a_reply_that_ends_without_an_answer_fails_at_once_and_is_not_repeated() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let (_provider, tools) = tools(&config(&address)).await;
    let error = call(&tools["break_off"]).await.unwrap_err();
    assert!(error.contains("without an answer"), "{error}");
    assert_eq!(fake.seen("tools/call").len(), 1);
    assert!(fake.seen("notifications/cancelled").is_empty());
}

#[tokio::test]
async fn a_redirect_is_followed_only_inside_the_configured_server() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    // Another port is another server.
    let target = address.clone();
    let elsewhere = Router::new().route(
        "/mcp",
        any(move || async move { Redirect::temporary(&target) }),
    );
    let elsewhere = listen(elsewhere).await + "/mcp";
    let error = http_client(&elsewhere).await.initialize("test").await;
    let error = format!("{:#}", error.unwrap_err());
    assert!(
        error.contains(&format!("redirects to {address}")),
        "{error}"
    );
    assert!(fake.seen("initialize").is_empty());
}

#[tokio::test]
async fn a_redirect_inside_the_server_is_not_followed_with_a_login() {
    let fake = Arc::new(Fake::new("2025-06-18"));
    let app = Router::new()
        .route("/mcp/", post(on_post))
        .route("/mcp", any(|| async { Redirect::temporary("/mcp/?key=k") }))
        .with_state(fake.clone());
    let address = listen(app).await + "/mcp";
    http_client(&address)
        .await
        .initialize("test")
        .await
        .unwrap();
    assert_eq!(fake.seen("initialize").len(), 1);

    let with_login = address.replace("http://", "http://user:secret@");
    let error = http_client(&with_login).await.initialize("test").await;
    let error = format!("{:#}", error.unwrap_err());
    assert_eq!(fake.seen("initialize").len(), 1);
    assert!(
        !error.contains("secret") && !error.contains("key=k"),
        "{error}"
    );
}

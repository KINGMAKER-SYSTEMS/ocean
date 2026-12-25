//! The streamable HTTP client against a fake server on a loopback port:
//! sessions, the version header, the event stream, stopped calls, questions
//! from the server, broken replies, redirects, logins, and servers that are slow
//! or away for a while.

use std::collections::HashMap;
use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, post};
use axum::{Json, Router};
use futures_util::{stream, StreamExt};
use ocean_mcp::{Logins, McpClient, McpServerConfig, McpServers, ServerStatus};
use ocean_runtime::capability::{CapabilityProvider, SessionContext, SharedTool};
use serde_json::{json, Value};
use tokio::sync::{broadcast, oneshot, Barrier};

const LIMIT: Duration = Duration::from_secs(10);
const SLOW_HANDSHAKE: Duration = Duration::from_millis(300);

/// One request as the server saw it.
#[derive(Clone, Debug)]
struct Seen {
    /// The JSON-RPC method, `GET`, or `reply` for an answer of the client.
    what: String,
    body: Value,
    session: Option<String>,
    version: Option<String>,
    login: Option<String>,
}

struct Fake {
    version: &'static str,
    /// Announce tool changes, on a GET stream.
    changes: bool,
    state: Mutex<FakeState>,
    announce: broadcast::Sender<()>,
    /// Answer no handshake until all who share this have been asked for one.
    together: Option<Arc<Barrier>>,
}

#[derive(Default)]
struct FakeState {
    seen: Vec<Seen>,
    sessions: usize,
    session: Option<String>,
    /// The client has said that the handshake is over.
    initialized: bool,
    /// Answer the handshake in two parts: the session at once, the rest later.
    slow_handshake: bool,
    /// Forget every session as soon as it exists.
    forgetful: bool,
    /// Answer every request with this status and a page that repeats the address.
    refuse: Option<StatusCode>,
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
            together: None,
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
    serve_at("/mcp", fake).await
}

async fn serve_at(path: &str, fake: Fake) -> (Arc<Fake>, String) {
    let fake = Arc::new(fake);
    let app = Router::new()
        .route(path, post(on_post).get(on_get).delete(|| async {}))
        .with_state(fake.clone());
    (fake, listen(app).await + path)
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
        login: header("Authorization"),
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
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(message): Json<Value>,
) -> Response {
    let method = message["method"].as_str().unwrap_or("reply").to_string();
    let known = note(&fake, &headers, &method, message.clone());
    let id = message["id"].clone();
    let answer = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});

    let refuse = fake.state.lock().unwrap().refuse;
    if let Some(status) = refuse {
        return (status, format!("Cannot POST {uri}")).into_response();
    }
    if method == "initialize" {
        if let Some(together) = &fake.together {
            together.wait().await;
        }
        let mut state = fake.state.lock().unwrap();
        state.sessions += 1;
        let session = format!("session-{}", state.sessions);
        state.session = Some(session.clone());
        state.initialized = false;
        let result = json!({
            "protocolVersion": fake.version,
            "capabilities": {"tools": {"listChanged": fake.changes}},
            "serverInfo": {"name": "fake", "version": "1"},
        });
        let session = [("Mcp-Session-Id", session)];
        if !state.slow_handshake {
            return (session, Json(answer(result))).into_response();
        }
        let answer = answer(result);
        let later = stream::once(async move {
            tokio::time::sleep(SLOW_HANDSHAKE).await;
            event(answer)
        });
        return (session, Sse::new(later)).into_response();
    }
    let forgetful = fake.state.lock().unwrap().forgetful;
    if !known || (forgetful && method.starts_with("tools/")) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method == "notifications/initialized" {
        fake.state.lock().unwrap().initialized = true;
    } else if !fake.state.lock().unwrap().initialized {
        let error = json!({"code": -32602, "message": "initialization is not complete"});
        return Json(json!({"jsonrpc": "2.0", "id": id, "error": error})).into_response();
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

fn no_logins() -> Logins {
    Logins::in_dir("no-such-folder".as_ref())
}

fn config(address: &str) -> McpServerConfig {
    McpServerConfig {
        name: "fake".into(),
        url: Some(address.into()),
        ..Default::default()
    }
}

async fn tools(config: &McpServerConfig) -> (McpServers, HashMap<String, SharedTool>) {
    let servers = McpServers::new(|_| None, no_logins());
    servers.apply(vec![config.clone()], Default::default());
    let tools = tools_of(&servers).await;
    (servers, tools)
}

async fn tools_of(servers: &McpServers) -> HashMap<String, SharedTool> {
    servers.wait_for_start().await;
    let tools = servers.tools(&SessionContext::default()).await;
    let named = |tool: SharedTool| (tool.name().replace("mcp__fake__", ""), tool);
    tools.into_iter().map(named).collect()
}

async fn names_of(servers: &McpServers) -> Vec<String> {
    servers.wait_for_start().await;
    let tools = servers.tools(&SessionContext::default()).await;
    tools.iter().map(|tool| tool.name().to_string()).collect()
}

async fn wait_for_state(servers: &McpServers, state: &str) -> ServerStatus {
    tokio::time::timeout(LIMIT, async {
        loop {
            let status = servers.status().remove(0);
            if status.state == state {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("never {state}: {servers:?}"))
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
    // The server may be a newer one, so its tools were listed again.
    assert_eq!(fake.seen("tools/list").len(), 2);
}

/// Every request after the first handshake names a version: none of them went
/// into a session before it was open.
fn assert_no_early_request(fake: &Fake) {
    let state = fake.state.lock().unwrap();
    for seen in state.seen.iter().filter(|seen| seen.what != "initialize") {
        assert!(seen.version.is_some(), "{seen:?}");
    }
}

#[tokio::test]
async fn a_call_beside_a_new_handshake_waits_for_its_end() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let (_provider, tools) = tools(&config(&address)).await;
    fake.state.lock().unwrap().slow_handshake = true;
    fake.state.lock().unwrap().session = None;

    let beside = async {
        fake.wait_for("initialize", 2).await;
        tokio::time::sleep(SLOW_HANDSHAKE / 3).await;
        call(&tools["run"]).await
    };
    let (first, beside) = tokio::join!(call(&tools["run"]), beside);
    assert_eq!(
        (first.unwrap(), beside.unwrap()),
        ("ran".into(), "ran".into())
    );
    assert_eq!(fake.seen("initialize").len(), 2);
    assert_eq!(fake.state.lock().unwrap().runs, 2);
    assert_no_early_request(&fake);
}

#[tokio::test]
async fn a_new_session_is_opened_to_its_end_when_the_call_that_needed_it_is_stopped() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let (_provider, tools) = tools(&config(&address)).await;
    fake.state.lock().unwrap().slow_handshake = true;
    fake.state.lock().unwrap().session = None;

    tokio::select! {
        _ = call(&tools["run"]) => panic!("the call must still wait"),
        _ = fake.wait_for("initialize", 2) => {}
    }
    for _ in 0..3 {
        assert_eq!(call(&tools["run"]).await.unwrap(), "ran");
    }
    assert_eq!(fake.seen("initialize").len(), 2);
    assert_eq!(fake.state.lock().unwrap().runs, 3);
    assert_no_early_request(&fake);
}

#[tokio::test]
async fn a_server_that_keeps_no_session_is_not_asked_forever() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let (provider, tools) = tools(&config(&address)).await;
    fake.state.lock().unwrap().forgetful = true;

    let error = call(&tools["run"]).await.unwrap_err();
    assert!(error.contains("ended the session"), "{error}");
    assert!(error.contains("did not run"), "{error}");
    assert_eq!(fake.seen("tools/call").len(), 1);
    // It is down, and is asked again after 1, 2, 4 seconds and so on.
    wait_for_state(&provider, "down").await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(fake.seen("initialize").len() <= 5);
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
    let origin = address.strip_suffix("/mcp").unwrap();
    assert!(
        error.contains(&format!("redirects to {origin}, ")),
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

#[tokio::test]
async fn servers_connect_side_by_side_and_stand_in_the_order_of_their_names() {
    // Each answers the handshake only once all three have been asked for it.
    let together = Arc::new(Barrier::new(3));
    let mut configs = Vec::new();
    for name in ["c", "a", "b"] {
        let mut fake = Fake::new("2025-06-18");
        fake.together = Some(together.clone());
        fake.state.get_mut().unwrap().tools = vec!["two", "one"];
        let mut config = config(&serve(fake).await.1);
        config.name = name.into();
        configs.push(config);
    }
    let servers = McpServers::new(|_| None, no_logins());
    servers.apply(configs, Default::default());
    let expected = ["a", "b", "c"].map(|s| [format!("mcp__{s}__one"), format!("mcp__{s}__two")]);
    assert_eq!(names_of(&servers).await, expected.concat());
}

#[tokio::test]
async fn a_slow_server_holds_up_a_turn_for_ten_seconds_and_nobody_else() {
    let mut slow = Fake::new("2025-06-18");
    slow.together = Some(Arc::new(Barrier::new(2)));
    let other = slow.together.clone().unwrap();
    let mut slow = config(&serve(slow).await.1);
    slow.name = "slow".into();
    let (_fake, address) = serve(Fake::new("2025-06-18")).await;
    let servers = McpServers::new(|_| None, no_logins());
    servers.apply(vec![slow, config(&address)], Default::default());

    let asked = std::time::Instant::now();
    let names = names_of(&servers).await;
    let waited = asked.elapsed();
    assert!(names.iter().all(|name| name.starts_with("mcp__fake__")));
    assert_eq!(names.len(), 4);
    assert!(waited > Duration::from_millis(9900), "{waited:?}");
    assert!(waited < Duration::from_secs(15), "{waited:?}");
    assert_eq!(servers.status()[1].state, "starting");
    assert!(servers.may_still_list("mcp__slow__run"));
    for wrong in ["mcp__fake__typo", "mcp__other__run", "run"] {
        assert!(!servers.may_still_list(wrong), "{wrong}");
    }

    // Whoever needs a tool of that server by name can wait for longer.
    let named = servers.wait_for_server_of("mcp__slow__run");
    tokio::pin!(named);
    let early = tokio::time::timeout(Duration::from_millis(200), &mut named);
    assert!(early.await.is_err());
    other.wait().await;
    named.await;
    assert!(!servers.may_still_list("mcp__slow__typo"));
    assert_eq!(names_of(&servers).await.len(), 8);
}

#[tokio::test]
async fn a_server_that_turns_a_call_away_is_down_until_it_answers_again() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let (servers, tools) = tools(&config(&address)).await;
    let before = names_of(&servers).await;
    let refuse = |status| fake.state.lock().unwrap().refuse = status;

    refuse(Some(StatusCode::SERVICE_UNAVAILABLE));
    let error = call(&tools["run"]).await.unwrap_err();
    assert!(error.contains("503"), "{error}");
    let status = wait_for_state(&servers, "down").await;
    assert!(status.reason.unwrap().contains("503"));
    assert_eq!(names_of(&servers).await, before);
    let error = call(&tools["run"]).await.unwrap_err();
    assert!(error.starts_with("This call did not run"), "{error}");
    assert_eq!(fake.seen("tools/call").len(), 1);

    refuse(None);
    wait_for_state(&servers, "ready").await;
    assert_eq!(call(&tools["run"]).await.unwrap(), "ran");
}

#[tokio::test]
async fn a_header_goes_with_every_request_and_a_refused_login_is_named() {
    let mut fake = Fake::new("2025-06-18");
    fake.changes = true;
    let (fake, address) = serve(fake).await;
    let mut config = config(&address);
    let login = "Bearer ${TOKEN}".to_string();
    config.headers.insert("Authorization".into(), login);
    let token = Arc::new(Mutex::new(None));
    let known = token.clone();
    let lookup = move |name: &str| {
        let token: Option<&str> = *known.lock().unwrap();
        token.filter(|_| name == "TOKEN").map(str::to_string)
    };
    let servers = McpServers::new(lookup, no_logins());
    servers.apply(vec![config], Default::default());

    let status = wait_for_state(&servers, "down").await;
    assert_eq!(status.reason.as_deref(), Some("TOKEN has no value"));
    assert!(
        fake.state.lock().unwrap().seen.is_empty(),
        "nothing was sent"
    );

    // A corrected tools.env counts at the next attempt.
    *token.lock().unwrap() = Some("first");
    wait_for_state(&servers, "ready").await;
    fake.wait_for("GET", 1).await;
    for seen in &fake.state.lock().unwrap().seen {
        assert_eq!(seen.login.as_deref(), Some("Bearer first"), "{seen:?}");
    }

    fake.state.lock().unwrap().refuse = Some(StatusCode::UNAUTHORIZED);
    call(&tools_of(&servers).await["run"]).await.unwrap_err();
    let reason = wait_for_state(&servers, "down").await.reason.unwrap();
    assert!(reason.starts_with("login rejected"), "{reason}");
    assert!(!reason.contains("first"), "{reason}");
}

#[tokio::test]
async fn a_server_that_wants_a_login_needs_a_sign_in() {
    let fake = Fake::new("2025-06-18");
    fake.state.lock().unwrap().refuse = Some(StatusCode::UNAUTHORIZED);
    let (_fake, address) = serve(fake).await;
    let (servers, tools) = tools(&config(&address)).await;
    assert!(tools.is_empty());
    let status = &servers.status()[0];
    assert_eq!((&*status.state, &status.reason), ("needs_sign_in", &None));
}

#[tokio::test]
async fn a_login_is_never_sent_along_a_redirect() {
    let fake = Arc::new(Fake::new("2025-06-18"));
    let app = Router::new()
        .route("/mcp/", post(on_post))
        .route("/mcp", any(|| async { Redirect::temporary("/mcp/") }))
        .with_state(fake.clone());
    let mut config = config(&(listen(app).await + "/mcp"));
    config.headers.insert("X-Key".into(), "${KEY}".into());
    let servers = McpServers::new(|_| Some("value".into()), no_logins());
    servers.apply(vec![config], Default::default());
    let reason = wait_for_state(&servers, "down").await.reason.unwrap();
    assert!(reason.contains("redirects to"), "{reason}");
    assert!(fake.state.lock().unwrap().seen.is_empty());
}

#[tokio::test]
async fn an_error_names_neither_the_address_nor_the_command() {
    // Some hosted servers take the login as a part of the path.
    const PATH: &str = "/api/s/PATHSECRET/mcp";
    let (fake, address) = serve_at(PATH, Fake::new("2025-06-18")).await;
    let (servers, tools) = tools(&config(&address)).await;
    fake.state.lock().unwrap().refuse = Some(StatusCode::BAD_GATEWAY);
    let refused = call(&tools["run"]).await.unwrap_err();
    assert!(refused.contains("502") && refused.contains("Cannot POST"));
    wait_for_state(&servers, "down").await;
    let down = call(&tools["run"]).await.unwrap_err();

    let named = |name: &str, url: Option<String>| McpServerConfig {
        name: name.into(),
        url,
        ..Default::default()
    };
    let moved = Router::new().fallback(|| async { Redirect::temporary(PATH) });
    let moved = listen(moved).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone = format!("http://{}{PATH}", listener.local_addr().unwrap());
    drop(listener);
    let login = moved.replace("http://", "HTTP://user:PATHSECRET@");
    let all = McpServers::new(|_| None, no_logins());
    all.apply(
        vec![
            named("login", Some(login)),
            named("moved", Some(moved)),
            named("unreachable", Some(gone)),
            McpServerConfig {
                command: Some("/opt/private/COMMANDPATH".into()),
                ..named("missing", None)
            },
        ],
        Default::default(),
    );
    names_of(&all).await;
    let mut texts = vec![refused, down];
    for status in servers.status().into_iter().chain(all.status()) {
        assert_eq!(status.state, "down", "{status:?}");
        texts.push(status.reason.unwrap());
    }
    assert_eq!(texts.len(), 7);
    for text in texts {
        for private in ["PATHSECRET", "COMMANDPATH"] {
            assert!(!text.contains(private), "{text}");
        }
    }
}

#[tokio::test]
async fn a_changed_entry_keeps_the_tools_while_its_server_is_down() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let mut config = config(&address);
    let (servers, _) = tools(&config).await;
    let before = names_of(&servers).await;
    fake.state.lock().unwrap().refuse = Some(StatusCode::SERVICE_UNAVAILABLE);

    config.timeout_secs = NonZeroU32::new(900);
    servers.apply(vec![config.clone()], Default::default());
    assert_eq!(names_of(&servers).await, before);
    assert_eq!(servers.status()[0].state, "down");
    let limit = tools_of(&servers).await["run"].execute_timeout(&json!({}));
    assert_eq!(limit, Duration::from_secs(905));

    config.deny_tools = vec!["*a*".into()];
    servers.apply(vec![config.clone()], Default::default());
    assert_eq!(names_of(&servers).await, ["mcp__fake__run"]);

    // Another server may have other tools.
    config.url = Some(address.replace("/mcp", "/other"));
    servers.apply(vec![config], Default::default());
    assert!(names_of(&servers).await.is_empty());
}

#[tokio::test]
async fn a_refused_entry_is_down_with_its_reason_and_keeps_its_tools() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let config = config(&address);
    let (servers, _) = tools(&config).await;
    let before = names_of(&servers).await;

    let refused = ["fake", "new"].map(|name| (name.to_string(), "`command` is wrong".into()));
    servers.apply(Vec::new(), refused.into());
    assert_eq!(names_of(&servers).await, before);
    for (status, name) in servers.status().iter().zip(["fake", "new"]) {
        assert_eq!((status.name.as_str(), &*status.state), (name, "down"));
        assert_eq!(status.reason.as_deref(), Some("`command` is wrong"));
        assert_eq!(status.next_try_in_secs, None);
    }
    let error = call(&tools_of(&servers).await["run"]).await.unwrap_err();
    assert!(error.contains("settings have to be corrected"), "{error}");
    assert!(servers.may_still_list("mcp__new__run"));
    assert!(!servers.may_still_list("mcp__fake__other"));

    servers.apply(vec![config], Default::default());
    assert_eq!(names_of(&servers).await, before);
    assert_eq!(servers.status()[0].state, "ready");
    assert_eq!(fake.seen("initialize").len(), 2);
}

#[tokio::test]
async fn changed_settings_count_from_the_next_turn() {
    let (fake, address) = serve(Fake::new("2025-06-18")).await;
    let config = config(&address);
    let (servers, tools) = tools(&config).await;

    // The same settings leave the connection alone.
    servers.apply(vec![config.clone()], Default::default());
    names_of(&servers).await;
    assert_eq!(fake.seen("initialize").len(), 1);

    let mut narrowed = config.clone();
    narrowed.tools = Some(vec!["*a*".into(), "run".into()]);
    narrowed.deny_tools = vec!["ask".into()];
    servers.apply(vec![narrowed], Default::default());
    let expected = ["mcp__fake__break_off", "mcp__fake__hang", "mcp__fake__run"];
    assert_eq!(names_of(&servers).await, expected);

    servers.apply(Vec::new(), Default::default());
    assert!(names_of(&servers).await.is_empty() && servers.status().is_empty());
    // A turn that began before keeps what it had.
    assert_eq!(call(&tools["run"]).await.unwrap(), "ran");
}

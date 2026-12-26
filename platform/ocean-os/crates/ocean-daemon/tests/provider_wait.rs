//! Chats of the real `ocean-daemon` that no provider can serve for a while, with
//! fake providers behind the shipped HTTP routes.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{
        header::{AUTHORIZATION, CONTENT_TYPE},
        HeaderMap, StatusCode,
    },
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use fixture_daemon::{fixture_root, start, Daemon};
use ocean_providers::HubKeys;
use serde_json::{json, Value};

const HOUR: i64 = 3600;

#[derive(Default)]
struct Provider {
    /// How long GLM is spent from its first refusal on, in seconds.
    spent_for: i64,
    /// Until when that is, in Unix seconds.
    spent_until: i64,
    /// How long it is down after that.
    down_for: i64,
    /// Who was asked, with how many tool results and requests of a person.
    asked: Vec<(String, usize, usize)>,
    /// The Ocean that lends its logins, while it can be reached.
    hub: Option<String>,
    /// What the issuer answers a renewal with, unless it renews the login.
    issuer: Option<StatusCode>,
    renewals: usize,
}

type Shared = Arc<Mutex<Provider>>;

/// GLM runs one command, is spent in its second round until its reset, runs another
/// command then and answers. xAI answers at once.
async fn provider(
    State(shared): State<Shared>,
    Path(name): Path<String>,
    Json(request): Json<Value>,
) -> Response {
    if request["tools"].is_null() {
        // The title of the chat.
        return StatusCode::BAD_REQUEST.into_response();
    }
    let messages = request["messages"].as_array().unwrap();
    let count = |role| messages.iter().filter(|it| it["role"] == role).count();
    let (results, requests) = (count("tool"), count("user"));
    let (spent_until, down_until) = {
        let mut shared = shared.lock().unwrap();
        shared.asked.push((name.clone(), results, requests));
        if name == "glm" && results == 1 && shared.spent_until == 0 {
            shared.spent_until = Utc::now().timestamp() + shared.spent_for;
        }
        let spent_until = shared.spent_until;
        (spent_until, spent_until + shared.down_for)
    };
    if name == "glm" && results == 1 && spent_until > Utc::now().timestamp() {
        // Z.AI's code for a spent plan.
        let error = json!({"code": "1308", "message": "fixture limit", "resets_at": spent_until});
        let body = Json(json!({ "error": error }));
        return (StatusCode::TOO_MANY_REQUESTS, body).into_response();
    }
    if name == "glm" && results == 1 && down_until > Utc::now().timestamp() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let choice = if name == "glm" && results < 2 {
        let command = json!({"command": format!("echo {results} >> ran.txt")}).to_string();
        let function = json!({"name": "bash", "arguments": command});
        let id = format!("call_{results}");
        let call = json!({"index": 0, "id": id, "type": "function", "function": function});
        json!({"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"})
    } else {
        json!({"delta": {"content": "all done"}, "finish_reason": "stop"})
    };
    let body = format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [choice]}));
    ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
}

/// Codex runs one command, and is spent in its second round until its reset.
async fn codex(State(shared): State<Shared>, Json(request): Json<Value>) -> Response {
    if request["tools"].is_null() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let input = request["input"].as_array().unwrap();
    let count = |key: &str, value: &str| input.iter().filter(|it| it[key] == value).count();
    let results = count("type", "function_call_output");
    let spent_until = {
        let mut shared = shared.lock().unwrap();
        let asked = ("codex".into(), results, count("role", "user"));
        shared.asked.push(asked);
        if results == 1 && shared.spent_until == 0 {
            shared.spent_until = Utc::now().timestamp() + shared.spent_for;
        }
        shared.spent_until
    };
    if spent_until > Utc::now().timestamp() {
        let error = json!({"type": "usage_limit_reached", "resets_at": spent_until});
        let body = Json(json!({ "error": error }));
        return (StatusCode::TOO_MANY_REQUESTS, body).into_response();
    }
    let said = if results == 0 {
        let command = json!({"command": "echo 0 >> ran.txt"}).to_string();
        json!({"type": "response.output_item.done", "item": {
            "type": "function_call", "id": "fc_0", "call_id": "call_0",
            "name": "bash", "arguments": command,
        }})
    } else {
        json!({"type": "response.output_text.delta", "delta": "all done"})
    };
    let done = json!({"type": "response.completed", "response": {}});
    let body = format!("data: {said}\n\ndata: {done}\n\n");
    ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
}

async fn issuer(State(shared): State<Shared>) -> Response {
    let mut shared = shared.lock().unwrap();
    shared.renewals += 1;
    match shared.issuer {
        Some(refused) => refused.into_response(),
        None => Json(login("renewed", 3600)).into_response(),
    }
}

/// What an issuer sends, and what Ocean saves of it.
fn login(access: &str, ends_in: i64) -> Value {
    json!({
        "access_token": access, "refresh_token": "refresh", "expires_in": ends_in,
        "type": "oauth", "access": access, "refresh": "refresh",
        "expires": Utc::now().timestamp_millis() + ends_in * 1000,
    })
}

async fn hub_health(State(shared): State<Shared>) -> StatusCode {
    match shared.lock().unwrap().hub {
        Some(_) => StatusCode::OK,
        None => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn hub(State(shared): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let hub = shared.lock().unwrap().hub.clone();
    let request = reqwest::Client::new().post(format!("{}/v1/hub/model-stream", hub.unwrap()));
    let request = request.header(AUTHORIZATION, &headers[AUTHORIZATION]);
    let request = request.header(CONTENT_TYPE, "application/json").body(body);
    let answer = request.send().await.unwrap();
    (answer.status(), answer.bytes().await.unwrap()).into_response()
}

struct Fixture {
    daemon: Daemon,
    provider: Shared,
    providers: String,
    /// What this Ocean starts with beside the rest.
    vars: Vec<(&'static str, String)>,
    root: PathBuf,
    _folder: tempfile::TempDir,
}

impl Fixture {
    async fn new(spent_for: i64) -> Self {
        let provider = Shared::default();
        provider.lock().unwrap().spent_for = spent_for;
        let routes = Router::new()
            .route("/{provider}/chat/completions", post(self::provider))
            .route("/codex/responses", post(codex))
            .route("/token", post(issuer))
            .route("/health", get(hub_health))
            .route("/v1/hub/model-stream", post(hub))
            .with_state(provider.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let providers = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let root = fixture_root(&folder);
        std::fs::create_dir(root.join("project")).unwrap();
        let told = root.join("told.jsonl");
        let hook = format!(
            "[[hooks.TurnEnd]]\ncommand = \"/bin/sh\"\nargs = [\"-c\", \"cat >> '{}'\"]\n",
            told.display()
        );
        std::fs::write(root.join("config/ocean.toml"), hook).unwrap();
        Self {
            daemon: Self::daemon(&root, &providers, &[]).await,
            provider,
            providers,
            vars: Vec::new(),
            root,
            _folder: folder,
        }
    }

    async fn daemon(root: &std::path::Path, providers: &str, vars: &[(&str, String)]) -> Daemon {
        start(root, |command| {
            command
                .env("OCEAN_MODEL", "glm/glm-5.4")
                .env("OCEAN_PROVIDER_FALLBACK", "")
                .env("OCEAN_GLM_API_KEY", "fixture-key")
                .env("OCEAN_GLM_BASE_URL", format!("{providers}/glm"))
                .env("XAI_API_KEY", "fixture-key")
                .env("OCEAN_XAI_BASE_URL", format!("{providers}/xai"))
                .env("OCEAN_CODEX_BASE_URL", format!("{providers}/codex"))
                .env("OCEAN_OAUTH_OPENAI_TOKEN_URL", format!("{providers}/token"))
                .env("OCEAN_YOLO", "1")
                .envs(vars.iter().map(|(name, value)| (name, value)));
        })
        .await
    }

    async fn restart(&mut self) {
        self.daemon.stop().await;
        self.daemon = Self::daemon(&self.root, &self.providers, &self.vars).await;
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let request = self
            .daemon
            .client
            .post(format!("{}{path}", self.daemon.base));
        let answer = request.json(&body).send().await.unwrap();
        (answer.status().as_u16(), answer.json().await.unwrap())
    }

    /// Send a turn. Returns the ids of its chat and of the turn.
    async fn send(&self, turn: Value) -> (String, String) {
        let mut turn = turn;
        turn["cwd"] = json!(self.root.join("project"));
        if turn["prompt"].is_null() {
            turn["prompt"] = "work".into();
        }
        let (_, ack) = self.post("/v1/agent/turns", turn).await;
        assert_eq!(ack["ok"], true, "{ack}");
        let id = |name: &str| ack[name].as_str().unwrap().to_owned();
        (id("session_id"), id("turn_id"))
    }

    /// The chat once its last turn ended with this status.
    async fn ended(&self, chat: &str, status: &str) -> Value {
        let path = format!("/v1/sessions/{chat}");
        self.once(&path, |answer| {
            answer["session"]["last_turn_status"] == status
        })
        .await["session"]
            .clone()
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

    /// What the list of running turns says while one waits.
    async fn waits(&self) -> Value {
        let answer = self
            .once("/v1/running", |answer| {
                answer["running"][0]["state"] == "waiting"
            })
            .await;
        assert_eq!(answer["running"].as_array().unwrap().len(), 1, "{answer}");
        let needs_you = answer["needs_you"].as_array().unwrap();
        assert!(
            needs_you.iter().all(|it| it["kind"] != "failed"),
            "{answer}"
        );
        answer["running"][0].clone()
    }

    async fn nothing_waits(&self) {
        let nothing = |answer: &Value| answer["running"] == json!([]);
        self.once("/v1/running", nothing).await;
    }

    async fn message(&self, id: &str) -> Value {
        let path = format!("/v1/messages/{id}");
        self.daemon.get(&path).await.unwrap()
    }

    /// Let the waiting message go on now.
    async fn go_on(&self, message: &str) {
        let start = format!("/v1/requests/{message}/start");
        let (status, answer) = self.post(&start, json!({})).await;
        assert_eq!(status, 202, "{answer}");
    }

    /// The message once it waits after so many turns.
    async fn waits_after(&self, message: &str, turns: u32) {
        let path = format!("/v1/messages/{message}");
        self.once(&path, |message| {
            assert_ne!(message["state"], "failed", "{message}");
            message["state"] == "waiting" && message["attempt"] == turns
        })
        .await;
    }

    /// The limit is over.
    fn free(&self) {
        self.provider.lock().unwrap().spent_until = 1;
    }

    fn sign_in(&self, access: &str, ends_in: i64) {
        let logins = json!({ "openai-codex": login(access, ends_in) });
        std::fs::write(self.root.join("auth.json"), logins.to_string()).unwrap();
    }

    fn asked(&self) -> Vec<(String, usize, usize)> {
        std::mem::take(&mut self.provider.lock().unwrap().asked)
    }

    /// What each command left behind when it ran.
    fn ran(&self) -> String {
        std::fs::read_to_string(self.root.join("project/ran.txt")).unwrap()
    }
}

fn asked(expected: &[(&str, usize, usize)]) -> Vec<(String, usize, usize)> {
    let expected = expected.iter();
    expected
        .map(|(name, results, requests)| (name.to_string(), *results, *requests))
        .collect()
}

#[tokio::test]
async fn a_chat_goes_on_by_itself_when_its_provider_is_back() {
    let mut fixture = Fixture::new(10).await;
    let (chat, turn) = fixture.send(json!({"client_type": "tui"})).await;
    let shown = fixture.waits().await;
    assert_eq!(shown["chat"], json!(chat));
    let waiting = &shown["waiting"];
    assert_eq!(waiting["message"], json!(turn));
    assert_eq!(
        (&waiting["provider"], &waiting["model"]),
        (&json!("GLM"), &json!("glm-5.4"))
    );
    let until = fixture.provider.lock().unwrap().spent_until * 1000;
    assert!((waiting["until_ms"].as_i64().unwrap() - until).abs() <= 2000);

    let session = fixture.ended(&chat, "completed").await;
    // Nothing ran twice, and the history has one request.
    assert_eq!(fixture.ran(), "0\n1\n");
    let order = [("glm", 0, 1), ("glm", 1, 1), ("glm", 1, 1), ("glm", 2, 1)];
    assert_eq!(fixture.asked(), asked(&order));
    let transcript = session["transcript"].as_array().unwrap();
    let requests = transcript.iter().filter(|row| row["role"] == "user");
    assert_eq!(requests.count(), 1, "{session}");
    // The chat is saved before the message is.
    let path = format!("/v1/messages/{turn}");
    let message = fixture.once(&path, |it| it["state"] == "done").await;
    assert_eq!(message["attempt"], 2);
    assert_ne!(message["turn_id"], json!(turn));
    fixture.nothing_waits().await;
    // The hooks heard of one end.
    fixture.daemon.stop().await;
    let told = std::fs::read_to_string(fixture.root.join("told.jsonl")).unwrap();
    assert_eq!(told.matches("\"outcome\"").count(), 1, "{told}");
    assert!(told.contains("completed"), "{told}");
}

/// The limit is over, and the provider is down for a moment. Hours of waiting do not end
/// in an error for that.
#[tokio::test]
async fn an_outage_right_after_the_wait_is_waited_out() {
    let fixture = Fixture::new(3).await;
    fixture.provider.lock().unwrap().down_for = 6;
    let (chat, _) = fixture.send(json!({"client_type": "tui"})).await;
    fixture.ended(&chat, "completed").await;
    assert_eq!(fixture.ran(), "0\n1\n");
}

/// A laptop that borrows a login wakes up before its network does.
#[tokio::test]
async fn a_login_hub_that_does_not_answer_after_the_wait_is_waited_out() {
    let mut fixture = Fixture::new(HOUR).await;
    let hub_folder = tempfile::tempdir().unwrap();
    let hub_root = fixture_root(&hub_folder);
    let hub = Fixture::daemon(&hub_root, &fixture.providers, &[]).await;
    let keys = HubKeys::in_config_dir(&hub_root.join("config"));
    fixture.vars = vec![
        ("OCEAN_LOGIN_HUB_URL", fixture.providers.clone()),
        ("OCEAN_LOGIN_HUB_KEY", keys.add("borrower").unwrap()),
        // A login of its own would step in.
        ("OCEAN_GLM_API_KEY", String::new()),
        ("XAI_API_KEY", String::new()),
    ];
    fixture.provider.lock().unwrap().hub = Some(hub.base.clone());
    fixture.restart().await;
    let (chat, message) = fixture.send(json!({"client_type": "tui"})).await;
    fixture.waits().await;
    assert_eq!(fixture.asked(), asked(&[("glm", 0, 1), ("glm", 1, 1)]));

    fixture.free();
    fixture.provider.lock().unwrap().hub = None;
    // Whether a hub answers is known for 15 seconds, but not to a new process.
    fixture.restart().await;
    fixture.go_on(&message).await;
    fixture.waits_after(&message, 2).await;
    assert_eq!(fixture.asked(), []);

    fixture.provider.lock().unwrap().hub = Some(hub.base.clone());
    fixture.restart().await;
    fixture.go_on(&message).await;
    let session = fixture.ended(&chat, "completed").await;
    // It goes on where the first turn stopped.
    assert_eq!(fixture.asked(), asked(&[("glm", 1, 1), ("glm", 2, 1)]));
    assert_eq!(fixture.ran(), "0\n1\n");
    let transcript = session["transcript"].as_array().unwrap();
    let requests = transcript.iter().filter(|row| row["role"] == "user");
    assert_eq!(requests.count(), 1, "{session}");
}

/// The access token ended during the wait. Only an issuer that refuses to renew it ends
/// the chat.
#[tokio::test]
async fn a_login_that_cannot_be_renewed_after_the_wait_is_waited_out() {
    for refused in [false, true] {
        let mut fixture = Fixture::new(HOUR).await;
        fixture.sign_in("first", 2 * HOUR);
        let turn = json!({"client_type": "tui", "model_id": "openai-codex/gpt-6-astra"});
        let (chat, message) = fixture.send(turn).await;
        fixture.waits().await;
        let (_, _, requests) = fixture.asked()[1];

        fixture.free();
        fixture.sign_in("first", -1);
        fixture.provider.lock().unwrap().issuer = Some(if refused {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        });
        fixture.go_on(&message).await;
        if refused {
            let path = format!("/v1/messages/{message}");
            let ended = |message: &Value| message["state"] == "failed";
            let message = fixture.once(&path, ended).await;
            let error = message["result"]["error"].as_str().unwrap();
            assert!(error.contains("missing credential"), "{message}");
            fixture.nothing_waits().await;
            continue;
        }
        fixture.waits_after(&message, 2).await;
        assert_eq!(fixture.asked(), []);
        assert_eq!(fixture.provider.lock().unwrap().renewals, 1);

        fixture.provider.lock().unwrap().issuer = None;
        // A renewal that failed rests for a minute, but not in a new process.
        fixture.restart().await;
        fixture.go_on(&message).await;
        fixture.ended(&chat, "completed").await;
        assert_eq!(fixture.asked(), asked(&[("codex", 1, requests)]));
        assert_eq!(fixture.ran(), "0\n");
    }
}

/// The person sees the wait again after a restart, tries too early and then with
/// another model.
#[tokio::test]
async fn a_wait_survives_a_restart_and_a_person_can_start_it_or_choose_another_model() {
    let mut fixture = Fixture::new(HOUR).await;
    let (chat, turn) = fixture.send(json!({"client_type": "surface-web"})).await;
    let before = fixture.waits().await;
    fixture.restart().await;
    let after = fixture.waits().await;
    assert_eq!(after["waiting"], before["waiting"]);
    assert_eq!(fixture.message(&turn).await["state"], "waiting");

    let start = format!("/v1/requests/{turn}/start");
    let (status, answer) = fixture.post(&start, json!({})).await;
    assert_eq!((status, &answer["ok"]), (202, &json!(true)), "{answer}");
    let path = format!("/v1/messages/{turn}");
    let refused_again = |message: &Value| message["state"] == "waiting" && message["attempt"] == 2;
    let message = fixture.once(&path, refused_again).await;
    let order = [("glm", 0, 1), ("glm", 1, 1), ("glm", 1, 1)];
    assert_eq!(fixture.asked(), asked(&order));

    // Both ids lead to it.
    let start = format!(
        "/v1/requests/{}/start",
        message["turn_id"].as_str().unwrap()
    );
    let (status, answer) = fixture
        .post(&start, json!({"model_id": "no/such-model"}))
        .await;
    assert_eq!(
        (status, &answer["error"]),
        (400, &json!("model_unavailable"))
    );
    let (status, _) = fixture
        .post(&start, json!({"model_id": "xai/grok-4.7"}))
        .await;
    assert_eq!(status, 202);
    let session = fixture.ended(&chat, "completed").await;
    assert_eq!(session["effective_provider"], "xai", "{session}");
    assert_eq!(fixture.asked(), asked(&[("xai", 1, 1)]));
    assert_eq!(fixture.ran(), "0\n");
    let (status, answer) = fixture.post(&start, json!({})).await;
    assert_eq!((status, &answer["error"]), (404, &json!("not_waiting")));
}

#[tokio::test]
async fn a_cancelled_wait_is_over_and_a_new_message_takes_its_place() {
    let fixture = Fixture::new(HOUR).await;
    let (chat, turn) = fixture.send(json!({"client_type": "tui"})).await;
    fixture.waits().await;
    let cancel = format!("/v1/requests/{turn}/cancel");
    let (_, answer) = fixture.post(&cancel, json!({})).await;
    assert_eq!(
        (&answer["ok"], &answer["state"]),
        (&json!(true), &json!("cancelled"))
    );
    fixture.nothing_waits().await;
    let message = fixture.message(&turn).await;
    assert_eq!(
        (&message["state"], &message["reason"]),
        (&json!("cancelled"), &json!("cancelled"))
    );

    // The next one is refused as well, and waits in its own right.
    let more = |text: &str| json!({"client_type": "tui", "session_id": chat, "prompt": text});
    let (_, second) = fixture.send(more("and this")).await;
    assert_eq!(fixture.waits().await["turn"], json!(second));
    // The person does not wait for that either.
    let mut other = more("something else");
    other["model_id"] = "xai/grok-4.7".into();
    fixture.send(other).await;
    fixture.ended(&chat, "completed").await;
    fixture.nothing_waits().await;
    let message = fixture.message(&second).await;
    assert_eq!(
        (&message["state"], &message["reason"]),
        (&json!("cancelled"), &json!("replaced"))
    );
    // The model that answered has all three requests.
    let order = [("glm", 0, 1), ("glm", 1, 1), ("glm", 1, 2), ("xai", 1, 3)];
    assert_eq!(fixture.asked(), asked(&order));
}

/// A program is told at once, with the time, and can decide itself.
#[tokio::test]
async fn a_program_gets_the_refusal_and_its_time_at_once() {
    let fixture = Fixture::new(HOUR).await;
    let id = uuid::Uuid::new_v4();
    let turn = json!({"client_type": "factory", "message_id": id});
    let (chat, _) = fixture.send(turn).await;
    fixture.ended(&chat, "failed").await;
    let path = format!("/v1/messages/{id}");
    let message = fixture
        .once(&path, |message| message["state"] != "running")
        .await;
    assert_eq!(message["state"], "failed", "{message}");
    let until = fixture.provider.lock().unwrap().spent_until * 1000;
    let told = message["result"]["free_again_ms"].as_i64().unwrap();
    assert!((told - until).abs() <= 2000, "{message}");
    let error = message["result"]["error"].as_str().unwrap();
    assert!(error.contains("glm-5.4 can answer again at "), "{error}");
    fixture.nothing_waits().await;
}

/// A weekly limit is not worth a waiting chat.
#[tokio::test]
async fn a_chat_does_not_wait_for_days() {
    let fixture = Fixture::new(30 * HOUR).await;
    let (chat, _) = fixture.send(json!({"client_type": "tui"})).await;
    fixture.ended(&chat, "failed").await;
    fixture.nothing_waits().await;
}

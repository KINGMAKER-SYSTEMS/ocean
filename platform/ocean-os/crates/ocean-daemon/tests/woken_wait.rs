//! Chats of the real `ocean-daemon` that go on by themselves for what they have sent or
//! started, while no provider can serve them or their person has given up the last turn.
//! The helpers run on another provider and go on.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::State,
    http::{header::CONTENT_TYPE, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use chrono::Utc;
use fixture_daemon::{fixture_root, start, Daemon};
use ocean_core::wake::MARKER;
use serde_json::{json, Value};

const HOUR: i64 = 3600;
const GLM: &str = "glm/glm-5.4";
const XAI: &str = "xai/grok-4.7";

/// What the models do.
#[derive(Default)]
struct Script {
    /// Until when GLM refuses the chat, in Unix seconds.
    spent_until: i64,
    /// It is spent for an hour after so many requests.
    spent_after: Option<usize>,
    /// How many of the helpers may report.
    reports: usize,
    /// GLM leaves the chat without an answer.
    silent: bool,
    /// GLM calls a tool when the chat is woken.
    works: bool,
    /// The messages of each request of the chat.
    asked: Vec<String>,
    /// The same of those for its title and to its advisor.
    beside: Vec<String>,
}

type Shared = Arc<Mutex<Script>>;

fn says(text: &str) -> Value {
    json!({"delta": {"content": text}, "finish_reason": "stop"})
}

fn calls(calls: &[(&str, Value)]) -> Value {
    let calls = calls.iter().enumerate().map(|(index, (name, arguments))| {
        json!({
            "index": index, "id": format!("call-{index}"), "type": "function",
            "function": {"name": name, "arguments": arguments.to_string()},
        })
    });
    let calls: Vec<_> = calls.collect();
    json!({"delta": {"tool_calls": calls}, "finish_reason": "tool_calls"})
}

fn answer(choice: Value) -> Response {
    let body = format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [choice]}));
    ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
}

async fn helper(script: &Shared, messages: &str) -> Response {
    let number = if messages.contains("look-2") { 2 } else { 1 };
    while script.lock().unwrap().reports < number {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    answer(says(&format!("report-{number}")))
}

async fn xai(State(script): State<Shared>, Json(request): Json<Value>) -> Response {
    let messages = request["messages"].to_string();
    if request.to_string().contains("This chat is a helper") {
        return helper(&script, &messages).await;
    }
    script.lock().unwrap().asked.push(messages);
    answer(says("done"))
}

async fn glm(State(script): State<Shared>, Json(request): Json<Value>) -> Response {
    if request["tools"].is_null() {
        let messages = request["messages"].to_string();
        script.lock().unwrap().beside.push(messages);
        return StatusCode::BAD_REQUEST.into_response();
    }
    let messages = request["messages"].as_array().unwrap();
    let last = messages.last().unwrap()["content"].to_string();
    let (spent_until, silent, works) = {
        let mut script = script.lock().unwrap();
        script.asked.push(request["messages"].to_string());
        if script
            .spent_after
            .is_some_and(|after| script.asked.len() > after)
        {
            script.spent_after = None;
            script.spent_until = Utc::now().timestamp() + HOUR;
        }
        (script.spent_until, script.silent, script.works)
    };
    if silent {
        return std::future::pending().await;
    }
    if spent_until > Utc::now().timestamp() {
        let error = json!({"code": "1308", "message": "fixture limit", "resets_at": spent_until});
        let body = Json(json!({ "error": error }));
        return (StatusCode::TOO_MANY_REQUESTS, body).into_response();
    }
    let send = |text: &str| ("session_send", json!({"agent": "reader", "text": text}));
    answer(if last.contains("SEND-1") {
        calls(&[send("look-1")])
    } else if last.contains("SEND-2") {
        calls(&[send("look-1"), send("look-2")])
    } else if last.contains("WRITE-IT") {
        let write = json!({"path": "a.txt", "content": "x"});
        calls(&[("write", write), send("look-1")])
    } else if last.contains("RUN-IT") {
        let command = "while [ ! -e go ]; do sleep 0.05; done; echo built";
        calls(&[("bash", json!({"command": command, "background": true}))])
    } else if works && last.contains(MARKER) {
        calls(&[("read", json!({"path": "go"}))])
    } else {
        says("done")
    })
}

struct Fixture {
    /// `None` between two daemons.
    daemon: Option<Daemon>,
    script: Shared,
    providers: String,
    root: PathBuf,
    _folder: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let script = Shared::default();
        let routes = Router::new()
            .route("/glm/chat/completions", post(glm))
            .route("/xai/chat/completions", post(xai))
            .with_state(script.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let providers = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let root = fixture_root(&folder);
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(root.join("project"))
            .status();
        assert!(git.unwrap().success());
        std::fs::create_dir_all(root.join("agents/reader")).unwrap();
        let agent = format!("tools = ['read']\nmodel = '{XAI}'\n");
        std::fs::write(root.join("agents/reader/agent.toml"), agent).unwrap();
        let hook = |event: &str| {
            let told = root.join("told.jsonl");
            let args = format!("[\"-c\", \"cat >> '{}'\"]", told.display());
            format!("[[hooks.{event}]]\ncommand = \"/bin/sh\"\nargs = {args}\nkinds = [\"chat\"]\n")
        };
        let hooks = ["UserPromptSubmit", "TurnEnd"].map(hook).concat();
        let settings = format!("{hooks}[roles]\nadvisor = '{GLM}'\n");
        std::fs::write(root.join("config/ocean.toml"), settings).unwrap();
        let mut fixture = Self {
            daemon: None,
            script,
            providers,
            root,
            _folder: folder,
        };
        fixture.restart().await;
        fixture
    }

    /// The daemon is killed, and the next one starts on its files.
    async fn restart(&mut self) {
        self.daemon = None;
        let (root, providers) = (&self.root, &self.providers);
        let daemon = start(root, |command| {
            command
                .env("OCEAN_MODEL", GLM)
                .env("OCEAN_PROVIDER_FALLBACK", GLM)
                .env("OCEAN_GLM_API_KEY", "fixture-key")
                .env("OCEAN_GLM_BASE_URL", format!("{providers}/glm"))
                .env("XAI_API_KEY", "fixture-key")
                .env("OCEAN_XAI_BASE_URL", format!("{providers}/xai"))
                .env("OCEAN_AGENTS_DIR", root.join("agents"))
                .env("OCEAN_LONGHOUSE_PREPARE", "0")
                .env("OCEAN_YOLO", "1");
        });
        self.daemon = Some(daemon.await);
    }

    fn daemon(&self) -> &Daemon {
        self.daemon.as_ref().unwrap()
    }

    fn script(&self, change: impl FnOnce(&mut Script)) {
        change(&mut self.script.lock().unwrap());
    }

    /// GLM is spent for an hour, or no longer.
    fn spend(&self, is_spent: bool) {
        let until = Utc::now().timestamp() + if is_spent { HOUR } else { -1 };
        self.script(|script| script.spent_until = until);
    }

    fn asked(&self) -> Vec<String> {
        self.script.lock().unwrap().asked.clone()
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let daemon = self.daemon();
        let request = daemon.client.post(format!("{}{path}", daemon.base));
        let answer = request.json(&body).send().await.unwrap();
        answer.json().await.unwrap()
    }

    /// Write to the chat, or to a new one. Returns its id and that of the turn. Nothing
    /// may stand in for its model, or the chat would go on where its helpers got answers.
    async fn say(&self, chat: Option<&str>, prompt: &str, model: &str) -> (String, String) {
        let turn = json!({
            "prompt": prompt, "session_id": chat, "model_id": model, "exact_model": true,
            "client_type": "tui", "cwd": self.root.join("project"),
        });
        let ack = self.post("/v1/agent/turns", turn).await;
        assert_eq!(ack["ok"], true, "{ack}");
        let id = |name: &str| ack[name].as_str().unwrap().to_owned();
        (id("session_id"), id("turn_id"))
    }

    /// The answer once it is as `wanted`.
    async fn once(&self, path: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        for _ in 0..1200 {
            last = self.daemon().get(path).await.unwrap();
            if wanted(&last) {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{path} never came to that: {last}");
    }

    /// The chat once this turn of it has ended well.
    async fn ended(&self, chat: &str, turn: &str) -> Value {
        let path = format!("/v1/sessions/{chat}");
        let answer = self.once(&path, |answer| {
            let session = &answer["session"];
            session["durable_turn"]["request_id"] == turn
                && session["last_turn_status"] == "completed"
        });
        answer.await["session"].clone()
    }

    /// The message once it has this state, with its reason.
    async fn message(&self, id: &str, state: &str) -> Value {
        let path = format!("/v1/messages/{id}");
        let answer = self.once(&path, |message| message["state"] == state).await;
        answer["reason"].clone()
    }

    /// The chat as `GET /v1/running` lists it while it waits.
    async fn waits(&self) -> Value {
        let answer = self
            .once("/v1/running", |answer| waiting(answer).is_some())
            .await;
        waiting(&answer).unwrap().clone()
    }

    /// What the hooks of the person's chats were told, once so many turns have ended:
    /// how often a message was sent, and how each turn ended.
    async fn told(&self, turns: usize) -> (usize, Vec<String>) {
        for _ in 0..200 {
            let told = std::fs::read_to_string(self.root.join("told.jsonl")).unwrap();
            let told = serde_json::Deserializer::from_str(&told).into_iter::<Value>();
            let told: Vec<_> = told.map_while(Result::ok).collect();
            let outcomes = told.iter().filter_map(|told| told["outcome"].as_str());
            let outcomes: Vec<_> = outcomes.map(str::to_owned).collect();
            if outcomes.len() >= turns {
                return (told.len() - outcomes.len(), outcomes);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no {turns} turns have ended");
    }

    async fn cancel(&self, message: &str) -> Value {
        let path = format!("/v1/requests/{message}/cancel");
        self.post(&path, json!({})).await
    }

    async fn go_on(&self, message: &str, model: Option<&str>) {
        let path = format!("/v1/requests/{message}/start");
        let answer = self.post(&path, json!({ "model_id": model })).await;
        assert_eq!(answer["ok"], true, "{answer}");
    }

    /// A chat whose first of `helpers` has reported, but GLM is spent. Returns its id and
    /// that of its message.
    async fn woken(&self, helpers: usize) -> (String, String) {
        let prompt = format!("SEND-{helpers}");
        let (chat, message) = self.say(None, &prompt, GLM).await;
        self.ended(&chat, &message).await;
        self.spend(true);
        self.script(|script| script.reports = 1);
        let shown = self.waits().await;
        assert_eq!(shown["wake"], true, "{shown}");
        assert_eq!(shown["chat"], json!(chat));
        assert_eq!(shown["waiting"]["message"], json!(message));
        // The message, the end of its turn and the wake.
        assert_eq!(self.asked().len(), 3);
        (chat, message)
    }
}

fn waiting(answer: &Value) -> Option<&Value> {
    let mut running = answer["running"].as_array().unwrap().iter();
    running.find(|turn| turn["state"] == "waiting")
}

/// How often these words are in what the chat sent to its model last.
fn count(asked: &[String], words: [&str; 3]) -> [usize; 3] {
    let last = asked.last().unwrap();
    words.map(|words| last.matches(words).count())
}

const BOTH: [&str; 3] = [MARKER, "report-1", "report-2"];
/// Longer than results wait for others that could share their wake.
const NO_WAKE: Duration = Duration::from_secs(4);
const NO_HELPER: fn(&Value) -> bool = |answer| answer["helpers"] == json!([]);

/// The turn that has sent the helper meets the limit itself. Nothing wakes the chat before
/// that turn has gone on.
#[tokio::test]
async fn a_chat_that_waits_is_not_woken_beside_the_turn_that_goes_on() {
    let fixture = Fixture::new().await;
    fixture.script(|script| script.spent_after = Some(1));
    let (_, message) = fixture.say(None, "SEND-1", GLM).await;
    let shown = fixture.waits().await;
    assert_eq!(shown["wake"], false, "{shown}");
    assert_eq!(shown["waiting"]["message"], json!(message));
    fixture.script(|script| script.reports = 1);
    fixture.once("/v1/running", NO_HELPER).await;
    tokio::time::sleep(NO_WAKE).await;
    assert_eq!(fixture.asked().len(), 2);
    fixture.waits().await;

    // It has only one round left, so the result comes right after it.
    fixture.spend(false);
    fixture.go_on(&message, None).await;
    fixture.message(&message, "done").await;
    let asked = fixture.asked();
    assert_eq!(asked.len(), 4);
    assert_eq!(count(&asked[..3], BOTH), [0, 0, 0]);
    assert_eq!(count(&asked, BOTH), [1, 1, 0]);
}

/// The helper only reads, so it goes on. The chat does not, before the person writes.
#[tokio::test]
async fn a_chat_whose_last_turn_was_taken_back_does_nothing_by_itself() {
    let fixture = Fixture::new().await;
    let (chat, turn) = fixture.say(None, "WRITE-IT", GLM).await;
    fixture.ended(&chat, &turn).await;
    let file = fixture.root.join("project/a.txt");
    assert!(file.exists());
    let undo = format!("/v1/sessions/{chat}/undo");
    let plan = fixture.post(&undo, json!({ "turns": [turn] })).await;
    let digest = &plan["digest"];
    let done = fixture
        .post(&undo, json!({ "turns": [turn], "digest": digest }))
        .await;
    assert_eq!(done["ok"], true, "{plan} {done}");
    assert!(!file.exists());

    fixture.script(|script| script.reports = 1);
    fixture.once("/v1/running", NO_HELPER).await;
    fixture.message(&turn, "done").await;
    tokio::time::sleep(NO_WAKE).await;
    assert_eq!(fixture.asked().len(), 2);
    let (_, turn) = fixture.say(Some(&chat), "and now?", GLM).await;
    fixture.ended(&chat, &turn).await;
    let words = [MARKER, "report-1", "task=\\\"look-1\\\""];
    assert_eq!(count(&fixture.asked(), words), [0, 1, 1]);
}

#[tokio::test]
async fn a_wake_waits_for_its_provider_and_is_still_the_same_wake_after_that() {
    let mut fixture = Fixture::new().await;
    let (chat, message) = fixture.woken(1).await;
    let before = fixture.waits().await;
    fixture.restart().await;
    let after = fixture.waits().await;
    for field in ["wake", "waiting"] {
        assert_eq!(after[field], before[field]);
    }
    assert_eq!(fixture.asked().len(), 3, "nothing else has woken it");

    // The person lets it go on with another model.
    fixture.go_on(&message, Some(XAI)).await;
    fixture.message(&message, "done").await;
    assert_eq!(fixture.asked().len(), 4);
    assert_eq!(count(&fixture.asked(), BOTH), [1, 1, 0]);
    let path = format!("/v1/sessions/{chat}");
    let session = fixture.daemon().get(&path).await.unwrap()["session"].clone();
    let turn = &session["durable_turn"];
    assert_eq!(
        (&turn["origin"], &turn["wakes"]),
        (&json!("wake"), &json!(1))
    );

    // The person wrote one message, and two turns have ended: the one that waited told
    // nothing.
    let ended = ["completed"; 2].map(str::to_owned).to_vec();
    assert_eq!(fixture.told(2).await, (1, ended));

    // An advisor speaks to who reads the chat. Nobody reads along with the helper.
    let beside = fixture.script.lock().unwrap().beside.clone();
    let advised = |answer: &str| {
        let answer = format!("ASSISTANT RESPONSE:\\n{answer}");
        beside.iter().any(|asked| asked.contains(&answer))
    };
    assert!(advised("done") && !advised("report-1"), "{beside:?}");

    // Its requests count for the chat, and those of the helper for helpers. The advisor's
    // name no client.
    let usage = fixture.daemon().get("/v1/usage?by=client&since=0").await;
    let usage = usage.unwrap()["usage"].clone();
    let groups = usage["groups"].as_array().unwrap().iter();
    let mut used: Vec<_> = groups
        .filter_map(|group| Some((group["client"].as_str()?, group["requests"].as_u64())))
        .collect();
    used.sort_unstable();
    assert_eq!(used[0], ("ocean-helper", Some(1)), "{usage}");
    assert_eq!((used.len(), used[1].0), (2, "tui"), "{usage}");
}

/// The second helper is still at work then. A cancel is about the turn that waits, also
/// when it comes twice, and a stop of the chat is about what the chat has sent.
#[tokio::test]
async fn a_cancel_ends_the_wait_and_leaves_the_helpers_alone() {
    let fixture = Fixture::new().await;
    let (chat, message) = fixture.woken(2).await;
    let answer = fixture.cancel(&message).await;
    assert_eq!(answer["state"], "cancelled");
    assert_eq!(answer["message"], "cancelled while no turn of it ran");
    let answer = fixture
        .once("/v1/running", |answer| waiting(answer).is_none())
        .await;
    assert_eq!(answer["helpers"].as_array().unwrap().len(), 1, "{answer}");
    assert_eq!(fixture.message(&message, "waiting").await, "cancelled");

    // The chat rests, also when the helper has ended.
    fixture.spend(false);
    fixture.script(|script| script.reports = 2);
    assert_eq!(fixture.message(&message, "cancelled").await, "cancelled");
    assert_eq!(fixture.asked().len(), 3);
    let (_, turn) = fixture.say(Some(&chat), "and now?", GLM).await;
    fixture.ended(&chat, &turn).await;
    assert_eq!(count(&fixture.asked(), BOTH), [1, 1, 1]);
    let ended = ["completed", "cancelled", "completed"];
    assert_eq!(
        fixture.told(3).await,
        (2, ended.map(str::to_owned).to_vec())
    );

    // Another chat, whose person presses the key twice.
    fixture.script(|script| *script = Script::default());
    let (chat, message) = fixture.woken(2).await;
    let first = fixture.cancel(&message).await;
    assert_eq!(first["state"], "cancelled");
    assert_eq!(fixture.cancel(&message).await, first);
    let answer = fixture.daemon().get("/v1/running").await.unwrap();
    let helper = answer["helpers"][0]["id"].as_str().unwrap();
    let path = format!("/v1/messages/{helper}");
    let helper = fixture.daemon().get(&path).await.unwrap();
    assert_eq!(helper["cancel_ms"], Value::Null, "nobody has stopped it");
    let stop = json!({ "session_id": chat });
    fixture.post("/v1/messages/cancel", stop).await;
    assert_eq!(fixture.message(&message, "cancelled").await, "cancelled");
    fixture.once("/v1/running", NO_HELPER).await;
}

/// The person goes on with another model instead. Later the chat is woken on that one.
#[tokio::test]
async fn another_message_takes_the_place_of_a_wake_that_waits() {
    let fixture = Fixture::new().await;
    let (chat, message) = fixture.woken(2).await;
    let (_, turn) = fixture.say(Some(&chat), "something else", XAI).await;
    fixture.ended(&chat, &turn).await;
    assert_eq!(count(&fixture.asked(), BOTH), [1, 1, 0]);
    assert_eq!(fixture.message(&message, "waiting").await, "replaced");

    fixture.script(|script| script.reports = 2);
    fixture.message(&message, "done").await;
    assert_eq!(fixture.asked().len(), 5);
    assert_eq!(count(&fixture.asked(), BOTH), [2, 1, 1]);
}

/// Only a command has ended, so the wake goes on with no message and gets one to wait.
#[tokio::test]
async fn a_wake_without_a_message_waits_as_well_and_a_crash_wakes_the_chat_again() {
    a_crash_after_the_wait(0).await;
}

/// The model has read the result then, and nobody has gone on with it.
#[tokio::test]
async fn a_crash_wakes_the_chat_again_also_when_the_wake_had_done_something() {
    a_crash_after_the_wait(1).await;
}

/// The wake meets the limit after so many `rounds`, and Ocean dies in the turn that goes
/// on with it.
async fn a_crash_after_the_wait(rounds: usize) {
    let mut fixture = Fixture::new().await;
    let (chat, turn) = fixture.say(None, "RUN-IT", GLM).await;
    fixture.ended(&chat, &turn).await;
    let asked = fixture.asked().len();
    fixture.script(|script| {
        script.works = rounds > 0;
        script.spent_after = Some(asked + rounds);
    });
    std::fs::write(Path::new(&fixture.root).join("project/go"), "").unwrap();
    let shown = fixture.waits().await;
    assert_eq!(shown["wake"], true, "{shown}");
    let message = shown["waiting"]["message"].as_str().unwrap();
    assert_eq!(fixture.message(message, "waiting").await, "provider_limit");
    assert_eq!(fixture.asked().len(), asked + rounds + 1);

    fixture.spend(false);
    fixture.script(|script| script.silent = true);
    let asked = fixture.asked().len();
    fixture.go_on(message, None).await;
    while fixture.asked().len() == asked {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fixture.daemon = None;
    fixture.script(|script| (script.silent, script.works) = (false, false));
    fixture.restart().await;
    let ended = fixture.message(message, "interrupted").await;
    assert_eq!(ended, "daemon_restarted");
    let path = format!("/v1/sessions/{chat}");
    fixture
        .once(&path, |answer| {
            answer["session"]["last_turn_status"] == "completed"
        })
        .await;
    assert_eq!(fixture.asked().len(), asked + 2);
    let words = [MARKER, "kind=\\\"job\\\"", "An earlier turn for this"];
    assert_eq!(count(&fixture.asked(), words), [2, 1, 1]);
}

//! A person beside twenty jobs, with the real daemon and a stand-in for the model.
#![cfg(unix)]

mod fixture_daemon;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::State,
    http::{header::CONTENT_TYPE, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use fixture_daemon::{fixture_root, start, Daemon};
use serde_json::{json, Value};

const LIMIT: Duration = Duration::from_secs(60);

/// What the stand-in for the model was asked and how it answers.
#[derive(Default)]
struct Model {
    /// The command that the first round of a turn asks for.
    command: Option<&'static str>,
    /// How many requests it still refuses.
    refusals: usize,
    /// The prompts of the turns in the order of their requests, refused ones too.
    asked: Vec<String>,
    /// How many requests have no answer yet.
    open: usize,
    /// How many of `asked` came before the first answer after the last refusal.
    asked_first: usize,
    /// The last result of a command that each turn sent back.
    results: Vec<(String, String)>,
}

type Shared = Arc<Mutex<Model>>;

async fn answer(State(model): State<Shared>, Json(request): Json<Value>) -> Response {
    let messages = request["messages"].as_array().unwrap();
    let text = |role: &str| {
        let message = messages.iter().rfind(|message| message["role"] == role)?;
        let content = &message["content"];
        Some(
            content
                .as_str()
                .map_or_else(|| content.to_string(), str::to_owned),
        )
    };
    let prompt = text("user").unwrap();
    let result = text("tool");
    // The title of a chat is no turn.
    let is_turn = request["tools"].as_array().is_some_and(|t| !t.is_empty());
    if is_turn {
        let refused = {
            let mut model = model.lock().unwrap();
            model.asked.push(prompt.clone());
            model.open += 1;
            let refused = model.refusals > 0;
            model.refusals = model.refusals.saturating_sub(1);
            refused
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut model = model.lock().unwrap();
        model.open -= 1;
        if refused {
            model.asked_first = 0;
            let headers = [("retry-after", "3")];
            return (StatusCode::TOO_MANY_REQUESTS, headers, "slow down").into_response();
        }
        if model.asked_first == 0 {
            model.asked_first = model.asked.len();
        }
    }
    let command = model.lock().unwrap().command.filter(|_| is_turn);
    let choice = match (command, &result) {
        (Some(command), None) => {
            let arguments = json!({ "command": command }).to_string();
            let function = json!({"name": "bash", "arguments": arguments});
            let call = json!({"index": 0, "id": "call", "type": "function", "function": function});
            json!({"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"})
        }
        _ => json!({"delta": {"content": "done"}, "finish_reason": "stop"}),
    };
    if let Some(result) = result {
        model.lock().unwrap().results.push((prompt, result));
    }
    let body = format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [choice]}));
    ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
}

struct Fixture {
    _folder: tempfile::TempDir,
    root: PathBuf,
    daemon: Daemon,
    model: Shared,
    owner_key: String,
}

async fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

impl Fixture {
    async fn new(model: Model) -> Self {
        let model = Arc::new(Mutex::new(model));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = format!("http://{}/v1", listener.local_addr().unwrap());
        let app = Router::new().route("/v1/chat/completions", post(answer));
        let app = app.with_state(model.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let folder = tempfile::tempdir().unwrap();
        let root = fixture_root(&folder);
        let daemon = start(&root, |command| {
            command
                .env("OCEAN_MODEL", "glm/glm-5.4")
                .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
                .env("OCEAN_GLM_API_KEY", "fixture-key")
                .env("OCEAN_GLM_BASE_URL", upstream)
                .env("OCEAN_YOLO", "1");
        })
        .await;
        let owner_key = std::fs::read_to_string(root.join("config/operator.key")).unwrap();
        Self {
            _folder: folder,
            root,
            daemon,
            model,
            owner_key: owner_key.trim().to_owned(),
        }
    }

    /// Ask for a turn as `client`. The answer has its chat.
    async fn turn(&self, prompt: &str, client: &str, key: Option<&str>) -> (StatusCode, Value) {
        let turn = json!({
            "prompt": prompt,
            "cwd": self.root,
            "client_type": client,
            // Every program sends one too.
            "decision_token": "a-secret-of-this-turn",
        });
        let url = format!("{}/v1/agent/turns", self.daemon.base);
        let mut request = self.daemon.client.post(url).json(&turn);
        if let Some(key) = key {
            request = request.header("x-ocean-operator", key);
        }
        let answer = request.send().await.unwrap();
        (answer.status(), answer.json().await.unwrap())
    }

    async fn ended(&self, turn: &Value) {
        let chat = format!("/v1/sessions/{}", turn["session_id"].as_str().unwrap());
        let deadline = Instant::now() + LIMIT;
        while self.daemon.get(&chat).await.unwrap()["session"]["last_turn_status"] != "completed" {
            assert!(Instant::now() < deadline, "the turn does not end");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The priority that the command of this turn printed.
    fn priority(&self, prompt: &str) -> i32 {
        let model = self.model.lock().unwrap();
        let mut results = model.results.iter();
        let (_, result) = results.find(|(asked, _)| asked.contains(prompt)).unwrap();
        result.lines().next().unwrap().trim().parse().unwrap()
    }
}

fn files(folder: &Path) -> usize {
    folder.read_dir().map_or(0, Iterator::count)
}

#[tokio::test]
async fn twenty_jobs_leave_a_person_a_turn_and_give_way_to_their_commands() {
    let command = "ps -o nice= -p $$; mkdir -p running; touch running/$$; \
                   while [ ! -e go ]; do sleep 0.1; done";
    let fixture = Fixture::new(Model {
        command: Some(command),
        ..Model::default()
    })
    .await;
    let running = fixture.root.join("running");
    let mut jobs = Vec::new();
    for job in 0..20 {
        let (status, turn) = fixture.turn(&format!("job {job};"), "factory", None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
        jobs.push(turn);
    }
    wait_until("twenty commands run", || files(&running) == 20).await;

    let key = Some(fixture.owner_key.as_str());
    for (client, key) in [
        ("factory", None),
        // It only says that it is a person's.
        ("tui", None),
        ("tui", Some("not-the-key-of-the-owner")),
        // It is the owner's, but nobody sits in front of it.
        ("factory", key),
        ("somebody-new", key),
    ] {
        let (status, refused) = fixture.turn("one more", client, key).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{client}: {refused}");
    }

    let mut people = Vec::new();
    for person in 0..4 {
        let prompt = format!("person {person};");
        let (status, turn) = fixture.turn(&prompt, "tui", key).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
        people.push(turn);
    }
    let (status, _) = fixture.turn("one more", "tui", key).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "the pool is full");

    wait_until("all commands run", || files(&running) == 24).await;
    std::fs::write(fixture.root.join("go"), "").unwrap();
    for turn in jobs.iter().chain(&people) {
        fixture.ended(turn).await;
    }
    let own = fixture.priority("person 0;");
    assert!((1..4).all(|person| fixture.priority(&format!("person {person};")) == own));
    assert!((0..20).all(|job| fixture.priority(&format!("job {job};")) == own + 10));
}

#[tokio::test]
async fn after_a_rate_limit_one_request_goes_first_and_it_is_a_persons() {
    let fixture = Fixture::new(Model {
        refusals: 1,
        ..Model::default()
    })
    .await;
    let asked = || fixture.model.lock().unwrap().asked.len();
    let (_, first) = fixture.turn("job 0;", "factory", None).await;
    let mut turns = vec![first];
    wait_until("the first request arrives", || asked() == 1).await;
    // Its refusal is on the way.
    wait_until("the login is limited", || {
        fixture.model.lock().unwrap().refusals == 0 && fixture.model.lock().unwrap().open == 0
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for job in 1..4 {
        let (_, turn) = fixture.turn(&format!("job {job};"), "factory", None).await;
        turns.push(turn);
    }
    // Only a name: it stands with the jobs.
    let (_, claim) = fixture.turn("claim;", "tui", None).await;
    turns.push(claim);
    let key = Some(fixture.owner_key.as_str());
    let (_, person) = fixture.turn("person;", "tui", key).await;
    turns.push(person);
    assert_eq!(asked(), 1, "nobody asks while the limit lasts");
    for turn in &turns {
        fixture.ended(turn).await;
    }
    let model = fixture.model.lock().unwrap();
    assert_eq!(model.asked.len(), 7, "{:?}", model.asked);
    assert!(model.asked[1].contains("person;"), "{:?}", model.asked);
    // Two go together then.
    let next = &model.asked[2..4];
    assert!(next.iter().any(|it| it.contains("job 0;")), "{next:?}");
    assert_eq!(model.asked_first, 2, "the others wait for its answer");
}

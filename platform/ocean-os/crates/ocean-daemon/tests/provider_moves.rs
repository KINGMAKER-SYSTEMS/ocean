//! A turn of the real `ocean-daemon` whose provider stops in the middle, with fake
//! providers behind the shipped HTTP routes.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::{Path, State},
    http::{header::CONTENT_TYPE, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use fixture_daemon::{fixture_root, start, Daemon};
use serde_json::{json, Value};

/// Which provider was asked, and how many tool results it was sent.
type Asked = Arc<Mutex<Vec<(String, usize)>>>;

/// GLM runs one command a round and is spent in its third round. MiniMax refuses
/// everything. xAI runs a third command and answers.
async fn provider(
    State(asked): State<Asked>,
    Path(name): Path<String>,
    Json(request): Json<Value>,
) -> Response {
    if request["tools"].is_null() {
        // The title of the chat.
        return StatusCode::BAD_REQUEST.into_response();
    }
    let messages = request["messages"].as_array().unwrap();
    let results = messages.iter().filter(|it| it["role"] == "tool").count();
    asked.lock().unwrap().push((name.clone(), results));
    let choice = match (name.as_str(), results) {
        ("glm", 0 | 1) | ("xai", 2) => {
            let command = json!({"command": format!("echo {results} >> ran.txt")}).to_string();
            let function = json!({"name": "bash", "arguments": command});
            let id = format!("call_{results}");
            let call = json!({"index": 0, "id": id, "type": "function", "function": function});
            json!({"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"})
        }
        ("xai", _) => json!({"delta": {"content": "all done"}, "finish_reason": "stop"}),
        ("glm", _) => {
            // Z.AI's code for a spent plan. Waiting does not help.
            let body = json!({"error": {"code": "1308", "message": "fixture limit"}});
            return (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response();
        }
        _ => {
            let body = json!({"error": {"message": "fixture balance"}});
            return (StatusCode::PAYMENT_REQUIRED, Json(body)).into_response();
        }
    };
    let body = format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [choice]}));
    ([(CONTENT_TYPE, "text/event-stream")], body).into_response()
}

struct Fixture {
    daemon: Daemon,
    asked: Asked,
    project: PathBuf,
    _folder: tempfile::TempDir,
}

impl Fixture {
    /// `listed` is what the person allows as a stand-in.
    async fn new(listed: &str) -> Self {
        let asked = Asked::default();
        let routes = Router::new()
            .route("/{provider}/chat/completions", post(provider))
            .with_state(asked.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });

        let folder = tempfile::tempdir().unwrap();
        let root = fixture_root(&folder);
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        let mut git = Command::new("git");
        let git = git
            .args(["init", "-q"])
            .current_dir(&project)
            .env("HOME", &root);
        assert!(git.status().unwrap().success());
        let daemon = start(&root, |command| {
            command
                .env("OCEAN_MODEL", "glm/glm-5.4")
                .env("OCEAN_PROVIDER_FALLBACK", listed)
                .env("OCEAN_YOLO", "1");
            for (key, name, provider) in [
                ("OCEAN_GLM_API_KEY", "GLM", "glm"),
                ("OCEAN_MINIMAX_API_KEY", "MINIMAX", "minimax"),
                ("XAI_API_KEY", "XAI", "xai"),
            ] {
                command.env(key, "fixture-key").env(
                    format!("OCEAN_{name}_BASE_URL"),
                    format!("{base}/{provider}"),
                );
            }
        })
        .await;
        Self {
            daemon,
            asked,
            project,
            _folder: folder,
        }
    }

    /// Runs one turn and returns the session after it.
    async fn turn(&self, turn: Value) -> Value {
        let mut turn = turn;
        turn["prompt"] = "work".into();
        turn["cwd"] = json!(self.project);
        turn["client_type"] = "tui".into();
        let request = self
            .daemon
            .client
            .post(format!("{}/v1/agent/turns", self.daemon.base));
        let ack: Value = request
            .json(&turn)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ack["ok"], true, "{ack}");
        let path = format!("/v1/sessions/{}", ack["session_id"].as_str().unwrap());
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let session = self.daemon.get(&path).await.unwrap()["session"].clone();
                if session["last_turn_status"] != "running" {
                    break session;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the turn never ended")
    }

    fn asked(&self) -> Vec<(String, usize)> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    /// What each command left behind when it ran.
    fn ran(&self) -> String {
        std::fs::read_to_string(self.project.join("ran.txt")).unwrap()
    }
}

fn asked(expected: &[(&str, usize)]) -> Vec<(String, usize)> {
    let expected = expected.iter();
    expected.map(|(name, n)| (name.to_string(), *n)).collect()
}

#[tokio::test]
async fn round_three_goes_to_the_third_route_and_no_tool_runs_twice() {
    let fixture = Fixture::new("minimax/MiniMax-M4, xai/grok-4.7").await;
    let session = fixture.turn(json!({})).await;
    assert_eq!(session["last_turn_status"], "completed", "{session}");
    assert_eq!(fixture.ran(), "0\n1\n2\n");
    let order = [
        ("glm", 0),
        ("glm", 1),
        ("glm", 2),
        ("minimax", 2),
        ("xai", 2),
        ("xai", 3),
    ];
    assert_eq!(fixture.asked(), asked(&order));
    assert_eq!(session["last_turn_model_rounds"], 4, "{session}");
    assert_eq!(session["requested_model"], "glm-5.4");
    assert_eq!(session["effective_provider"], "xai");

    // The changes of the whole turn are one step to take back.
    let id = session["id"].as_str().unwrap();
    let changes = format!("/v1/sessions/{id}/changes");
    let changes = fixture.daemon.get(&changes).await.unwrap();
    assert_eq!(changes["turns"].as_array().unwrap().len(), 1, "{changes}");

    // Both spent providers rest now, but the one that was chosen is asked again, and
    // then the one that finished the last turn.
    let session = fixture.turn(json!({"session_id": id})).await;
    assert_eq!(session["last_turn_status"], "completed", "{session}");
    assert_eq!(fixture.asked(), asked(&[("glm", 3), ("xai", 3)]));
}

#[tokio::test]
async fn an_exact_model_or_an_unproven_route_is_not_swapped() {
    let fixture = Fixture::new("xai/grok-4.7").await;
    let exact = json!({"model_id": "glm/glm-5.4", "exact_model": true});
    let session = fixture.turn(exact).await;
    assert_eq!(session["last_turn_status"], "failed", "{session}");
    assert_eq!(fixture.ran(), "0\n1\n");
    assert_eq!(
        fixture.asked(),
        asked(&[("glm", 0), ("glm", 1), ("glm", 2)])
    );

    // MiniMax is in Ocean's own order, but nobody listed it and it never answered.
    let fixture = Fixture::new("").await;
    let session = fixture.turn(json!({})).await;
    assert_eq!(session["last_turn_status"], "failed", "{session}");
    assert_eq!(
        fixture.asked(),
        asked(&[("glm", 0), ("glm", 1), ("glm", 2)])
    );
}

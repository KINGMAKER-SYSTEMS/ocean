//! Exercise the shipped HTTP routes and provider retry/timeout path in an isolated daemon.
use axum::{
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use std::{
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Clone, Copy)]
enum Failure {
    RateLimit,
    Ceiling,
    Idle,
    BodyDecode,
    MissingTerminal,
}

fn sse(body: impl Into<Body>) -> Response {
    ([("Content-Type", "text/event-stream")], body.into()).into_response()
}

const TOOL_ROUND: &str = concat!(
    r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_fixture","type":"function","function":{"name":"bash","arguments":"{\"command\":\"true\"}"}}]},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);

const BLANK_DELTAS: &str =
    "data: {\"choices\":[{\"delta\":{\"content\":\" \\n\",\"reasoning_content\":\" \\n\"}}]}\n\n";

async fn upstream_response(failure: Failure, call: usize, request: Value) -> Response {
    match failure {
        Failure::Ceiling => std::future::pending().await,
        Failure::Idle => {
            let partial = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
            let body = stream::iter([Ok::<_, std::io::Error>(partial)]).chain(stream::pending());
            sse(Body::from_stream(body))
        }
        Failure::RateLimit => (
            StatusCode::TOO_MANY_REQUESTS,
            [("Retry-After-Ms", "1")],
            Json(json!({"error": {"code": "1302", "message": "fixture rate limit"}})),
        )
            .into_response(),
        Failure::BodyDecode | Failure::MissingTerminal if call == 0 => sse(TOOL_ROUND),
        Failure::BodyDecode | Failure::MissingTerminal => {
            // Every retry must resume the failed round with the same single tool result.
            let tool_results: Vec<_> = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "tool")
                .collect();
            assert_eq!(tool_results.len(), 1, "{request}");
            assert_eq!(tool_results[0]["tool_call_id"], "call_fixture");
            if matches!(failure, Failure::BodyDecode) {
                let first_chunk =
                    stream::iter([Ok(axum::body::Bytes::from_static(BLANK_DELTAS.as_bytes()))]);
                let interrupted = stream::once(async {
                    // Let the first chunk reach reqwest before closing mid-body.
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Err(std::io::Error::other("fixture interrupted response"))
                });
                let broken_body = first_chunk.chain(interrupted);
                sse(Body::from_stream(broken_body))
            } else {
                sse(BLANK_DELTAS)
            }
        }
    }
}

#[tokio::test]
async fn terminal_provider_error_is_visible_in_request_and_session() {
    for (failure, expected, persisted, expected_calls) in [
        (
            Failure::RateLimit,
            "status 429",
            "provider returned an error (status 429)",
            3,
        ),
        (
            Failure::Ceiling,
            "provider round exceeded its 1s total ceiling",
            "provider_round_timeout",
            2,
        ),
        (
            Failure::BodyDecode,
            "error decoding response body",
            "provider_error",
            3,
        ),
        (
            Failure::MissingTerminal,
            "stream ended without its terminal frame",
            "provider_error",
            3,
        ),
        (
            Failure::Idle,
            "provider round idle stall after 1s without data",
            "provider_round_idle_timeout",
            2,
        ),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let upstream = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(request): Json<Value>| {
                let call = counter.fetch_add(1, Ordering::SeqCst);
                upstream_response(failure, call, request)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        std::fs::create_dir(root.join("config")).unwrap();
        let model = if matches!(failure, Failure::Ceiling) {
            std::fs::write(
                root.join("config/ocean.toml"),
                "[provider_round_timeout_secs]\nglm = 20\n'glm/glm-5.3' = 1",
            )
            .unwrap();
            "glm/glm-5.3"
        } else {
            "glm/glm-5.4"
        };
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        drop(reservation);
        let member = format!("fixture-{}", uuid::Uuid::new_v4());
        let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"));
        command.env_clear();
        for key in ["PATH", "SYSTEMROOT", "TMPDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut daemon = Daemon(
            command
                .env("HOME", root)
                .env("USERPROFILE", root)
                .env("XDG_CONFIG_HOME", root.join("xdg"))
                .env("OCEAN_CONFIG_DIR", root.join("config"))
                .env("OCEAN_AUTH_FILE", root.join("auth.json"))
                .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
                .env("CLAUDE_CONFIG_DIR", root.join("claude"))
                .env("OCEAN_MEMBER_ID", &member)
                .env("OCEAN_BIND", address.to_string())
                .env("OCEAN_UNSUPERVISED", "1")
                .env("OCEAN_LONGHOUSE_MODE", "disabled")
                .env("OCEAN_MODEL", model)
                .env("OCEAN_YOLO", "1")
                .env("OCEAN_GLM_API_KEY", "fixture-key")
                .env("OCEAN_GLM_BASE_URL", &provider)
                // Never fall back to a real provider.
                .env("OCEAN_PROVIDER_FALLBACK", model)
                .env("OCEAN_RETRY_MAX_ATTEMPTS", "3")
                .env("OCEAN_PROVIDER_ROUND_TIMEOUT_SECS", "30")
                .env(
                    "OCEAN_PROVIDER_STALL_SECS",
                    if matches!(failure, Failure::Idle) {
                        "1"
                    } else {
                        "30"
                    },
                )
                .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
                .current_dir(root)
                .stdin(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let base = format!("http://{address}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                assert!(
                    daemon.0.try_wait().unwrap().is_none(),
                    "fixture daemon exited"
                );
                if let Ok(response) = client.get(format!("{base}/v1/identity")).send().await {
                    let identity: Value = response.json().await.unwrap();
                    assert_eq!(identity["member_id"], member, "not the fixture daemon");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("fixture daemon startup");

        let ack: Value = client
            .post(format!("{base}/v1/agent/turns"))
            .json(&json!({
                "prompt": "ping",
                "cwd": root,
                "client_type": "test",
                "message_id": uuid::Uuid::new_v4(),
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ack["ok"], true, "{ack}");
        let request = tokio::time::timeout(Duration::from_secs(35), async {
            loop {
                let body: Value = client
                    .get(format!("{base}/v1/requests"))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if let Some(request) = body["requests"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["request_id"] == ack["turn_id"] && r["state"] == "errored")
                {
                    break request.clone();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("turn should reach errored state");
        let error = request["error"].as_str().expect("terminal error field");
        assert!(error.contains(expected), "{request}");
        assert_eq!(request["error"], request["message"]);
        assert_eq!(request["last_event"]["error"], error);
        assert!(!error.contains("→") && !error.contains("←"), "{request}");
        assert!(!error.contains("thinking:"), "{request}");
        assert_eq!(calls.load(Ordering::SeqCst), expected_calls, "{request}");
        if matches!(failure, Failure::RateLimit) {
            assert!(
                error.contains("retried") && error.contains("1302"),
                "{error}"
            );
        }

        let detail: Value = client
            .get(format!(
                "{base}/v1/sessions/{}",
                ack["session_id"].as_str().unwrap()
            ))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["session"]["last_turn_status"], "failed");
        assert_eq!(detail["session"]["last_turn_error"], error);

        // Live detail can report the original error, but the durable session
        // must never retain raw provider bodies.
        let filename = format!("{}.json", ack["session_id"].as_str().unwrap());
        let path = std::fs::read_dir(root.join("config/sessions"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join(&filename))
            .find(|path| path.is_file())
            .expect("persisted session");
        let stored = std::fs::read_to_string(path).unwrap();
        let session: Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(session["last_turn_error"], persisted);
        assert!(!stored.contains("fixture rate limit"));

        // The same holds for the turn's message and its saved row.
        let message_id = ack["message_id"].as_str().unwrap();
        // The message has ended once the turn has given its session up.
        let message = tokio::time::timeout(Duration::from_secs(35), async {
            loop {
                let message: Value = client
                    .get(format!("{base}/v1/messages/{message_id}"))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if message["state"] != "running" {
                    break message;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the message should end");
        assert_eq!(message["state"], "failed", "{message}");
        assert_eq!(message["result"]["error"], error, "{message}");
        let saved: String = rusqlite::Connection::open(root.join("config/rooms.db"))
            .unwrap()
            .query_row("SELECT result FROM session_messages", [], |row| row.get(0))
            .unwrap();
        assert!(!saved.contains("fixture rate limit"), "{saved}");
        let saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved["error"], persisted);
        drop(daemon);
        server.abort();
    }
}

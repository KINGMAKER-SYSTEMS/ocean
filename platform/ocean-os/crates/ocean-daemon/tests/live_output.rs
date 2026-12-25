//! What a command prints, from the real `ocean-daemon` to a reader of its events
//! while the command still runs.
#![cfg(unix)]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use axum::{http::header::CONTENT_TYPE, response::IntoResponse, routing::post, Json, Router};
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(60);

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A provider that asks for one command and then ends the turn.
async fn provider(Json(request): Json<Value>) -> impl IntoResponse {
    let messages = request["messages"].as_array().unwrap();
    let has_result = messages.iter().any(|message| message["role"] == "tool");
    let choice = if has_result {
        json!({"delta": {"content": "done"}, "finish_reason": "stop"})
    } else {
        let arguments = json!({"command": "echo a; sleep 3; echo b"}).to_string();
        let function = json!({"name": "bash", "arguments": arguments});
        let call = json!({"index": 0, "id": "call", "type": "function", "function": function});
        json!({"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"})
    };
    let body = format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [choice]}));
    ([(CONTENT_TYPE, "text/event-stream")], body)
}

/// One event about a tool call, and whether its frame had an id.
struct Seen {
    at: Instant,
    has_id: bool,
    event: Value,
}

/// Read the frames of `url` about tool calls and turns until the connection ends.
async fn read(client: &reqwest::Client, url: String) -> UnboundedReceiver<Seen> {
    let response = client.get(url).send().await.unwrap();
    let mut body = response.error_for_status().unwrap().bytes_stream();
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        let mut buffer = Vec::new();
        while let Some(Ok(bytes)) = body.next().await {
            buffer.extend_from_slice(&bytes);
            while let Some(end) = buffer.windows(2).position(|pair| pair == b"\n\n") {
                let frame: Vec<u8> = buffer.drain(..end + 2).collect();
                let frame = String::from_utf8(frame).unwrap();
                let line = |field| frame.lines().find_map(|line| line.strip_prefix(field));
                let Some(data) = line("data:") else { continue };
                let seen = Seen {
                    at: Instant::now(),
                    has_id: line("id:").is_some(),
                    event: serde_json::from_str(data).unwrap(),
                };
                let kind = seen.event["type"].as_str().unwrap_or_default();
                if (kind.starts_with("tool_call") || kind == "turn_finished")
                    && tx.send(seen).is_err()
                {
                    return;
                }
            }
        }
    });
    rx
}

/// The events up to and with the first one of type `last`.
async fn until(events: &mut UnboundedReceiver<Seen>, last: &str) -> Vec<Seen> {
    timeout(LIMIT, async {
        let mut seen = Vec::new();
        loop {
            seen.push(events.recv().await.expect("the stream ended"));
            if seen.last().unwrap().event["type"] == last {
                return seen;
            }
        }
    })
    .await
    .expect("no such event in time")
}

fn kinds(seen: &[Seen]) -> Vec<&str> {
    let kinds = seen.iter().map(|seen| seen.event["type"].as_str());
    kinds.map(Option::unwrap).collect()
}

#[tokio::test]
async fn a_reader_sees_each_line_while_the_command_runs() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().route("/v1/chat/completions", post(provider));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    std::fs::create_dir(root.join("config")).unwrap();
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reservation.local_addr().unwrap();
    drop(reservation);
    let member = format!("fixture-{}", uuid::Uuid::new_v4());
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"));
    command.env_clear();
    for key in ["PATH", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("xdg"))
        .env("OCEAN_CONFIG_DIR", root.join("config"))
        .env("OCEAN_AUTH_FILE", root.join("auth.json"))
        .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
        .env("CLAUDE_CONFIG_DIR", root.join("claude"))
        .env("OCEAN_MEMBER_ID", &member)
        .env("OCEAN_BIND", address.to_string())
        .env("OCEAN_UNSUPERVISED", "1")
        .env("OCEAN_LONGHOUSE_MODE", "disabled")
        .env("OCEAN_MODEL", "glm/glm-5.4")
        .env("OCEAN_YOLO", "1")
        .env("OCEAN_GLM_API_KEY", "fixture-key")
        .env("OCEAN_GLM_BASE_URL", &upstream)
        .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
        .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
        .current_dir(root)
        .stdin(Stdio::null());
    let mut daemon = Daemon(command.spawn().unwrap());

    let base = format!("http://{address}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    timeout(LIMIT, async {
        loop {
            assert!(daemon.0.try_wait().unwrap().is_none(), "the daemon ended");
            if let Ok(response) = client.get(format!("{base}/v1/identity")).send().await {
                let identity: Value = response.json().await.unwrap();
                assert_eq!(identity["member_id"], member, "not the fixture daemon");
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon did not start");

    let send = |path: &str, body: Value| {
        let request = client.post(format!("{base}{path}")).json(&body);
        async move {
            let response = request.send().await.unwrap().error_for_status().unwrap();
            response.json::<Value>().await.unwrap()
        }
    };
    let created = send("/v1/agent/sessions", json!({"workspace_root": root})).await;
    let session = created["session_id"].as_str().unwrap();
    let events = format!("{base}/v1/agent/events");
    let live = format!("{events}?session_id={session}&live_output=1");
    let mut first = read(&client, live.clone()).await;
    let mut unasked = read(&client, format!("{events}?session_id={session}")).await;
    let mut all = read(&client, format!("{events}?all=1&live_output=1")).await;
    let turn = json!({"prompt": "go", "cwd": root, "session_id": session, "client_type": "test"});
    assert_eq!(send("/v1/agent/turns", turn).await["ok"], true);

    let start = until(&mut first, "tool_call_chunk").await;
    assert_eq!(kinds(&start), ["tool_call_started", "tool_call_chunk"]);
    assert!(start[0].event["started_at_ms"].as_u64().is_some());
    let piece = &start[1];
    let expected = json!({
        "type": "tool_call_chunk",
        "session_id": session,
        "turn_id": start[0].event["turn_id"],
        "call_id": start[0].event["call"]["id"],
        "offset": 0,
        "chunk": "a\n",
    });
    assert_eq!(piece.event, expected);
    assert!(!piece.has_id, "a piece must not become a replay anchor");

    // One that joins now gets the call and what was printed before, once.
    let mut second = read(&client, live).await;
    let second = until(&mut second, "tool_call_finished").await;
    let rest = until(&mut first, "turn_finished").await;

    assert_eq!(second[0].event, start[0].event);
    assert!(!second[0].has_id, "it is not a new event");
    let texts: Vec<_> = second[1..second.len() - 1]
        .iter()
        .map(|seen| (seen.event["offset"].as_u64(), seen.event["chunk"].as_str()))
        .collect();
    assert_eq!(texts[0], (Some(0), Some("a\n")));
    assert!(texts[1..]
        .iter()
        .all(|text| *text == (Some(2), Some("b\n"))));

    let finished = rest
        .iter()
        .find(|seen| seen.event["type"] == "tool_call_finished");
    let finished = finished.unwrap();
    assert_eq!(finished.event["result"]["output"], "a\nb\n\n[exit 0]");
    let ahead = finished.at - piece.at;
    assert!(ahead > Duration::from_secs(1), "only {ahead:?} ahead");
    // Without the flag or without a session there are no pieces.
    for events in [&mut unasked, &mut all] {
        let seen = until(events, "turn_finished").await;
        let ends = ["tool_call_started", "tool_call_finished", "turn_finished"];
        assert_eq!(kinds(&seen), ends);
    }
}

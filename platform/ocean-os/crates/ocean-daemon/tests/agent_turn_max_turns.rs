//! Exercise `AgentTurnRequest::max_turns`, stop reason `"max_turns"`, and
//! truthful model-round reporting against the real `ocean-daemon` binary.
use axum::{
    body::Body,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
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

fn sse(body: impl Into<Body>) -> Response {
    ([("Content-Type", "text/event-stream")], body.into()).into_response()
}

fn tool_round_sse(call: usize, path: &str) -> Response {
    let payload = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_{call}\",\"type\":\"function\",\"function\":{{\"name\":\"ls\",\"arguments\":\"{{\\\"path\\\":\\\"{path}\\\"}}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
    );
    sse(payload)
}

fn text_round_sse(text: &str) -> Response {
    let chunk = json!({
        "choices": [{
            "delta": { "content": text },
            "finish_reason": "stop"
        }]
    });
    sse(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
}

#[derive(Clone, Copy)]
enum Mode {
    /// Stops calling tools when the last round's note says so (3 rounds total
    /// for max_turns=3). Each call differs from the one before, so the repeat
    /// guard stays out of it.
    ObeyNote,
    /// Makes the very same call every round until that note comes.
    RepeatSameCall,
    /// Attempts one more tool call on the synthesis round, then summarizes on
    /// the extra round (4 rounds total for max_turns=3).
    ToolOnSynthesisThenSummary,
    /// Finishes immediately on round 1 without hitting the cap.
    FinishEarly,
}

/// What one round sent to the provider.
struct SentRound {
    system_and_tools: String,
    told_to_wrap_up: bool,
    max_tokens: Option<u64>,
}

impl SentRound {
    fn of(request: &Value) -> Self {
        Self {
            system_and_tools: json!([request["messages"][0], request["tools"]]).to_string(),
            told_to_wrap_up: request["messages"]
                .to_string()
                .contains("[Ocean runtime: this turn's tool budget is used up."),
            max_tokens: request["max_tokens"].as_u64(),
        }
    }
}

/// A turn of 105 rounds can take more than half a minute on a busy machine.
const TURN_TIMEOUT: Duration = Duration::from_secs(120);

async fn read_turn_finished_sse(
    client: &reqwest::Client,
    base: &str,
    session_id: &str,
    turn_id: &str,
) -> Value {
    let response = client
        .get(format!(
            "{base}/v1/agent/events?session_id={session_id}&replay=1"
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    tokio::time::timeout(TURN_TIMEOUT, async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim_end_matches('\r').to_string();
                buffer.drain(..=pos);
                if let Some(data) = line.strip_prefix("data:") {
                    let data = data.trim();
                    if let Ok(value) = serde_json::from_str::<Value>(data) {
                        if value["type"] == "turn_finished" && value["turn_id"] == turn_id {
                            return value;
                        }
                    }
                }
            }
        }
        panic!("SSE stream ended before turn_finished for {turn_id}");
    })
    .await
    .expect("timed out waiting for turn_finished SSE event")
}

#[tokio::test]
async fn agent_turn_honours_max_turns_and_reports_stop_reason_and_true_rounds() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(Mutex::new(Mode::ObeyNote));
    let sent = Arc::new(Mutex::new(Vec::<SentRound>::new()));

    let counter = calls.clone();
    let mode_ref = mode.clone();
    let sent_ref = sent.clone();
    let upstream = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| {
            let call = counter.fetch_add(1, Ordering::SeqCst);
            let current_mode = *mode_ref.lock().unwrap();
            let round = SentRound::of(&request);
            let told_to_wrap_up = round.told_to_wrap_up;
            sent_ref.lock().unwrap().push(round);
            async move {
                match current_mode {
                    Mode::FinishEarly => text_round_sse("All done early."),
                    Mode::ObeyNote | Mode::RepeatSameCall => {
                        if told_to_wrap_up {
                            text_round_sse("Summary at budget boundary.")
                        } else {
                            let vary = matches!(current_mode, Mode::ObeyNote) && call % 2 == 1;
                            tool_round_sse(call, if vary { "./" } else { "." })
                        }
                    }
                    Mode::ToolOnSynthesisThenSummary => {
                        if call < 3 {
                            tool_round_sse(call, ".")
                        } else {
                            text_round_sse("Summary after refused tool call.")
                        }
                    }
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    std::fs::create_dir(root.join("config")).unwrap();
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
            .env("OCEAN_MODEL", "glm/glm-5.4")
            .env("OCEAN_YOLO", "1")
            .env("OCEAN_GLM_API_KEY", "fixture-key")
            .env("OCEAN_GLM_BASE_URL", &provider)
            .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
            .env("OCEAN_PROVIDER_ROUND_TIMEOUT_SECS", "30")
            .env("OCEAN_PROVIDER_STALL_SECS", "30")
            .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
            .current_dir(root)
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let base = format!("http://{address}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(TURN_TIMEOUT)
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

    for (case_mode, max_turns, expected_rounds, summary_rounds, expected_stop_reason) in [
        (Mode::ObeyNote, 3u32, 3u32, 1, "max_turns"),
        (Mode::ToolOnSynthesisThenSummary, 3u32, 4u32, 2, "max_turns"),
        (Mode::FinishEarly, 3u32, 1u32, 0, "completed"),
        // Exceeds MAX_SESSION_MESSAGES (200) so the stored transcript is
        // trimmed, yet model_rounds and last_turn_model_rounds still report the
        // true round count.
        (Mode::ObeyNote, 105u32, 105u32, 1, "max_turns"),
        // Six identical rounds in a row, then the summary round.
        (Mode::RepeatSameCall, 105u32, 7u32, 1, "repeat"),
    ] {
        calls.store(0, Ordering::SeqCst);
        *mode.lock().unwrap() = case_mode;

        let ack: Value = client
            .post(format!("{base}/v1/agent/turns"))
            .json(&json!({
                "prompt": "inspect workspace",
                "cwd": root,
                "client_type": "test",
                "max_turns": max_turns,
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
        let session_id = ack["session_id"].as_str().unwrap().to_string();
        let turn_id = ack["turn_id"].as_str().unwrap().to_string();

        let finished = read_turn_finished_sse(&client, &base, &session_id, &turn_id).await;
        let observed_calls = calls.load(Ordering::SeqCst);
        assert_eq!(observed_calls, expected_rounds as usize, "{finished}");
        if max_turns == 3 {
            assert!(
                observed_calls <= 4,
                "max_turns 3 must stop after at most 4 model rounds, ran {observed_calls}"
            );
        }
        assert_eq!(finished["stop_reason"], expected_stop_reason, "{finished}");
        assert_eq!(finished["model_rounds"], expected_rounds, "{finished}");
        let rounds = std::mem::take(&mut *sent.lock().unwrap());
        let (working, summary) = rounds.split_at(rounds.len() - summary_rounds);
        assert!(!working.iter().any(|round| round.told_to_wrap_up));
        assert!(working.iter().all(|round| round.max_tokens.is_none()));
        assert!(summary.iter().all(|round| round.told_to_wrap_up));
        assert!(summary.iter().all(|round| round.max_tokens == Some(32_768)));
        assert!(
            rounds
                .iter()
                .all(|round| round.system_and_tools == rounds[0].system_and_tools),
            "the system prompt and the tools must stay the same in every round"
        );

        // The message has ended once the turn has given its session up.
        let message = tokio::time::timeout(Duration::from_secs(35), async {
            loop {
                let message: Value = client
                    .get(format!("{base}/v1/messages/{turn_id}"))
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
        // Stopped at a limit is still `done`; the stop reason tells the caller.
        assert_eq!(message["state"], "done", "{message}");
        assert_eq!(message["reason"], Value::Null, "{message}");
        let result = &message["result"];
        assert_eq!(result["stop_reason"], expected_stop_reason, "{message}");
        assert_eq!(result["model_rounds"], expected_rounds, "{message}");

        let detail: Value = client
            .get(format!("{base}/v1/sessions/{session_id}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["ok"], true, "{detail}");
        assert_eq!(
            detail["session"]["last_turn_status"], expected_stop_reason,
            "{detail}"
        );
        assert_eq!(
            detail["session"]["model_rounds"], expected_rounds,
            "{detail}"
        );
        assert_eq!(
            detail["session"]["last_turn_model_rounds"], expected_rounds,
            "{detail}"
        );
        if expected_rounds > 100 {
            let stored_messages = detail["session"]["messages"].as_array().unwrap();
            assert!(
                stored_messages.len() <= 200,
                "stored message list stays trimmed at 200, got {}",
                stored_messages.len()
            );
            let visible_assistants = stored_messages
                .iter()
                .filter(|m| m["role"] == "assistant")
                .count();
            assert!(
                visible_assistants < expected_rounds as usize,
                "trimmed list should undercount assistants ({visible_assistants}) compared to true model_rounds ({expected_rounds})"
            );
        }
    }

    drop(daemon);
    server.abort();
}

#[tokio::test]
async fn prompt_timeout_reports_completed_rounds() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let upstream = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_request): Json<Value>| {
            let call = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                match call {
                    // Turn 1: finishes immediately in 1 round.
                    0 => text_round_sse("Turn 1 complete."),
                    // Turn 2, round 1: runs a fast tool call and checkpoints.
                    1 => tool_round_sse(call, "."),
                    // Turn 2, round 2: hangs past OCEAN_PROMPT_TIMEOUT_SECS.
                    _ => {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        text_round_sse("Late reply.")
                    }
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    std::fs::create_dir(root.join("config")).unwrap();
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
            .env("OCEAN_MODEL", "glm/glm-5.4")
            .env("OCEAN_YOLO", "1")
            .env("OCEAN_GLM_API_KEY", "fixture-key")
            .env("OCEAN_GLM_BASE_URL", &provider)
            .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
            .env("OCEAN_PROVIDER_ROUND_TIMEOUT_SECS", "30")
            .env("OCEAN_PROVIDER_STALL_SECS", "30")
            .env("OCEAN_PROMPT_TIMEOUT_SECS", "2")
            .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
            .current_dir(root)
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let base = format!("http://{address}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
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

    let first: Value = client
        .post(format!("{base}/v1/prompt"))
        .json(&json!({
            "prompt": "first turn",
            "cwd": root,
            "yolo": true,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["model_rounds"], 1, "{first}");
    let session_id = first["session_id"].as_str().unwrap().to_string();

    let timed_out_resp = client
        .post(format!("{base}/v1/prompt"))
        .json(&json!({
            "prompt": "second turn times out after checkpoint",
            "session_id": session_id,
            "cwd": root,
            "yolo": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        timed_out_resp.status(),
        reqwest::StatusCode::REQUEST_TIMEOUT
    );
    let timed_out: Value = timed_out_resp.json().await.unwrap();
    assert_eq!(timed_out["ok"], false, "{timed_out}");
    assert_eq!(timed_out["stop_reason"], "prompt_timeout", "{timed_out}");
    assert_eq!(timed_out["model_rounds"], 1, "{timed_out}");

    let detail: Value = client
        .get(format!("{base}/v1/sessions/{session_id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["ok"], true, "{detail}");
    assert_eq!(detail["session"]["last_turn_status"], "failed", "{detail}");
    assert_eq!(
        detail["session"]["last_turn_error"], "prompt exceeded its 2s deadline",
        "{detail}"
    );
    assert_eq!(detail["session"]["model_rounds"], 2, "{detail}");
    assert_eq!(detail["session"]["last_turn_model_rounds"], 1, "{detail}");

    drop(daemon);
    server.abort();
}

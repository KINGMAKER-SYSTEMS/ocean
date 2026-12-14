//! End-to-end cross-layer contract test for `/v1/agent/events` resume through
//! the Surface proxy (issue #1037).
//!
//! No mocked daemon and no mocked proxy:
//! - Starts the REAL `ocean-daemon` binary (`CARGO_BIN_EXE_ocean-daemon`) with
//!   a disposable state directory on an ephemeral loopback port.
//! - Mounts the REAL `ocean-surface-proxy` production router
//!   (`ocean_surface_proxy::build_contract_test_app`) on a real loopback TCP
//!   listener in front of that daemon.
//! - Uses only a local loopback Chat Completions stub as the LLM upstream so
//!   turns produce deterministic streamed deltas with zero external network or
//!   paid API calls.
//!
//! Checks the four contract invariants end to end:
//! 1. Disconnecting mid-stream and reconnecting through the proxy with
//!    `Last-Event-ID` replays missed frames with no missing or duplicated
//!    frames for that session.
//! 2. Interleaved events from another session never cross the scoped stream,
//!    live or replayed.
//! 3. Reconnecting with an unknown `Last-Event-ID` anchor yields the daemon's
//!    `event: error` `reset_required: true` (`anchor_unavailable`) gap frame
//!    verbatim ahead of the live tail.
//! 4. The product feed stays session-scoped and never uses `?all=1` (checked
//!    both over the wire through the proxy and against the Surface UI source).

use std::collections::HashSet;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::{Body, Bytes},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures::stream;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

const SESSION_TOKEN: &str = "contract-test-session";
const UNKNOWN_ANCHOR: &str = "ffffffff-0000-4000-8000-000000000000";

struct DaemonProcess(Child);

impl Drop for DaemonProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn sse_chunk(content: &str) -> Bytes {
    let payload = json!({
        "choices": [{ "delta": { "content": content } }]
    });
    Bytes::from(format!("data: {payload}\n\n"))
}

fn sse_finish() -> Bytes {
    Bytes::from_static(
        b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
    )
}

fn last_user_prompt(request: &Value) -> String {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|message| message["role"] == "user")
        .map(|message| message["content"].to_string())
        .unwrap_or_default()
}

fn sse_response(body: Body) -> Response {
    ([("Content-Type", "text/event-stream")], body).into_response()
}

async fn provider_handler(release_a_tail: Arc<Notify>, Json(request): Json<Value>) -> Response {
    let prompt = last_user_prompt(&request);
    if prompt.contains("session-a-turn-1") {
        let body = Body::from_stream(stream::unfold(
            (0u8, Some(release_a_tail)),
            |(step, gate)| async move {
                match step {
                    0 => Some((Ok::<Bytes, std::io::Error>(sse_chunk("alpha ")), (1, gate))),
                    1 => Some((Ok(sse_chunk("bravo ")), (2, gate))),
                    2 => {
                        if let Some(notify) = gate.as_ref() {
                            notify.notified().await;
                        }
                        Some((Ok(sse_chunk("charlie ")), (3, gate)))
                    }
                    3 => Some((Ok(sse_chunk("delta")), (4, gate))),
                    4 => Some((Ok(sse_finish()), (5, None))),
                    _ => None,
                }
            },
        ));
        sse_response(body)
    } else if prompt.contains("session-b-live") {
        let chunks = vec![
            Ok::<Bytes, std::io::Error>(sse_chunk("neighbor-live-one ")),
            Ok(sse_chunk("neighbor-live-two")),
            Ok(sse_finish()),
        ];
        sse_response(Body::from_stream(stream::iter(chunks)))
    } else if prompt.contains("session-b-gap") {
        let chunks = vec![
            Ok::<Bytes, std::io::Error>(sse_chunk("neighbor-gap-one ")),
            Ok(sse_chunk("neighbor-gap-two")),
            Ok(sse_finish()),
        ];
        sse_response(Body::from_stream(stream::iter(chunks)))
    } else if prompt.contains("session-a-after-reset") {
        let chunks = vec![
            Ok::<Bytes, std::io::Error>(sse_chunk("after-reset-live")),
            Ok(sse_finish()),
        ];
        sse_response(Body::from_stream(stream::iter(chunks)))
    } else {
        let chunks = vec![
            Ok::<Bytes, std::io::Error>(sse_chunk("unexpected-prompt")),
            Ok(sse_finish()),
        ];
        sse_response(Body::from_stream(stream::iter(chunks)))
    }
}

#[derive(Debug, Clone)]
struct SseFrame {
    id: String,
    event: String,
    data: String,
}

impl SseFrame {
    fn json(&self) -> Value {
        serde_json::from_str(&self.data)
            .unwrap_or_else(|err| panic!("SSE frame data is not JSON ({err}): {:?}", self.data))
    }
}

struct ProxySseStream {
    stream: TcpStream,
    raw: Vec<u8>,
    body: Vec<u8>,
}

impl ProxySseStream {
    async fn connect(
        proxy_addr: std::net::SocketAddr,
        target: &str,
        extra_headers: &[(&str, &str)],
    ) -> (Self, u16) {
        let mut request = format!(
            "GET {target} HTTP/1.1\r\nHost: {proxy_addr}\r\nAccept: text/event-stream\r\nCookie: ocean_session={SESSION_TOKEN}\r\n"
        );
        for (name, value) in extra_headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");

        let mut stream = TcpStream::connect(proxy_addr)
            .await
            .expect("connect to Surface proxy");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write SSE request");
        stream.flush().await.expect("flush SSE request");

        let mut reader = Self {
            stream,
            raw: Vec::new(),
            body: Vec::new(),
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            while !reader.raw.windows(4).any(|w| w == b"\r\n\r\n") {
                reader.pump().await;
            }
        })
        .await
        .expect("timed out waiting for Surface proxy SSE response head");

        let head_end = reader
            .raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("response head boundary");
        let head =
            String::from_utf8(reader.raw[..head_end].to_vec()).expect("response head is UTF-8");
        let status: u16 = head["HTTP/1.1 ".len()..]
            .split_whitespace()
            .next()
            .and_then(|code| code.parse().ok())
            .expect("HTTP status code");
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: text/event-stream"),
            "proxy must return text/event-stream; head was: {head}"
        );
        reader.refresh_body();
        (reader, status)
    }

    async fn pump(&mut self) {
        let mut buf = [0u8; 4096];
        let read = self.stream.read(&mut buf).await.expect("read proxy SSE");
        assert!(read > 0, "proxy closed SSE stream unexpectedly");
        self.raw.extend_from_slice(&buf[..read]);
        self.refresh_body();
    }

    /// Non-blocking drain for up to `duration` to verify no unexpected frames
    /// arrive on an idle/unscoped stream.
    async fn drain_for(&mut self, duration: Duration) {
        let deadline = tokio::time::Instant::now() + duration;
        let mut buf = [0u8; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, self.stream.read(&mut buf)).await {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(read)) => {
                    self.raw.extend_from_slice(&buf[..read]);
                    self.refresh_body();
                }
                Ok(Err(err)) => panic!("error draining SSE stream: {err}"),
            }
        }
    }

    fn refresh_body(&mut self) {
        self.body = dechunk(&self.raw);
    }

    fn complete_frames(&self) -> Vec<SseFrame> {
        parse_complete_sse_frames(&self.body)
    }

    async fn wait_for_frames(
        &mut self,
        what: &str,
        predicate: impl Fn(&[SseFrame]) -> bool,
    ) -> Vec<SseFrame> {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let frames = self.complete_frames();
                if predicate(&frames) {
                    return frames;
                }
                self.pump().await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timed out waiting for {what}; body so far: {:?}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

fn dechunk(raw: &[u8]) -> Vec<u8> {
    let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Vec::new();
    };
    let mut rest = &raw[head_end + 4..];
    let mut body = Vec::new();
    while let Some(line_end) = rest.windows(2).position(|w| w == b"\r\n") {
        let Ok(size_line) = std::str::from_utf8(&rest[..line_end]) else {
            break;
        };
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        rest = &rest[line_end + 2..];
        if rest.len() < size + 2 {
            break;
        }
        body.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
        if size == 0 {
            break;
        }
    }
    body
}

/// Parse all complete (blank-line terminated) SSE data frames from `body`,
/// ignoring keepalive comments and any trailing unterminated bytes still in
/// flight across TCP chunks.
fn parse_complete_sse_frames(body: &[u8]) -> Vec<SseFrame> {
    let text = String::from_utf8_lossy(body).replace("\r\n", "\n");
    let mut rest = text.as_str();
    let mut frames = Vec::new();
    while let Some(end) = rest.find("\n\n") {
        let record = &rest[..end];
        rest = &rest[end + 2..];
        let mut id = String::new();
        let mut event = String::new();
        let mut data_lines = Vec::new();
        for line in record.lines() {
            if line.starts_with(':') {
                continue;
            }
            if let Some(value) = line.strip_prefix("id:") {
                id = value.strip_prefix(' ').unwrap_or(value).to_string();
            } else if let Some(value) = line.strip_prefix("event:") {
                event = value.strip_prefix(' ').unwrap_or(value).to_string();
            } else if let Some(value) = line.strip_prefix("data:") {
                data_lines.push(value.strip_prefix(' ').unwrap_or(value));
            }
        }
        if !data_lines.is_empty() {
            frames.push(SseFrame {
                id,
                event,
                data: data_lines.join("\n"),
            });
        }
    }
    frames
}

fn concat_text_deltas(frames: &[SseFrame]) -> String {
    frames
        .iter()
        .filter(|frame| frame.event == "assistant_text_delta")
        .filter_map(|frame| {
            frame
                .json()
                .get("delta")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

fn assert_all_frames_belong_to_session(frames: &[SseFrame], expected_session: &str, phase: &str) {
    for frame in frames {
        let payload = frame.json();
        let session_id = payload["session_id"].as_str();
        assert_eq!(
            session_id,
            Some(expected_session),
            "{phase}: frame {:?} leaked another session's payload: {payload}",
            frame.event
        );
        assert!(
            !frame.data.contains("neighbor-live") && !frame.data.contains("neighbor-gap"),
            "{phase}: neighbor session text crossed the scoped proxy stream: {payload}"
        );
    }
}

async fn create_session_via_proxy(
    client: &reqwest::Client,
    proxy_base: &str,
    workspace_root: &Path,
) -> String {
    let body: Value = client
        .post(format!("{proxy_base}/v1/agent/sessions"))
        .header("Cookie", format!("ocean_session={SESSION_TOKEN}"))
        .json(&json!({
            "workspace_root": workspace_root,
            "client_type": "surface-web"
        }))
        .send()
        .await
        .expect("POST /v1/agent/sessions through proxy")
        .error_for_status()
        .expect("session creation status")
        .json()
        .await
        .expect("session creation JSON");
    body["session_id"]
        .as_str()
        .expect("session_id in response")
        .to_string()
}

async fn post_turn_via_proxy(
    client: &reqwest::Client,
    proxy_base: &str,
    session_id: &str,
    prompt: &str,
    cwd: &Path,
) -> String {
    let ack: Value = client
        .post(format!("{proxy_base}/v1/agent/turns"))
        .header("Cookie", format!("ocean_session={SESSION_TOKEN}"))
        .json(&json!({
            "session_id": session_id,
            "prompt": prompt,
            "cwd": cwd,
            "client_type": "surface-web"
        }))
        .send()
        .await
        .expect("POST /v1/agent/turns through proxy")
        .error_for_status()
        .expect("turn submission status")
        .json()
        .await
        .expect("turn ACK JSON");
    assert_eq!(ack["ok"], true, "turn ACK failed: {ack}");
    assert_eq!(ack["session_id"], session_id, "turn bound to wrong session");
    ack["turn_id"].as_str().expect("turn_id in ACK").to_string()
}

async fn wait_for_turn_completed(client: &reqwest::Client, daemon_base: &str, turn_id: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let body: Value = client
                .get(format!("{daemon_base}/v1/requests"))
                .send()
                .await
                .expect("GET /v1/requests")
                .error_for_status()
                .expect("requests status")
                .json()
                .await
                .expect("requests JSON");
            if let Some(req) = body["requests"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| r["request_id"] == turn_id)
            {
                let state = req["state"].as_str().unwrap_or_default();
                if state == "completed" {
                    return;
                }
                assert_ne!(
                    state, "errored",
                    "turn {turn_id} errored unexpectedly: {req}"
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for turn {turn_id} to complete"));
}

/// Strip comments and the trailing `#[cfg(test)]` module from Rust source so
/// product-code checks never trip on comments or test fixtures.
fn production_code_only(source: &str) -> String {
    let before_tests = source.split("\n#[cfg(test)]").next().unwrap_or(source);
    before_tests
        .lines()
        .map(|line| {
            // Strip `//` line comments while keeping string literals like `http://`.
            if let Some(trimmed) = line.trim_start().strip_prefix("//") {
                let _ = trimmed;
                ""
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_surface_product_feed_never_uses_all_firehose() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ui_src = manifest_dir.join("../../../../apps/ocean-surface/crates/ocean-surface-ui/src");
    let daemon_rs = std::fs::read_to_string(ui_src.join("daemon.rs"))
        .expect("read ocean-surface-ui/src/daemon.rs");
    let prod_daemon_rs = production_code_only(&daemon_rs);
    assert!(
        prod_daemon_rs.contains("/v1/agent/events?session_id="),
        "Surface product feed must scope /v1/agent/events with ?session_id="
    );

    let mut stack = vec![ui_src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read ocean-surface-ui/src") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                let content = std::fs::read_to_string(&path).expect("read UI source file");
                let prod = production_code_only(&content);
                for line in prod.lines() {
                    if line.contains("/v1/agent/events") {
                        assert!(
                            !line.contains("all=1") && !line.contains("all=true"),
                            "Surface product feed must never use ?all=1 ({}): {line}",
                            path.display()
                        );
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn real_daemon_behind_real_surface_proxy_resumes_scoped_events_end_to_end() {
    assert_surface_product_feed_never_uses_all_firehose();

    // 1. Start controllable loopback LLM provider so real turns stream
    // deterministic deltas without touching external networks or paid APIs.
    let release_a_tail = Arc::new(Notify::new());
    let provider_app = Router::new().route(
        "/v1/chat/completions",
        post({
            let gate = release_a_tail.clone();
            move |body| provider_handler(gate.clone(), body)
        }),
    );
    let provider_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback provider");
    let provider_url = format!("http://{}/v1", provider_listener.local_addr().unwrap());
    let provider_task = tokio::spawn(async move {
        let _ = axum::serve(provider_listener, provider_app).await;
    });

    // 2. Start the REAL `ocean-daemon` binary with a disposable state dir and
    // ephemeral loopback port.
    let fixture = tempfile::tempdir().expect("daemon fixture tempdir");
    let root = fixture.path();
    std::fs::create_dir(root.join("config")).expect("create config dir");
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve daemon port");
    let daemon_addr = reservation.local_addr().unwrap();
    drop(reservation);

    let member = format!("contract-{}", uuid::Uuid::new_v4());
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"));
    command.env_clear();
    for key in ["PATH", "SYSTEMROOT", "TMPDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut daemon = DaemonProcess(
        command
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env("XDG_CONFIG_HOME", root.join("xdg"))
            .env("OCEAN_CONFIG_DIR", root.join("config"))
            .env("OCEAN_AUTH_FILE", root.join("auth.json"))
            .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("OCEAN_MEMBER_ID", &member)
            .env("OCEAN_BIND", daemon_addr.to_string())
            .env("OCEAN_UNSUPERVISED", "1")
            .env("OCEAN_LONGHOUSE_MODE", "disabled")
            .env("OCEAN_MODEL", "glm/glm-5.4")
            .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
            .env("OCEAN_YOLO", "1")
            .env("OCEAN_GLM_API_KEY", "fixture-key")
            .env("OCEAN_GLM_BASE_URL", &provider_url)
            .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn real ocean-daemon"),
    );

    let daemon_base = format!("http://{daemon_addr}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("HTTP client");

    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            assert!(
                daemon.0.try_wait().unwrap().is_none(),
                "real ocean-daemon exited prematurely"
            );
            if let Ok(resp) = client
                .get(format!("{daemon_base}/v1/identity"))
                .send()
                .await
            {
                if resp.status().is_success() {
                    let identity: Value = resp.json().await.expect("identity JSON");
                    assert_eq!(
                        identity["member_id"], member,
                        "connected to wrong daemon instead of disposable fixture"
                    );
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("timed out waiting for real ocean-daemon startup");

    // 3. Mount the REAL Surface proxy router in front of the real daemon.
    let dist = tempfile::tempdir().expect("proxy dist tempdir");
    let proxy_app =
        ocean_surface_proxy::build_contract_test_app(&daemon_base, SESSION_TOKEN, dist.path());
    let proxy_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind real Surface proxy");
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_base = format!("http://{proxy_addr}");
    let proxy_task = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy_app).await;
    });

    // 4. Create two real sessions through the proxy.
    let session_a = create_session_via_proxy(&client, &proxy_base, root).await;
    let session_b = create_session_via_proxy(&client, &proxy_base, root).await;
    assert_ne!(session_a, session_b);
    let session_a_target = format!("/v1/agent/events?session_id={session_a}");
    assert!(
        !session_a_target.contains("all=1"),
        "product feed target must never use ?all=1"
    );

    // Open an unscoped stream (no ?session_id=, no ?all=1) through the proxy to
    // prove neither the proxy nor the daemon silently turns on the firehose.
    let (mut unscoped_stream, unscoped_status) =
        ProxySseStream::connect(proxy_addr, "/v1/agent/events", &[]).await;
    assert_eq!(unscoped_status, 200);

    // Open the product session-scoped SSE stream for session A through the proxy.
    let (mut live_stream, live_status) =
        ProxySseStream::connect(proxy_addr, &session_a_target, &[]).await;
    assert_eq!(live_status, 200);

    // 5. Run a live neighbor turn (session B) alongside session A's turn 1,
    // which pauses after emitting "alpha " and "bravo ".
    let turn_b_live =
        post_turn_via_proxy(&client, &proxy_base, &session_b, "session-b-live", root).await;
    let turn_a_1 =
        post_turn_via_proxy(&client, &proxy_base, &session_a, "session-a-turn-1", root).await;

    wait_for_turn_completed(&client, &daemon_base, &turn_b_live).await;
    live_stream
        .wait_for_frames("session A pre-disconnect deltas", |frames| {
            concat_text_deltas(frames) == "alpha bravo "
        })
        .await;
    live_stream.drain_for(Duration::from_millis(100)).await;
    let live_frames = live_stream.complete_frames();
    assert!(
        !live_frames.is_empty(),
        "session A must receive live frames before disconnect"
    );
    assert_all_frames_belong_to_session(&live_frames, &session_a, "live stream");

    let mut seen_ids = HashSet::new();
    for frame in &live_frames {
        assert!(
            uuid::Uuid::parse_str(&frame.id).is_ok(),
            "every live daemon frame must carry a UUID id: {:?}",
            frame.id
        );
        assert!(
            seen_ids.insert(frame.id.clone()),
            "duplicate frame id on live stream: {}",
            frame.id
        );
    }
    let anchor = live_frames
        .last()
        .expect("at least one live frame")
        .id
        .clone();

    // 6. Disconnect mid-stream before the second half of session A's turn arrives.
    drop(live_stream);

    // While disconnected, interleave a second neighbor turn (session B) into the
    // daemon's replay ring, then release session A's remaining deltas + TurnFinished.
    let turn_b_gap =
        post_turn_via_proxy(&client, &proxy_base, &session_b, "session-b-gap", root).await;
    wait_for_turn_completed(&client, &daemon_base, &turn_b_gap).await;

    release_a_tail.notify_one();
    wait_for_turn_completed(&client, &daemon_base, &turn_a_1).await;

    // 7. Reconnect through the real Surface proxy with Last-Event-ID = anchor.
    let (mut resumed_stream, resumed_status) = ProxySseStream::connect(
        proxy_addr,
        &session_a_target,
        &[("Last-Event-ID", anchor.as_str())],
    )
    .await;
    assert_eq!(resumed_status, 200);

    let resumed_frames = resumed_stream
        .wait_for_frames("session A replayed turn_finished", |frames| {
            frames.iter().any(|frame| frame.event == "turn_finished")
        })
        .await;
    assert_all_frames_belong_to_session(&resumed_frames, &session_a, "resumed stream");

    // Check 1: no missing or duplicated frames across the disconnect/resume seam.
    let mut resumed_ids = HashSet::new();
    for frame in &resumed_frames {
        assert!(
            uuid::Uuid::parse_str(&frame.id).is_ok(),
            "every replayed frame must carry a UUID id: {:?}",
            frame.id
        );
        assert!(
            !seen_ids.contains(&frame.id),
            "replayed frame duplicated an already-delivered id (including anchor): {}",
            frame.id
        );
        assert!(
            resumed_ids.insert(frame.id.clone()),
            "duplicate frame id inside resumed stream: {}",
            frame.id
        );
    }
    let live_text = concat_text_deltas(&live_frames);
    let resumed_text = concat_text_deltas(&resumed_frames);
    assert_eq!(
        format!("{live_text}{resumed_text}"),
        "alpha bravo charlie delta",
        "live + resumed deltas must reconstruct the full turn without gaps or duplicates"
    );
    assert_eq!(
        resumed_frames
            .iter()
            .filter(|frame| frame.event == "turn_finished")
            .count(),
        1,
        "turn_finished must be delivered exactly once on resume"
    );
    drop(resumed_stream);

    // Check 2 (corroboration): prove session B genuinely persisted both neighbor
    // turns on the real daemon while remaining completely invisible to session A.
    let session_b_detail: Value = client
        .get(format!("{proxy_base}/v1/sessions/{session_b}"))
        .header("Cookie", format!("ocean_session={SESSION_TOKEN}"))
        .send()
        .await
        .expect("GET session B detail through proxy")
        .error_for_status()
        .expect("session B detail status")
        .json()
        .await
        .expect("session B detail JSON");
    let session_b_text = session_b_detail.to_string();
    assert!(
        session_b_text.contains("neighbor-live-one neighbor-live-two")
            && session_b_text.contains("neighbor-gap-one neighbor-gap-two"),
        "session B turns must exist on the real daemon: {session_b_detail}"
    );

    // Check 3: unknown Last-Event-ID anchor yields the real daemon's
    // `reset_required: true` gap frame verbatim through the proxy ahead of live events.
    let (mut gap_stream, gap_status) = ProxySseStream::connect(
        proxy_addr,
        &session_a_target,
        &[("Last-Event-ID", UNKNOWN_ANCHOR)],
    )
    .await;
    assert_eq!(
        gap_status, 200,
        "reset_required gap frame rides inside 200 text/event-stream"
    );

    let gap_frames = gap_stream
        .wait_for_frames("reset_required gap frame", |frames| {
            frames.iter().any(|frame| frame.event == "error")
        })
        .await;
    let gap = &gap_frames[0];
    assert_eq!(
        gap.id, "",
        "reset gap frame must carry no id so clients never store it as a cursor"
    );
    assert_eq!(gap.event, "error");
    let gap_json = gap.json();
    assert_eq!(gap_json["code"], "anchor_unavailable", "{gap_json}");
    assert_eq!(gap_json["requested_event_id"], UNKNOWN_ANCHOR, "{gap_json}");
    assert_eq!(gap_json["reset_required"], true, "{gap_json}");
    assert!(
        gap_json["oldest_available_event_id"]
            .as_str()
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
        "real daemon must report oldest retained scoped event id: {gap_json}"
    );
    assert!(
        gap_json["newest_available_event_id"]
            .as_str()
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
        "real daemon must report newest retained scoped event id: {gap_json}"
    );

    // Live delivery follows the gap frame without replaying unanchored history.
    let turn_a_2 = post_turn_via_proxy(
        &client,
        &proxy_base,
        &session_a,
        "session-a-after-reset",
        root,
    )
    .await;
    wait_for_turn_completed(&client, &daemon_base, &turn_a_2).await;
    let post_gap_frames = gap_stream
        .wait_for_frames("live frames after reset_required gap", |frames| {
            frames.iter().any(|frame| frame.event == "turn_finished")
        })
        .await;
    let live_after_gap = &post_gap_frames[1..];
    assert_all_frames_belong_to_session(live_after_gap, &session_a, "post-gap live stream");
    assert_eq!(
        concat_text_deltas(live_after_gap),
        "after-reset-live",
        "only live events follow an anchor_unavailable gap frame"
    );
    drop(gap_stream);

    // Check 4 (wire proof): the unscoped proxy stream (without ?all=1) never
    // received any session-bearing frame across all four turns.
    unscoped_stream.drain_for(Duration::from_millis(200)).await;
    let unscoped_frames = unscoped_stream.complete_frames();
    assert!(
        unscoped_frames.is_empty(),
        "unscoped /v1/agent/events without ?all=1 must receive no session frames, got: {unscoped_frames:?}"
    );
    drop(unscoped_stream);

    proxy_task.abort();
    provider_task.abort();
    drop(daemon);
}

//! Cross-layer proof for `GET /v1/agent/events` resume through the proxy
//! (MP15). The fixture drives the REAL `build_app` router (session gate,
//! trace layer, `proxy_events`, `sse_stream_response`) with the production
//! `AppState` clients, over a real TCP socket, against a disposable daemon
//! that speaks the daemon's published `/v1/agent/events` wire contract:
//!
//! - `id:` / `event:` / `data:` frames plus `: ping` keepalive comments;
//! - `Last-Event-ID` replays strictly AFTER the anchor, scoped by
//!   `?session_id=` (OCEAN-129), wire-identical to live frames;
//! - an unavailable anchor is never a silent live-only attach: the daemon
//!   opens with `event: error` carrying `reset_required:true`
//!   (`AgentReplayGap`, code `anchor_unavailable`) and then tails live.
//!
//! What each test pins, mapped to the MP15 acceptance:
//!
//! - `scoped_resume_replays_exactly_the_missed_frames`: no missing and no
//!   duplicated scoped frames across a disconnect -> `Last-Event-ID` resume.
//!   The neighbor session's interleaved frames never cross the proxy, live or
//!   replayed.
//! - `split_utf8_delta_survives_the_proxy_byte_stream`: a multi-byte delta whose
//!   UTF-8 sequence straddles two TCP writes arrives intact, ahead of an
//!   unfinished body. The proxy is a `bytes_stream()` passthrough and never
//!   decodes per chunk (#305 is the TUI's own reader, a different hop; this
//!   proves the proxy is not a second offender behind it).
//! - `frame_torn_after_its_delta_is_read_only_once_complete`: a frame whose
//!   delta lands in one downstream chunk while its last fields arrive later is
//!   read whole. HTTP chunk boundaries need not coincide with SSE frame
//!   boundaries, so the fixture waits for a record's terminator before
//!   decoding it: a torn prefix is never a false failure (dropped JSON) nor a
//!   false pass (an id whose frame never finished).
//! - `unknown_anchor_propagates_the_reset_required_gap_frame`: the typed
//!   `reset_required:true` frame reaches the browser verbatim, ahead of the
//!   live tail, inside the 200 `text/event-stream` response Surface's
//!   `agent_events_reset` distinguishes from a transport error.
//! - `frames_flush_before_the_body_completes_and_disconnect_releases_the_upstream`:
//!   streaming backpressure and bounded cleanup — a frame is delivered while
//!   the upstream response is still unfinished (never whole-body-buffered),
//!   and when the browser goes away the proxy's upstream connection closes
//!   within a bounded wait, so a dropped client cannot pin a daemon SSE tail.
//! - `browser_auth_is_never_forwarded_to_the_daemon`: the session cookie and a
//!   forged `Authorization` never reach the daemon; only `Last-Event-ID` and
//!   the scoped query are relayed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

use super::*;

/// The daemon's `KeepAlive` comment. The fixture pings every 100ms so the
/// disconnect test does not wait on the production 3s keepalive.
const PING: &str = ": ping\n\n";
const MINE: &str = "00000000-0000-4000-8000-000000000001";
const THEIRS: &str = "00000000-0000-4000-8000-000000000002";

const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nX-Accel-Buffering: no\r\nTransfer-Encoding: chunked\r\n\r\n";

/// A delta with two-, three- and four-byte UTF-8 sequences.
const SPLIT_DELTA: &str = "caf\u{e9} \u{2014} \u{4f60}\u{597d}";

fn cookie() -> (&'static str, &'static str) {
    ("Cookie", "ocean_session=test-session")
}

fn scoped_target() -> &'static str {
    "/v1/agent/events?session_id=00000000-0000-4000-8000-000000000001"
}

/// One daemon-side SSE event. `id` is the low word of the envelope UUID.
#[derive(Clone)]
struct DaemonFrame {
    id: u32,
    session: &'static str,
    delta: &'static str,
    /// Byte offset in [`DaemonFrame::wire`] where the daemon's writer flushes
    /// mid-frame, and what it does before writing the rest, so the proxy
    /// receives the frame in two TCP writes — and, when the tail is held, in
    /// two reads separated by a hold the test controls.
    split: Option<(usize, TailRelease)>,
}

/// What the daemon's writer does between flushing a frame's torn prefix and
/// writing its tail.
#[derive(Clone)]
enum TailRelease {
    /// Write the tail at once: the split is only a write boundary.
    Immediate,
    /// Hold the tail until the test signals `release`. Unlike a timed pause,
    /// the hold is one signal seen from both sides — while the gate is closed
    /// the tail is provably unwritten — so a test proves the prefix was
    /// delivered on its own by observing it, never by timing a pause against
    /// a browser-side clock that only started once the head had arrived.
    Held(Arc<Notify>),
}

fn frame(id: u32, session: &'static str, delta: &'static str) -> DaemonFrame {
    DaemonFrame {
        id,
        session,
        delta,
        split: None,
    }
}

/// Where [`DaemonFrame::write`] tears `wire`: one byte INTO the three-byte em
/// dash, so the flushed prefix is not valid UTF-8 on its own — the exact
/// shape a per-chunk decoder corrupts.
fn torn_at(wire: &str) -> usize {
    wire.find('\u{2014}').expect("em dash") + 1
}

impl DaemonFrame {
    fn wire_id(&self) -> String {
        format!("{:08x}-0000-4000-8000-000000000000", self.id)
    }

    /// The exact bytes the daemon's `agent_events` handler emits for an
    /// `AssistantTextDelta` envelope (serde tag `type`, snake_case names).
    fn wire(&self) -> String {
        let data = serde_json::json!({
            "type": "assistant_text_delta",
            "session_id": self.session,
            "turn_id": "00000000-0000-4000-8000-0000000000aa",
            "delta": self.delta,
        });
        format!(
            "id: {}\nevent: assistant_text_delta\ndata: {data}\n\n",
            self.wire_id()
        )
    }

    /// Write the frame the way the daemon's SSE encoder would, optionally
    /// flushing mid-frame at `split` and holding the rest back per `tail`.
    /// Each piece is its own chunk and is flushed, so the split is a real TCP
    /// write boundary for the proxy.
    async fn write(&self, socket: &mut TcpStream) -> std::io::Result<()> {
        let wire = self.wire();
        let Some((at, tail)) = &self.split else {
            return write_chunk(socket, wire.as_bytes()).await;
        };
        write_chunk(socket, &wire.as_bytes()[..*at]).await?;
        if let TailRelease::Held(release) = tail {
            release.notified().await;
        }
        write_chunk(socket, &wire.as_bytes()[*at..]).await
    }
}

/// The reset gap frame for an anchor the daemon cannot serve.
fn gap_frame(anchor: &str) -> String {
    let data = serde_json::json!({
        "code": "anchor_unavailable",
        "requested_event_id": anchor,
        "oldest_available_event_id": null,
        "newest_available_event_id": null,
        "reset_required": true,
    });
    format!("event: error\ndata: {data}\n\n")
}

/// Everything the disposable daemon has emitted, mirroring its bounded replay
/// ring for a test's short lifetime.
struct DaemonLedger {
    frames: Vec<DaemonFrame>,
}

impl DaemonLedger {
    /// `subscribe_with_replay_checked`: the anchor must name an envelope that
    /// is retained AND in the requested session's scope. A known anchor replays
    /// strictly after it; an unknown one opens with the typed reset gap frame.
    fn opening(&self, anchor: Option<&str>, session: &str) -> String {
        let Some(anchor) = anchor else {
            return String::new();
        };
        match self
            .frames
            .iter()
            .position(|frame| frame.session == session && frame.wire_id() == anchor)
        {
            Some(pos) => self.frames[pos + 1..]
                .iter()
                .filter(|frame| frame.session == session)
                .map(DaemonFrame::wire)
                .collect(),
            None => gap_frame(anchor),
        }
    }
}

/// What the daemon saw on one request head.
#[derive(Debug, Clone)]
struct DaemonRequest {
    target: String,
    last_event_id: Option<String>,
    cookie: bool,
    authorization: Option<String>,
}

#[derive(Default)]
struct DaemonSeen {
    requests: Mutex<Vec<DaemonRequest>>,
    /// Set once a daemon connection observed its peer close.
    upstream_closed: AtomicBool,
    /// Whether the proxy asked for the agent-events route WITH a session
    /// scope. Recorded instead of asserted: this runs in a detached task
    /// where a panic would never reach the test.
    route_ok: AtomicBool,
}

async fn read_request(socket: &mut TcpStream, seen: &DaemonSeen) -> DaemonRequest {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let read = socket.read(&mut byte).await.expect("request byte");
        assert!(read == 1, "client closed mid-request-head");
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).expect("request head is UTF-8");
    let mut lines = head.split("\r\n");
    let target = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or_default()
        .to_string();
    let mut request = DaemonRequest {
        target,
        last_event_id: None,
        cookie: false,
        authorization: None,
    };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        // Header names are case-insensitive; reqwest sends `last-event-id`.
        match name.to_ascii_lowercase().as_str() {
            "last-event-id" => request.last_event_id = Some(value.to_string()),
            "cookie" => request.cookie = true,
            "authorization" => request.authorization = Some(value.to_string()),
            _ => {}
        }
    }
    seen.requests.lock().expect("seen").push(request.clone());
    request
}

/// Write `bytes` as ONE chunked-encoding chunk, then flush.
async fn write_chunk(socket: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    socket
        .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
        .await?;
    socket.write_all(bytes).await?;
    socket.write_all(b"\r\n").await?;
    socket.flush().await
}

/// Serve one proxied connection the way `agent_events` does: the opening batch
/// (replay, or the reset gap frame), then the live tail and keepalives. The
/// task ends as soon as the client goes away.
async fn serve_agent_events(
    mut socket: TcpStream,
    ledger: Arc<Mutex<DaemonLedger>>,
    live: tokio::sync::broadcast::Sender<DaemonFrame>,
    seen: Arc<DaemonSeen>,
) {
    let request = read_request(&mut socket, &seen).await;
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((&request.target, ""));
    let session = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("session_id="));
    seen.route_ok.store(
        path == "/v1/agent/events" && session.is_some(),
        Ordering::SeqCst,
    );
    let last_event_id = request.last_event_id;

    if socket.write_all(SSE_HEAD.as_bytes()).await.is_err() {
        return;
    }
    let Some(session) = session else {
        return;
    };
    let opening = {
        let ledger = ledger.lock().expect("ledger");
        ledger.opening(last_event_id.as_deref(), session)
    };
    if !opening.is_empty() && write_chunk(&mut socket, opening.as_bytes()).await.is_err() {
        seen.upstream_closed.store(true, Ordering::SeqCst);
        return;
    }
    let mut rx = live.subscribe();
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            frame = rx.recv() => {
                let Ok(frame) = frame else { return };
                if frame.session != session {
                    continue;
                }
                if frame.write(&mut socket).await.is_err() {
                    seen.upstream_closed.store(true, Ordering::SeqCst);
                    return;
                }
            }
            _ = ticker.tick() => {
                // A failed keepalive write IS the client disconnect.
                if write_chunk(&mut socket, PING.as_bytes()).await.is_err() {
                    seen.upstream_closed.store(true, Ordering::SeqCst);
                    return;
                }
            }
        }
    }
}

/// A disposable daemon on an ephemeral loopback port.
struct Daemon {
    url: String,
    seen: Arc<DaemonSeen>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn spawn_daemon(
    ledger: Arc<Mutex<DaemonLedger>>,
    live: tokio::sync::broadcast::Sender<DaemonFrame>,
) -> Daemon {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(DaemonSeen::default());
    let task = tokio::spawn({
        let seen = seen.clone();
        async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(serve_agent_events(
                    socket,
                    ledger.clone(),
                    live.clone(),
                    seen.clone(),
                ));
            }
        }
    });
    Daemon {
        url: format!("http://{addr}"),
        seen,
        task,
    }
}

/// A disposable daemon whose ONLY answer is one frame, torn inside a
/// multi-byte character, and then a stall: the chunked body never finishes
/// until the peer goes away. Split UTF-8, streaming backpressure and
/// disconnect cleanup are three properties of this one lane.
async fn spawn_split_then_stall_daemon() -> Daemon {
    spawn_one_torn_frame_then_stall_daemon(TailRelease::Immediate).await
}

/// The same one-frame lane, with the frame's tail held back after the split
/// is flushed for as long as `tail` says. With the tail held, the proxy sees
/// the torn prefix on its own, so the delta's end reaches the browser BEFORE
/// the rest of its frame does, and stays there until the test releases it.
async fn spawn_one_torn_frame_then_stall_daemon(tail: TailRelease) -> Daemon {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(DaemonSeen::default());
    let task = tokio::spawn({
        let seen = seen.clone();
        async move {
            let (mut socket, _) = listener.accept().await.expect("one connection");
            let _ = read_request(&mut socket, &seen).await;
            if socket.write_all(SSE_HEAD.as_bytes()).await.is_err() {
                return;
            }
            let mut first = frame(1, MINE, SPLIT_DELTA);
            first.split = Some((torn_at(&first.wire()), tail));
            if first.write(&mut socket).await.is_err() {
                return;
            }
            // Never finish the chunked body. The proxy closing its side ends
            // this read, which is the signal the disconnect test waits on.
            let mut byte = [0u8; 1];
            loop {
                match socket.read(&mut byte).await {
                    Ok(0) | Err(_) => {
                        seen.upstream_closed.store(true, Ordering::SeqCst);
                        return;
                    }
                    Ok(_) => {}
                }
            }
        }
    });
    Daemon {
        url: format!("http://{addr}"),
        seen,
        task,
    }
}

/// A browser-side reader over one proxied SSE connection. The REAL proxy app
/// is served over a real socket so a browser disconnect travels the whole
/// hyper stack.
struct Browser {
    stream: TcpStream,
    /// Everything read from the proxy, response head and chunk framing intact.
    raw: Vec<u8>,
    /// The de-chunked event-stream bytes. A chunk that has only partly
    /// arrived contributes nothing until it completes.
    body: Vec<u8>,
    _server: tokio::task::JoinHandle<()>,
    _dist: tempfile::TempDir,
}

impl Browser {
    async fn connect(daemon_url: &str, target: &str, headers: &[(&str, &str)]) -> (Self, u16) {
        let mut state = auth_test_state();
        Arc::get_mut(&mut state)
            .expect("sole state owner")
            .daemon_url = daemon_url.to_string();
        let dist = tempfile::tempdir().expect("dist tempdir");
        let app = build_app(state, dist.path());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut request =
            format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n");
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        let mut stream = TcpStream::connect(addr).await.expect("connect proxy");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write request");
        stream.flush().await.expect("flush request");

        let mut browser = Browser {
            stream,
            raw: Vec::new(),
            body: Vec::new(),
            _server: server,
            _dist: dist,
        };
        // The response head alone decides the status and content type. The
        // head may share a read with the first event-stream chunk, so the
        // delimiter is looked for anywhere in the buffer.
        tokio::time::timeout(Duration::from_secs(10), async {
            while !browser.raw.windows(4).any(|w| w == b"\r\n\r\n") {
                browser.pump().await;
            }
        })
        .await
        .expect("the proxy did not answer with a response head");
        // The head may share a read with a torn first chunk, so only the head
        // bytes are decoded here.
        let head_end = browser
            .raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("head end");
        let head =
            String::from_utf8(browser.raw[..head_end].to_vec()).expect("proxy head is UTF-8");
        let status: u16 = head["HTTP/1.1 ".len()..]
            .split_whitespace()
            .next()
            .and_then(|status| status.parse().ok())
            .expect("status code");
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: text/event-stream"),
            "the proxy stamps the SSE content type: {head}"
        );
        browser.refresh_body();
        (browser, status)
    }

    async fn pump(&mut self) {
        let mut chunk = [0u8; 4096];
        let read = self.stream.read(&mut chunk).await.expect("proxy read");
        assert!(read > 0, "the proxy closed the stream early");
        self.raw.extend_from_slice(&chunk[..read]);
        self.refresh_body();
    }

    fn refresh_body(&mut self) {
        self.body = dechunk(&self.raw);
    }

    /// Read until `ready` holds for the de-chunked stream. `waiting_for`
    /// names what was expected if the proxy never delivers it.
    async fn wait_until(&mut self, waiting_for: &str, ready: impl Fn(&[u8]) -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !ready(&self.body) {
                self.pump().await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timed out waiting for {waiting_for}; stream: {:?}",
                String::from_utf8_lossy(&self.body)
            )
        });
    }

    /// Read until the complete SSE record starting with `opening` — up to and
    /// including its blank-line terminator — is in the de-chunked stream, and
    /// return that record's bytes.
    ///
    /// A marker INSIDE a record (the end of a delta, a JSON field) is not a
    /// delivery boundary: HTTP chunk boundaries need not line up with SSE
    /// frame boundaries, so the bytes after the marker may still be in flight.
    /// Waiting for the terminator is what lets the caller decode whole frames
    /// — neither a torn record silently dropped by the decoder, nor an id
    /// counted as delivered before its frame finished.
    async fn read_frame(&mut self, opening: &str) -> &[u8] {
        let opening = opening.as_bytes();
        self.wait_until("a complete record starting with the frame id", |body| {
            complete_frame(body, opening).is_some()
        })
        .await;
        complete_frame(&self.body, opening).expect("just checked")
    }

    /// Read until `needle` — raw event-stream bytes, NOT a record boundary —
    /// has arrived in the de-chunked stream, and return everything read so
    /// far. The bytes after `needle` may still be in flight; only the caller
    /// knows whether that is expected. This is how a test observes a torn
    /// prefix delivered on its own while the rest of its frame is provably
    /// held back, instead of inferring it from a clock.
    async fn read_until(&mut self, needle: &[u8]) -> &[u8] {
        self.wait_until("the expected event-stream bytes", |body| {
            body.windows(needle.len()).any(|w| w == needle)
        })
        .await;
        &self.body
    }
}

/// The first SSE record in `body` that starts with `opening` and has arrived
/// in full, through its `\n\n` terminator. A record still arriving (no
/// terminator yet) yields nothing.
fn complete_frame<'a>(body: &'a [u8], opening: &[u8]) -> Option<&'a [u8]> {
    let start = body.windows(opening.len()).position(|w| w == opening)?;
    let record = &body[start..];
    let end = record.windows(2).position(|w| w == b"\n\n")?;
    Some(&record[..end + 2])
}

/// Decode the COMPLETE SSE frames in a de-chunked event stream. The stream is
/// split on blank lines, so a frame still arriving (no terminator yet) is
/// never decoded; keepalive comments carry no data and yield nothing.
///
/// Callers wait for a record's terminator first ([`Browser::read_frame`]), so
/// a record with data but no terminator is a torn delivery and panics rather
/// than being dropped silently — a decoder that skipped it would turn a real
/// regression into a confusing assertion about the wrong frame.
fn sse_frames(body: &[u8]) -> Vec<(String, String, String)> {
    assert!(
        std::str::from_utf8(body).is_ok(),
        "the proxied stream is valid UTF-8: {:?}",
        String::from_utf8_lossy(body)
    );
    let text = String::from_utf8_lossy(body);
    let mut frames = Vec::new();
    for (frame, terminated) in sse_records(&text) {
        let mut id = String::new();
        let mut event = String::new();
        let mut data = String::new();
        for line in frame.lines() {
            if let Some(rest) = line.strip_prefix("id:") {
                id = rest.trim_start().to_string();
            } else if let Some(rest) = line.strip_prefix("event:") {
                event = rest.trim_start().to_string();
            } else if let Some(rest) = line.strip_prefix("data:") {
                data = rest.trim_start().to_string();
            }
        }
        if !data.is_empty() {
            assert!(
                terminated,
                "a data record arrived without its blank-line terminator: {frame:?}"
            );
            frames.push((id, event, data));
        }
    }
    frames
}

/// Split an event stream into records, each with whether its `\n\n`
/// terminator has arrived. The text after the last terminator is a record
/// still in flight.
fn sse_records(text: &str) -> Vec<(&str, bool)> {
    let mut rest = text;
    let mut records = Vec::new();
    while let Some(end) = rest.find("\n\n") {
        records.push((&rest[..end], true));
        rest = &rest[end + 2..];
    }
    if !rest.is_empty() {
        records.push((rest, false));
    }
    records
}

/// Strip the HTTP response head and unwrap chunked transfer encoding. A chunk
/// that has not fully arrived is left out, so callers never see a torn frame.
fn dechunk(raw: &[u8]) -> Vec<u8> {
    let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Vec::new();
    };
    let mut rest = &raw[head_end + 4..];
    let mut body = Vec::new();
    while let Some(line_end) = rest.windows(2).position(|w| w == b"\r\n") {
        let Ok(size_text) = std::str::from_utf8(&rest[..line_end]) else {
            break;
        };
        let Ok(size) = usize::from_str_radix(size_text.trim(), 16) else {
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

fn ids(frames: &[(String, String, String)]) -> Vec<&str> {
    frames.iter().map(|(id, _, _)| id.as_str()).collect()
}

fn deltas(frames: &[(String, String, String)]) -> Vec<String> {
    frames
        .iter()
        .filter(|(_, event, _)| event == "assistant_text_delta")
        .filter_map(|(_, _, data)| serde_json::from_str::<serde_json::Value>(data).ok())
        .map(|value| value["delta"].as_str().unwrap_or_default().to_string())
        .collect()
}

async fn spawn_ledger_daemon() -> (
    Daemon,
    Arc<Mutex<DaemonLedger>>,
    tokio::sync::broadcast::Sender<DaemonFrame>,
) {
    let ledger = Arc::new(Mutex::new(DaemonLedger { frames: Vec::new() }));
    let (live, _) = tokio::sync::broadcast::channel(64);
    let daemon = spawn_daemon(ledger.clone(), live.clone()).await;
    (daemon, ledger, live)
}

/// The first line of the wire frame for envelope `id`: a record START, so
/// waiting on it plus its terminator ([`Browser::read_frame`]) means "this
/// frame has arrived whole".
fn frame_start(id: u32) -> String {
    format!("id: {:08x}-0000-4000-8000-000000000000", id)
}

/// Publish `frame` to the ledger and the live tail.
fn emit(
    ledger: &Arc<Mutex<DaemonLedger>>,
    live: &tokio::sync::broadcast::Sender<DaemonFrame>,
    frame: DaemonFrame,
) {
    ledger.lock().expect("ledger").frames.push(frame.clone());
    let _ = live.send(frame);
}

async fn wait_for_upstream_close(daemon: &Daemon) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !daemon.seen.upstream_closed.load(Ordering::SeqCst) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the proxy must release its upstream connection within 5s of the browser disconnect"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn scoped_resume_replays_exactly_the_missed_frames() {
    let (daemon, ledger, live) = spawn_ledger_daemon().await;

    // Frames 1..=3 stream live, with the neighbor session interleaved.
    let (mut first, status) = Browser::connect(&daemon.url, scoped_target(), &[cookie()]).await;
    assert_eq!(status, 200);
    for frame in [
        frame(1, MINE, "alpha "),
        frame(2, THEIRS, "neighbor-secret "),
        frame(3, MINE, "bravo"),
    ] {
        emit(&ledger, &live, frame);
    }
    first.read_frame(&frame_start(3)).await;
    assert_eq!(
        ids(&sse_frames(&first.body)),
        vec![
            "00000001-0000-4000-8000-000000000000",
            "00000003-0000-4000-8000-000000000000"
        ],
        "the live tail is scoped: the neighbor's frame never crosses the proxy"
    );

    // Disconnect, then emit exactly the frames the browser will miss.
    drop(first);
    let anchor = "00000003-0000-4000-8000-000000000000";
    for frame in [
        frame(4, MINE, "charlie "),
        frame(5, THEIRS, "neighbor-secret-2 "),
        frame(6, MINE, "delta"),
    ] {
        emit(&ledger, &live, frame);
    }

    // Resume from the last id the browser saw.
    let (mut resumed, _) = Browser::connect(
        &daemon.url,
        scoped_target(),
        &[cookie(), ("Last-Event-ID", anchor)],
    )
    .await;
    resumed.read_frame(&frame_start(6)).await;
    assert_eq!(
        ids(&sse_frames(&resumed.body)),
        vec![
            "00000004-0000-4000-8000-000000000000",
            "00000006-0000-4000-8000-000000000000"
        ],
        "replay is strictly after the anchor and scoped: nothing missing, nothing duplicated"
    );
    let deltas = deltas(&sse_frames(&resumed.body));
    assert_eq!(
        deltas,
        vec!["charlie ".to_string(), "delta".to_string()],
        "every replayed frame is decoded whole: the anchor itself is not replayed"
    );
    let seen = daemon.seen.requests.lock().expect("seen");
    assert!(
        daemon.seen.route_ok.load(Ordering::SeqCst),
        "the proxy asks for /v1/agent/events with the session scope intact"
    );
    assert_eq!(
        seen.iter()
            .map(|request| request.last_event_id.as_deref())
            .collect::<Vec<_>>(),
        vec![None, Some(anchor)],
        "the proxy hands the browser's exact cursor to the daemon"
    );
}

#[tokio::test]
async fn split_utf8_delta_survives_the_proxy_byte_stream() {
    // The daemon's writer flushes mid-frame, INSIDE the three-byte em dash:
    // the chunk that ends there is not valid UTF-8 on its own, which is the
    // exact shape a per-chunk decoder corrupts. The body then stalls, so the
    // frame has to be delivered torn and before the response completes.
    let daemon = spawn_split_then_stall_daemon().await;
    let (mut browser, _) = Browser::connect(&daemon.url, scoped_target(), &[cookie()]).await;
    browser.read_frame(&frame_start(1)).await;
    let frames = sse_frames(&browser.body);
    assert_eq!(
        deltas(&frames),
        vec![SPLIT_DELTA.to_string()],
        "no U+FFFD: the split sequence reassembles byte-for-byte"
    );
    drop(browser);
    wait_for_upstream_close(&daemon).await;
}

#[tokio::test]
async fn frame_torn_after_its_delta_is_read_only_once_complete() {
    // The daemon's delta for frame 1 lands in one chunk; its remaining fields
    // and the blank-line terminator are held back until this test releases
    // them. While held, the tail is provably unwritten, so what the browser
    // sees is the torn prefix and nothing else — the split is a real chunk
    // boundary the proxy passed through on its own, not a pause measured
    // against a browser-side clock. A reader that stopped at the delta would
    // decode nothing (the record has no terminator yet) or, reading only ids,
    // count a frame that never finished; this one reports no complete frame,
    // then waits for the terminator and reads it whole.
    let release = Arc::new(Notify::new());
    let daemon = spawn_one_torn_frame_then_stall_daemon(TailRelease::Held(release.clone())).await;
    let (mut browser, status) = Browser::connect(&daemon.url, scoped_target(), &[cookie()]).await;
    assert_eq!(status, 200);

    let wire = frame(1, MINE, SPLIT_DELTA).wire();
    let prefix = &wire.as_bytes()[..torn_at(&wire)];
    assert_eq!(
        browser.read_until(prefix).await,
        prefix,
        "the torn prefix is delivered on its own, up to the byte inside the em dash"
    );
    assert!(
        complete_frame(&browser.body, frame_start(1).as_bytes()).is_none(),
        "a record without its terminator is not a frame"
    );

    release.notify_one();
    let record = browser.read_frame(&frame_start(1)).await;
    assert_eq!(
        deltas(&sse_frames(record)),
        vec![SPLIT_DELTA.to_string()],
        "the held-back tail arrives and the frame decodes whole"
    );
    drop(browser);
    wait_for_upstream_close(&daemon).await;
}

#[tokio::test]
async fn unknown_anchor_propagates_the_reset_required_gap_frame() {
    let (daemon, ledger, live) = spawn_ledger_daemon().await;
    let (mut browser, status) = Browser::connect(
        &daemon.url,
        scoped_target(),
        &[
            cookie(),
            ("Last-Event-ID", "ffffffff-0000-4000-8000-000000000000"),
        ],
    )
    .await;
    browser.read_frame("event: error").await;
    let frames = sse_frames(&browser.body);
    assert_eq!(status, 200, "a reset frame is not a transport failure");
    let (id, event, data) = &frames[0];
    assert_eq!(
        id, "",
        "the reset frame carries no id, so it never becomes a cursor"
    );
    assert_eq!(event, "error");
    let gap: serde_json::Value = serde_json::from_str(data).expect("the gap frame parses");
    assert_eq!(gap["code"], "anchor_unavailable");
    assert_eq!(
        gap["requested_event_id"],
        "ffffffff-0000-4000-8000-000000000000"
    );
    assert_eq!(gap["reset_required"], true);
    // The proxy asked for the scoped route; only the anchor was unknown.
    assert!(daemon.seen.route_ok.load(Ordering::SeqCst));

    // The gap frame is ahead of the live tail: the next frame through the
    // proxy is live delivery, not a replay of unanchored history.
    emit(&ledger, &live, frame(9, MINE, "after-reset"));
    browser.read_frame(&frame_start(9)).await;
    assert_eq!(
        deltas(&sse_frames(&browser.body)),
        vec!["after-reset".to_string()],
        "live delivery follows the gap frame with no history replay"
    );
}

#[tokio::test]
async fn frames_flush_before_the_body_completes_and_disconnect_releases_the_upstream() {
    // The daemon writes one frame and then stalls with the chunked body
    // unfinished. The proxy must deliver that frame promptly — never
    // whole-body-buffering the lane the way the `read_daemon_body` forwards
    // do — and once the browser goes away it must let its upstream
    // connection go within a bounded wait, so a dropped client releases the
    // daemon tail instead of pinning it.
    let daemon = spawn_split_then_stall_daemon().await;
    let (mut browser, status) = Browser::connect(&daemon.url, scoped_target(), &[cookie()]).await;
    assert_eq!(status, 200);
    tokio::time::timeout(Duration::from_secs(3), browser.read_frame(&frame_start(1)))
        .await
        .expect("the proxy must stream a frame while the upstream body is unfinished");
    assert_eq!(
        deltas(&sse_frames(&browser.body)),
        vec![SPLIT_DELTA.to_string()]
    );
    drop(browser);
    wait_for_upstream_close(&daemon).await;
}

#[tokio::test]
async fn browser_auth_is_never_forwarded_to_the_daemon() {
    let (daemon, _ledger, _live) = spawn_ledger_daemon().await;
    let (browser, status) = Browser::connect(
        &daemon.url,
        scoped_target(),
        &[
            cookie(),
            ("Authorization", "Bearer browser-forged"),
            ("Last-Event-ID", "00000001-0000-4000-8000-000000000000"),
        ],
    )
    .await;
    assert_eq!(status, 200);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while daemon.seen.requests.lock().expect("seen").is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the proxy never reached the daemon"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let seen = daemon.seen.requests.lock().expect("seen");
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(
        request.last_event_id.as_deref(),
        Some("00000001-0000-4000-8000-000000000000"),
        "only the resume cursor is relayed"
    );
    assert!(
        request
            .target
            .contains("session_id=00000000-0000-4000-8000-000000000001"),
        "the scoped query reaches the daemon: {}",
        request.target
    );
    assert!(
        !request.cookie,
        "the browser's session cookie stays at the proxy"
    );
    assert_eq!(
        request.authorization, None,
        "a forged Authorization never reaches the daemon"
    );
    drop(browser);
}

#[test]
fn a_record_without_its_terminator_is_refused_not_dropped() {
    // The decoder's half of the guard `Browser::read_frame` provides over the
    // wire: a record that carries data but has not been terminated is a torn
    // delivery. Dropping it (as a bare `split("\n\n")` would) turns a real
    // regression into an assertion about the wrong frame; this panics.
    let whole = frame(7, MINE, "whole").wire();
    assert_eq!(
        ids(&sse_frames(whole.as_bytes())),
        vec!["00000007-0000-4000-8000-000000000000"]
    );
    let torn = &whole[..whole.len() - 2];
    assert!(std::panic::catch_unwind(|| sse_frames(torn.as_bytes())).is_err());
    // An unterminated keepalive comment carries no data, so it stays harmless.
    assert!(sse_frames(b": ping\n").is_empty());
}

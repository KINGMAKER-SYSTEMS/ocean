//! Soak harness core: fault injection with silent-stall detection (#2218,
//! part of #2199 / roadmap R5).
//!
//! Spawns the REAL `ocean-daemon` binary on an ephemeral loopback port with a
//! disposable state directory, fronted by a loopback Chat Completions stub (no
//! network, no paid calls, no real models). A [`Schedule`] injects exactly one
//! [`Fault`] at a time; after each fault the harness submits the next turn and
//! classifies what the session did via `/v1/agent/events` replay
//! (`Last-Event-ID`) into a [`FaultOutcome`]. A [`SoakReport`] lists every
//! outcome and `assert_no_silent_stall` is the soak's pass/fail guard.
//!
//! The step loop counts virtual seconds, never reads the wall clock to decide
//! when a fault fires, and is seeded, so the same code serves the short default
//! (120s, one fault per 30s) and long runs set by `OCEAN_SOAK_SECS` /
//! `OCEAN_SOAK_INTERVAL_SECS`.
#![allow(dead_code)]

use std::collections::HashSet;
use std::ffi::OsStr;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use axum::{
    body::{Body, Bytes},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use tokio::time::Instant;

pub const DEFAULT_SOAK_SECS: u64 = 120;
pub const DEFAULT_SOAK_INTERVAL_SECS: u64 = 30;
/// How long after a fault the next progress event (or alert) may take.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// Outcome classification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultOutcome {
    /// The next expected progress event arrived and the transcript continued
    /// from the pre-fault position with no lost or duplicated turns.
    Resumed,
    /// A clear alert surfaced: an `error` event or a failed turn with a reason.
    Escalated,
    /// Neither (or a transcript that diverged without any alert).
    SilentStall,
}

impl FaultOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resumed => "Resumed",
            Self::Escalated => "Escalated",
            Self::SilentStall => "SilentStall",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Classification {
    pub outcome: FaultOutcome,
    pub detail: String,
}

impl Classification {
    fn new(outcome: FaultOutcome, detail: impl Into<String>) -> Self {
        Self {
            outcome,
            detail: detail.into(),
        }
    }
}

/// What the post-fault turn must produce to count as resumed.
#[derive(Debug, Clone)]
pub struct Expect {
    pub turn_id: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Frame {
    pub id: String,
    pub event: String,
    pub data: Value,
}

impl Frame {
    fn kind(&self) -> &str {
        self.data["type"].as_str().unwrap_or(&self.event)
    }
}

/// Parse complete (blank-line terminated) SSE frames, skipping keepalives.
pub fn parse_frames(buf: &str) -> Vec<Frame> {
    let text = buf.replace("\r\n", "\n");
    let mut rest = text.as_str();
    let mut frames = Vec::new();
    while let Some(end) = rest.find("\n\n") {
        let record = &rest[..end];
        rest = &rest[end + 2..];
        let (mut id, mut event, mut data) = (String::new(), String::new(), Vec::new());
        for line in record.lines() {
            if let Some(v) = line.strip_prefix("id:") {
                id = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("event:") {
                event = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("data:") {
                data.push(v.strip_prefix(' ').unwrap_or(v));
            }
        }
        if !data.is_empty() {
            let data = serde_json::from_str(&data.join("\n")).unwrap_or(Value::Null);
            frames.push(Frame { id, event, data });
        }
    }
    frames
}

/// Strip anything that could carry a secret from alert text before it is
/// reported, and cap its length.
fn sanitize(reason: &str) -> String {
    let words: Vec<String> = reason
        .split_whitespace()
        .map(|w| {
            let lower = w.to_ascii_lowercase();
            let secretish = [
                "token=",
                "key=",
                "secret",
                "password",
                "signature",
                "bearer",
            ]
            .iter()
            .any(|m| lower.contains(m));
            if w.contains("://") {
                "<link>".to_string()
            } else if secretish || w.len() >= 32 {
                "<redacted>".to_string()
            } else {
                w.to_string()
            }
        })
        .collect();
    words.join(" ").chars().take(160).collect()
}

fn alert_reason(data: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|k| data[*k].as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(sanitize)
}

/// True once `frames` hold something the classifier can decide on.
pub fn is_terminal(frames: &[Frame], turn_id: &str) -> bool {
    let turn_id = resolve_expect(
        frames,
        &Expect {
            turn_id: turn_id.into(),
            text: String::new(),
        },
    )
    .turn_id;
    frames.iter().any(|f| {
        f.kind() == "error" || (f.kind() == "turn_finished" && f.data["turn_id"] == turn_id)
    })
}

/// Extension the daemon emits when it admits the one restart continuation.
const TURN_CONTINUED: &str = "ocean.turn_continued";

fn continuations<'a>(frames: &'a [Frame], expect: &'a Expect) -> impl Iterator<Item = &'a Frame> {
    frames.iter().filter(move |f| {
        f.data["extension"] == TURN_CONTINUED
            && f.data["payload"]["interrupted_request_id"] == expect.turn_id.as_str()
    })
}

/// After a daemon restart the interrupted turn is continued under a new turn
/// id; the continuation streams the same reply, so it takes the turn's place.
pub fn resolve_expect(frames: &[Frame], expect: &Expect) -> Expect {
    match continuations(frames, expect).find_map(|f| f.data["payload"]["turn_id"].as_str()) {
        Some(turn_id) => Expect {
            turn_id: turn_id.to_string(),
            text: expect.text.clone(),
        },
        None => expect.clone(),
    }
}

/// The reset-required frame a daemon answers an unknown (pre-restart)
/// `Last-Event-ID` anchor with. It tells the client to replay in full.
pub fn is_anchor_gap(frame: &Frame) -> bool {
    frame.kind() == "error"
        && frame.data["code"] == "anchor_unavailable"
        && frame.data["reset_required"] == true
}

/// Classify the frames delivered after the pre-fault anchor. `seen` holds every
/// frame id delivered before the fault; a replayed id is a duplicate.
pub fn classify(frames: &[Frame], expect: &Expect, seen: &HashSet<String>) -> Classification {
    let continued = continuations(frames, expect).count();
    if continued > 1 {
        return Classification::new(
            FaultOutcome::SilentStall,
            format!("interrupted turn continued {continued} times"),
        );
    }
    let resolved = resolve_expect(frames, expect);
    let expect = &resolved;
    let mut ids = HashSet::new();
    for f in frames {
        if seen.contains(&f.id) || !ids.insert(f.id.as_str()) {
            return Classification::new(
                FaultOutcome::SilentStall,
                "duplicated event delivered across the resume seam",
            );
        }
    }
    let (mut text, mut finished) = (String::new(), 0);
    for f in frames {
        if f.kind() == "error" {
            if let Some(reason) = alert_reason(&f.data, &["message", "reason", "error", "code"]) {
                return Classification::new(FaultOutcome::Escalated, reason);
            }
            continue;
        }
        if f.data["turn_id"] != expect.turn_id.as_str() {
            continue;
        }
        match f.kind() {
            "assistant_text_delta" => text.push_str(f.data["delta"].as_str().unwrap_or_default()),
            "turn_finished" => {
                finished += 1;
                if f.data["status"] == "failed" {
                    return match alert_reason(&f.data, &["error", "stop_reason"]) {
                        Some(reason) => Classification::new(FaultOutcome::Escalated, reason),
                        None => Classification::new(
                            FaultOutcome::SilentStall,
                            "turn failed without a reason",
                        ),
                    };
                }
            }
            _ => {}
        }
    }
    match finished {
        0 => Classification::new(
            FaultOutcome::SilentStall,
            "no progress event or alert within the deadline",
        ),
        1 if text == expect.text => Classification::new(
            FaultOutcome::Resumed,
            if continued == 1 {
                "interrupted turn continued once"
            } else {
                "transcript continued"
            },
        ),
        1 => Classification::new(
            FaultOutcome::SilentStall,
            format!(
                "transcript diverged: expected {:?}, got {:?}",
                expect.text, text
            ),
        ),
        n => Classification::new(
            FaultOutcome::SilentStall,
            format!("turn_finished delivered {n} times"),
        ),
    }
}

// ---------------------------------------------------------------------------
// Faults and schedule
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultKind {
    Restart,
    SleepWake,
    ModelReload,
    NetworkLoss,
}

impl FaultKind {
    pub const ALL: [FaultKind; 4] = [
        Self::Restart,
        Self::SleepWake,
        Self::ModelReload,
        Self::NetworkLoss,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Restart => "Restart",
            Self::SleepWake => "SleepWake",
            Self::ModelReload => "ModelReload",
            Self::NetworkLoss => "NetworkLoss",
        }
    }
}

/// What a fault may act on. Real faults (process restart, sleep/wake, model
/// reload, network loss) land here later; today only the model stub.
pub struct FaultEnv<'a> {
    pub stub: &'a StubControl,
    /// The link between the daemon and the stub.
    pub proxy: &'a Proxy,
    pub daemon: &'a DaemonControl,
    pub state_dir: &'a Path,
}

#[async_trait::async_trait(?Send)]
pub trait Fault {
    fn kind(&self) -> FaultKind;
    /// Inject while the post-fault turn is in flight (after it is submitted)
    /// instead of before it is submitted.
    fn mid_turn(&self) -> bool {
        false
    }
    /// When the fault ends Escalated, the turn after recovery must still
    /// complete, or the visible failure hid a wedged session.
    fn verify_next_turn(&self) -> bool {
        false
    }
    /// Submit a turn while the fault is active, before it is restored. A silent
    /// stall there fails the fault; a visible failure is recorded and the run
    /// continues to the post-restore turn.
    fn probe_during(&self) -> bool {
        false
    }
    /// How long the fault stays active. `Some` makes the harness wait that
    /// long (a sleep, never an assertion on elapsed time) and then call
    /// [`Fault::restore`] before the final turn, instead of after it.
    fn window(&self) -> Option<Duration> {
        None
    }
    /// Runs before the post-fault turn is submitted.
    async fn prepare(&self, _env: &FaultEnv<'_>) {}
    async fn inject(&self, env: &FaultEnv<'_>);
    /// Runs once the post-fault turn is classified (or, for a fault with a
    /// [`Fault::window`], when the window ends).
    async fn restore(&self, _env: &FaultEnv<'_>) {}
}

/// Model unload/reload (#2220): the stub answers the way LM Studio/Ollama do
/// for an unloaded model for `window`, then serves again. A turn submitted
/// inside the window must fail visibly with a reason; the next turn after the
/// model is back must complete on the same session.
pub struct ModelReloadFault {
    pub window: Duration,
}

#[async_trait::async_trait(?Send)]
impl Fault for ModelReloadFault {
    fn kind(&self) -> FaultKind {
        FaultKind::ModelReload
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.set(StubMode::Unloaded);
    }
    fn probe_during(&self) -> bool {
        true
    }
    fn window(&self) -> Option<Duration> {
        Some(self.window)
    }
    async fn restore(&self, env: &FaultEnv<'_>) {
        env.stub.set(StubMode::Normal);
    }
}

/// Simulated sleep/wake (#2220): the stub pauses for `window`; on unix the
/// daemon child is also SIGSTOPped, then SIGCONTed on wake. Without
/// `signal_daemon` (non-unix CI, or [`SleepWakeFault::stub_only`]) only the
/// stub pauses. The daemon's clock is its own process clock, so the wake is a
/// real jump in wall time for it; the harness never reads the wall clock.
pub struct SleepWakeFault {
    pub window: Duration,
    pub signal_daemon: bool,
}

impl SleepWakeFault {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            signal_daemon: cfg!(unix),
        }
    }

    pub fn stub_only(window: Duration) -> Self {
        Self {
            window,
            signal_daemon: false,
        }
    }
}

/// Send SIGSTOP/SIGCONT to the daemon child (unix only; a no-op elsewhere).
pub fn signal_daemon(pid: u32, signal: &str) {
    #[cfg(unix)]
    {
        let status = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(pid.to_string())
            .status()
            .expect("run kill");
        assert!(status.success(), "kill -{signal} {pid} failed");
    }
    #[cfg(not(unix))]
    let _ = (pid, signal);
}

#[async_trait::async_trait(?Send)]
impl Fault for SleepWakeFault {
    fn kind(&self) -> FaultKind {
        FaultKind::SleepWake
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.set(StubMode::Paused);
        if self.signal_daemon {
            signal_daemon(env.daemon.pid(), "STOP");
        }
    }
    fn window(&self) -> Option<Duration> {
        Some(self.window)
    }
    async fn restore(&self, env: &FaultEnv<'_>) {
        if self.signal_daemon {
            signal_daemon(env.daemon.pid(), "CONT");
        }
        env.stub.set(StubMode::Normal);
    }
}

/// Placeholder: injects nothing, so the session must simply keep going.
pub struct NoopFault(pub FaultKind);

#[async_trait::async_trait(?Send)]
impl Fault for NoopFault {
    fn kind(&self) -> FaultKind {
        self.0
    }
    async fn inject(&self, _env: &FaultEnv<'_>) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannedFault {
    pub offset_secs: u64,
    pub kind: FaultKind,
}

#[derive(Debug, Clone)]
pub struct Schedule {
    pub seed: u64,
    pub duration_secs: u64,
    pub interval_secs: u64,
    pub kinds: Vec<FaultKind>,
}

fn env_secs(name: &str, default: u64) -> u64 {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("{name} must be a whole number of seconds")),
        _ => default,
    }
}

impl Schedule {
    pub fn new(seed: u64, duration_secs: u64, interval_secs: u64) -> Self {
        Self {
            seed,
            duration_secs,
            interval_secs,
            kinds: FaultKind::ALL.to_vec(),
        }
    }

    pub fn from_env() -> Self {
        Self::new(
            env_secs("OCEAN_SOAK_SEED", 2199),
            env_secs("OCEAN_SOAK_SECS", DEFAULT_SOAK_SECS),
            env_secs("OCEAN_SOAK_INTERVAL_SECS", DEFAULT_SOAK_INTERVAL_SECS),
        )
    }

    /// One fault per interval at distinct offsets, kinds drawn from the seed.
    pub fn plan(&self) -> Vec<PlannedFault> {
        let step = self.interval_secs.max(1);
        let mut state = self.seed;
        let mut plan = Vec::new();
        let mut offset = step;
        while offset < self.duration_secs && !self.kinds.is_empty() {
            let pick = splitmix64(&mut state) as usize % self.kinds.len();
            plan.push(PlannedFault {
                offset_secs: offset,
                kind: self.kinds[pick],
            });
            offset += step;
        }
        plan
    }
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// How the step loop spends real time per virtual second.
#[derive(Debug, Clone, Copy)]
pub enum Pacing {
    /// Sleep one real second per step (soak runs).
    Real,
    /// No sleeping (fast fault tests).
    Instant,
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FaultRecord {
    pub index: usize,
    pub offset_secs: u64,
    pub kind: FaultKind,
    pub outcome: FaultOutcome,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct SoakReport {
    pub seed: u64,
    pub duration_secs: u64,
    pub interval_secs: u64,
    pub faults: Vec<FaultRecord>,
}

impl SoakReport {
    pub fn count(&self, outcome: FaultOutcome) -> usize {
        self.faults.iter().filter(|f| f.outcome == outcome).count()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "seed": self.seed,
            "duration_secs": self.duration_secs,
            "interval_secs": self.interval_secs,
            "silent_stalls": self.count(FaultOutcome::SilentStall),
            "faults": self.faults.iter().map(|f| json!({
                "index": f.index,
                "offset_secs": f.offset_secs,
                "kind": f.kind.as_str(),
                "outcome": f.outcome.as_str(),
                "detail": f.detail,
            })).collect::<Vec<_>>(),
        })
    }

    /// Write `soak-report.json` into `dir` and return its path.
    pub fn write(&self, dir: &Path) -> PathBuf {
        let path = dir.join("soak-report.json");
        let body = serde_json::to_string_pretty(&self.to_json()).expect("serialize report");
        std::fs::write(&path, body).expect("write soak report");
        path
    }

    /// The soak guard: any silent stall fails the run.
    pub fn assert_no_silent_stall(&self) {
        let stalls: Vec<_> = self
            .faults
            .iter()
            .filter(|f| f.outcome == FaultOutcome::SilentStall)
            .map(|f| {
                format!(
                    "#{} {} at +{}s: {}",
                    f.index,
                    f.kind.as_str(),
                    f.offset_secs,
                    f.detail
                )
            })
            .collect();
        assert!(
            stalls.is_empty(),
            "SilentStall after injected fault: {stalls:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Loopback Chat Completions stub
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StubMode {
    /// Stream `reply:<soak token from the prompt>`.
    Normal = 0,
    /// Accept the request and never answer: the session freezes silently.
    Freeze = 1,
    /// Answer with a clear provider error (HTTP 429, retried, then terminal).
    Error = 2,
    /// Model not loaded: the HTTP 404 `model_not_found` shape LM Studio and
    /// Ollama return for an unloaded model (terminal, not retried).
    Unloaded = 3,
    /// Hold every request until the mode changes (simulated sleep).
    Paused = 4,
    /// Ask for another command in every answer, so that a turn never ends.
    Working = 5,
}

#[derive(Default)]
struct StubState {
    mode: AtomicU8,
    hits: AtomicUsize,
    /// The latest request received.
    request: Mutex<Value>,
    /// Soak tokens of every user message in the latest request served.
    history: Mutex<Vec<String>>,
}

#[derive(Clone, Default)]
pub struct StubControl(Arc<StubState>);

impl StubControl {
    pub fn set(&self, mode: StubMode) {
        self.0.mode.store(mode as u8, Ordering::SeqCst);
    }

    /// Chat requests the stub has received (answered or not).
    pub fn hits(&self) -> usize {
        self.0.hits.load(Ordering::SeqCst)
    }

    pub fn reset_hits(&self) {
        self.0.hits.store(0, Ordering::SeqCst);
    }

    /// Wait until the stub has received `n` requests: the turn is really in
    /// flight at the model.
    pub async fn wait_hits(&self, n: usize) {
        tokio::time::timeout(Duration::from_secs(15), async {
            while self.hits() < n {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the daemon never reached the model stub");
    }

    fn mode(&self) -> StubMode {
        match self.0.mode.load(Ordering::SeqCst) {
            1 => StubMode::Freeze,
            2 => StubMode::Error,
            3 => StubMode::Unloaded,
            4 => StubMode::Paused,
            5 => StubMode::Working,
            _ => StubMode::Normal,
        }
    }

    /// The last request the stub received, answered or not.
    pub fn last_request(&self) -> Value {
        self.0.request.lock().unwrap().clone()
    }

    /// Soak tokens of the user messages in the last request the stub answered:
    /// the session transcript as the model saw it.
    pub fn last_history(&self) -> Vec<String> {
        self.0.history.lock().unwrap().clone()
    }
}

fn token_in(prompt: &str) -> Option<String> {
    let at = prompt.find("soak-")?;
    Some(
        prompt[at..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect(),
    )
}

fn user_tokens(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| token_in(&m["content"].to_string()))
        .collect()
}

fn soak_token(request: &Value) -> String {
    user_tokens(request)
        .pop()
        .unwrap_or_else(|| "unknown".to_string())
}

fn sse_chunk(content: &str) -> Bytes {
    Bytes::from(format!(
        "data: {}\n\n",
        json!({"choices": [{"delta": {"content": content}}]})
    ))
}

async fn stub_handler(control: StubControl, Json(request): Json<Value>) -> Response {
    control.0.request.lock().unwrap().clone_from(&request);
    let hit = control.0.hits.fetch_add(1, Ordering::SeqCst);
    let mut mode = control.mode();
    while mode == StubMode::Paused {
        tokio::time::sleep(Duration::from_millis(20)).await;
        mode = control.mode();
    }
    match mode {
        StubMode::Paused => unreachable!("waited out above"),
        StubMode::Unloaded => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {
                "message": "No models loaded. Please load a model in the developer page or use the 'lms load' command.",
                "type": "invalid_request_error",
                "param": "model",
                "code": "model_not_found",
            }})),
        )
            .into_response(),
        StubMode::Freeze => std::future::pending().await,
        StubMode::Working => {
            // The default limit is 200 model rounds.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let arguments = json!({"command": format!("echo {hit}")}).to_string();
            let call = json!({"choices": [{
                "delta": {"tool_calls": [{
                    "index": 0,
                    "id": format!("call_{hit}"),
                    "type": "function",
                    "function": {"name": "bash", "arguments": arguments},
                }]},
                "finish_reason": "tool_calls",
            }]});
            (
                [("Content-Type", "text/event-stream")],
                format!("data: {call}\n\ndata: [DONE]\n\n"),
            )
                .into_response()
        }
        StubMode::Error => (
            StatusCode::TOO_MANY_REQUESTS,
            [("Retry-After-Ms", "1")],
            Json(json!({"error": {"code": "1302", "message": "fixture rate limit"}})),
        )
            .into_response(),
        StubMode::Normal => {
            *control.0.history.lock().unwrap() = user_tokens(&request);
            let finish = Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            );
            let chunks = vec![
                Ok::<Bytes, std::io::Error>(sse_chunk("reply:")),
                Ok(sse_chunk(&soak_token(&request))),
                Ok(finish),
            ];
            (
                [("Content-Type", "text/event-stream")],
                Body::from_stream(stream::iter(chunks)),
            )
                .into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// Controllable TCP proxy (daemon -> model stub)
// ---------------------------------------------------------------------------

/// Loopback TCP relay between the daemon and the model stub. `cut` drops every
/// live connection and every new one until `restore`: the daemon sees resets
/// mid-stream, then an upstream that accepts and closes at once.
pub struct Proxy {
    addr: SocketAddr,
    cut: Arc<AtomicBool>,
    relays: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Proxy {
    async fn start(upstream: SocketAddr) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback model proxy");
        let addr = listener.local_addr().unwrap();
        let cut = Arc::new(AtomicBool::new(false));
        let relays: Arc<Mutex<Vec<tokio::task::AbortHandle>>> = Arc::default();
        let task = tokio::spawn({
            let (cut, relays) = (cut.clone(), relays.clone());
            async move {
                while let Ok((mut inbound, _)) = listener.accept().await {
                    if cut.load(Ordering::SeqCst) {
                        continue; // dropped: the daemon sees an immediate close
                    }
                    let relay = tokio::spawn(async move {
                        if let Ok(mut outbound) = tokio::net::TcpStream::connect(upstream).await {
                            let _ =
                                tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    });
                    let mut live = relays.lock().unwrap();
                    live.retain(|h| !h.is_finished());
                    live.push(relay.abort_handle());
                    if cut.load(Ordering::SeqCst) {
                        relay.abort(); // cut raced the accept
                    }
                }
            }
        });
        Self {
            addr,
            cut,
            relays,
            task,
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    /// Drop all live connections and refuse service until [`Proxy::restore`].
    pub fn cut(&self) {
        self.cut.store(true, Ordering::SeqCst);
        for relay in self.relays.lock().unwrap().drain(..) {
            relay.abort();
        }
    }

    pub fn restore(&self) {
        self.cut.store(false, Ordering::SeqCst);
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
        for relay in self.relays.lock().unwrap().drain(..) {
            relay.abort();
        }
    }
}

// ---------------------------------------------------------------------------
// Daemon process control
// ---------------------------------------------------------------------------

struct DaemonProcess(Child);

impl Drop for DaemonProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Everything needed to (re)spawn the daemon on the same state dir and port.
struct DaemonSpec {
    root: PathBuf,
    addr: SocketAddr,
    member: String,
    provider_url: String,
}

impl DaemonSpec {
    fn spawn(&self) -> DaemonProcess {
        let mut command = self.command(env!("CARGO_BIN_EXE_ocean-daemon"));
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        DaemonProcess(command.spawn().expect("spawn real ocean-daemon"))
    }

    fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let root = &self.root;
        let mut command = Command::new(program);
        command.env_clear();
        for key in ["PATH", "SYSTEMROOT", "TMPDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env("XDG_CONFIG_HOME", root.join("xdg"))
            .env("OCEAN_CONFIG_DIR", root.join("config"))
            .env("OCEAN_AUTH_FILE", root.join("auth.json"))
            .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("OCEAN_MEMBER_ID", &self.member)
            .env("OCEAN_BIND", self.addr.to_string())
            .env("OCEAN_UNSUPERVISED", "1")
            .env("OCEAN_LONGHOUSE_MODE", "disabled")
            .env("OCEAN_MODEL", "glm/glm-5.4")
            // Never fall back to a real provider.
            .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
            .env("OCEAN_YOLO", "1")
            .env("OCEAN_GLM_API_KEY", "fixture-key")
            .env("OCEAN_GLM_BASE_URL", &self.provider_url)
            .env("OCEAN_RETRY_MAX_ATTEMPTS", "3")
            // A frozen stub must stay silent for the whole classify
            // deadline, so the daemon's own stall alarms stay out of it.
            .env("OCEAN_PROVIDER_ROUND_TIMEOUT_SECS", "600")
            .env("OCEAN_PROVIDER_STALL_SECS", "600")
            .env("OCEAN_SHUTDOWN_GRACE_SECS", "1")
            .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
            .current_dir(root);
        command
    }
}

/// The daemon child plus what a restart fault needs: kill it by PID and bring
/// it back on the same state dir and port.
pub struct DaemonControl {
    spec: DaemonSpec,
    base: String,
    client: reqwest::Client,
    process: Mutex<DaemonProcess>,
    generation: AtomicUsize,
}

impl DaemonControl {
    /// Spawn and wait for identity. `None` when the daemon exited first (the
    /// port reserved for it was taken by a parallel harness).
    async fn start(spec: DaemonSpec, client: reqwest::Client) -> Option<Self> {
        let control = Self {
            base: format!("http://{}", spec.addr),
            process: Mutex::new(spec.spawn()),
            spec,
            client,
            generation: AtomicUsize::new(0),
        };
        control.wait_ready().await.then_some(control)
    }

    pub fn pid(&self) -> u32 {
        self.process.lock().unwrap().0.id()
    }

    /// Bumped by every respawn.
    pub fn generation(&self) -> usize {
        self.generation.load(Ordering::SeqCst)
    }

    /// SIGKILL this daemon child by its own PID (never by name) and reap it.
    pub fn kill(&self) {
        let mut process = self.process.lock().unwrap();
        let _ = process.0.kill();
        let _ = process.0.wait();
    }

    /// Ask this daemon child to shut down (unix only) and wait until it has.
    pub async fn shut_down(&self) {
        signal_daemon(self.pid(), "TERM");
        tokio::time::timeout(Duration::from_secs(30), async {
            while self.process.lock().unwrap().0.try_wait().unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("ocean-daemon did not shut down");
    }

    /// Another program with the environment of this daemon.
    pub fn beside(&self, program: impl AsRef<OsStr>) -> Command {
        self.spec.command(program)
    }

    pub async fn health(&self) -> Value {
        let request = self.client.get(format!("{}/health", self.base));
        let response = request.timeout(Duration::from_secs(10)).send().await;
        let health = response.expect("GET /health").json().await;
        health.expect("health JSON")
    }

    /// Respawn on the same state dir and port, and wait until it serves.
    pub async fn respawn(&self) {
        for _ in 0..5 {
            *self.process.lock().unwrap() = self.spec.spawn();
            if self.wait_ready().await {
                self.generation.fetch_add(1, Ordering::SeqCst);
                return;
            }
            // The dead daemon's socket can linger for a moment.
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("ocean-daemon did not come back on its port");
    }

    async fn wait_ready(&self) -> bool {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if self.process.lock().unwrap().0.try_wait().unwrap().is_some() {
                    return false;
                }
                if let Ok(resp) = self
                    .client
                    .get(format!("{}/v1/identity", self.base))
                    .timeout(Duration::from_secs(3))
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        let identity: Value = resp.json().await.expect("identity JSON");
                        assert_eq!(
                            identity["member_id"], self.spec.member,
                            "not the fixture daemon"
                        );
                        return true;
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("timed out waiting for real ocean-daemon startup")
    }
}

// ---------------------------------------------------------------------------
// Real faults: daemon restart and network loss
// ---------------------------------------------------------------------------

/// SIGKILL the daemon while a turn is in flight at the model, respawn it on the
/// same state dir and port, and reconnect the event stream with `Last-Event-ID`.
///
/// Resumed: the startup sweep owes the interrupted turn one continuation
/// (`turn_continuation`), which streams the same reply exactly once.
/// Escalated: with `twice`, the continuation is itself killed mid-flight; it is
/// never retried, and the interrupted outcome must be visible on the session.
pub struct RestartFault {
    pub twice: bool,
}

#[async_trait::async_trait(?Send)]
impl Fault for RestartFault {
    fn kind(&self) -> FaultKind {
        FaultKind::Restart
    }
    fn mid_turn(&self) -> bool {
        true
    }
    fn verify_next_turn(&self) -> bool {
        true
    }
    async fn prepare(&self, env: &FaultEnv<'_>) {
        env.stub.reset_hits();
        env.stub.set(StubMode::Freeze);
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.wait_hits(1).await;
        env.daemon.kill();
        if self.twice {
            let hits = env.stub.hits();
            env.daemon.respawn().await;
            env.stub.wait_hits(hits + 1).await;
            env.daemon.kill();
        }
        env.stub.set(StubMode::Normal);
        env.daemon.respawn().await;
    }
}

/// Cut the link between the daemon and the model stub.
///
/// `outage: Some(d)` cuts it while idle for `d`, restores it, and the next turn
/// must complete (Resumed). `None` cuts it while a turn is in flight at the
/// model; the turn must end with a visible provider failure (Escalated) and the
/// turn after the link is restored must complete.
pub struct NetworkLossFault {
    pub outage: Option<Duration>,
}

#[async_trait::async_trait(?Send)]
impl Fault for NetworkLossFault {
    fn kind(&self) -> FaultKind {
        FaultKind::NetworkLoss
    }
    fn mid_turn(&self) -> bool {
        self.outage.is_none()
    }
    fn verify_next_turn(&self) -> bool {
        self.outage.is_none()
    }
    async fn prepare(&self, env: &FaultEnv<'_>) {
        if self.outage.is_none() {
            env.stub.reset_hits();
            env.stub.set(StubMode::Freeze);
        }
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        match self.outage {
            Some(outage) => {
                env.proxy.cut();
                tokio::time::sleep(outage).await;
                env.proxy.restore();
            }
            None => {
                env.stub.wait_hits(1).await;
                env.proxy.cut();
                env.stub.set(StubMode::Normal);
            }
        }
    }
    async fn restore(&self, env: &FaultEnv<'_>) {
        env.proxy.restore();
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

pub struct Harness {
    daemon: DaemonControl,
    stub: StubControl,
    proxy: Proxy,
    stub_task: tokio::task::JoinHandle<()>,
    client: reqwest::Client,
    base: String,
    pub root: PathBuf,
    _fixture: tempfile::TempDir,
    session_id: Option<String>,
    anchor: Option<String>,
    seen: HashSet<String>,
    turns: u64,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.stub_task.abort();
    }
}

impl Harness {
    /// Start the stub and the real daemon, and wait for the daemon identity.
    pub async fn start() -> Self {
        let control = StubControl::default();
        let app = Router::new().route(
            "/v1/chat/completions",
            post({
                let control = control.clone();
                move |body| stub_handler(control.clone(), body)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback model stub");
        let proxy = Proxy::start(listener.local_addr().unwrap()).await;
        let provider_url = proxy.url();
        let stub_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let fixture = tempfile::tempdir().expect("daemon fixture tempdir");
        // The daemon rejects a `cwd` containing symlinks (macOS /var -> /private/var).
        let root = fixture.path().canonicalize().expect("resolve fixture dir");
        std::fs::create_dir(root.join("config")).expect("create config dir");
        // The tests count what reaches the model.
        let settings = root.join("config/ocean.toml");
        std::fs::write(settings, "[titles]\nautomatic = false\n").expect("write settings");
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("HTTP client");
        let mut started = None;
        for _attempt in 0..3 {
            let reservation =
                std::net::TcpListener::bind("127.0.0.1:0").expect("reserve daemon port");
            let addr = reservation.local_addr().unwrap();
            drop(reservation);
            let spec = DaemonSpec {
                root: root.clone(),
                addr,
                member: format!("soak-{}", uuid::Uuid::new_v4()),
                provider_url: provider_url.clone(),
            };
            // The port reserved above can be taken by a parallel harness before
            // the daemon binds it: pick a new one and try again.
            if let Some(daemon) = DaemonControl::start(spec, client.clone()).await {
                started = Some(daemon);
                break;
            }
        }
        let daemon = started.expect("real ocean-daemon failed to start");

        Self {
            base: daemon.base.clone(),
            daemon,
            stub: control,
            proxy,
            stub_task,
            client,
            root,
            _fixture: fixture,
            session_id: None,
            anchor: None,
            seen: HashSet::new(),
            turns: 0,
        }
    }

    pub fn fault_env(&self) -> FaultEnv<'_> {
        FaultEnv {
            stub: &self.stub,
            proxy: &self.proxy,
            daemon: &self.daemon,
            state_dir: &self.root,
        }
    }

    /// Post one turn request as written; returns the status and the answer.
    pub async fn post_turn(&self, body: &Value) -> (u16, Value) {
        let response = self
            .client
            .post(format!("{}/v1/agent/turns", self.base))
            .timeout(Duration::from_secs(10))
            .json(body)
            .send()
            .await
            .expect("turn submission");
        let status = response.status().as_u16();
        (status, response.json().await.expect("turn answer JSON"))
    }

    /// Read a turn by its message id; returns the status and the answer.
    pub async fn get_message(&self, id: &str) -> (u16, Value) {
        let response = self
            .client
            .get(format!("{}/v1/messages/{id}", self.base))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .expect("message read");
        let status = response.status().as_u16();
        (status, response.json().await.expect("message JSON"))
    }

    /// The message once its turn has ended.
    pub async fn ended_message(&self, id: &str) -> Value {
        tokio::time::timeout(DEFAULT_DEADLINE, async {
            loop {
                let (status, message) = self.get_message(id).await;
                assert_eq!(status, 200, "{message}");
                if message["state"] != "running" {
                    return message;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the turn never ended")
    }

    /// Read one JSON route of the daemon.
    pub async fn get(&self, path: &str) -> Value {
        let response = self
            .client
            .get(format!("{}{path}", self.base))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .expect("daemon answer");
        response.json().await.expect("daemon answer JSON")
    }

    /// Submit a turn; returns its id and the text a healthy stub answers with.
    async fn submit_turn(&mut self) -> Result<Expect, String> {
        self.turns += 1;
        let token = format!("soak-turn-{}", self.turns);
        let mut body = json!({"prompt": token, "cwd": self.root, "client_type": "test"});
        if let Some(id) = &self.session_id {
            body["session_id"] = json!(id);
        }
        let response = self
            .client
            .post(format!("{}/v1/agent/turns", self.base))
            .timeout(Duration::from_secs(10))
            .json(&body)
            .send()
            .await
            .map_err(|_| "turn submission failed to connect".to_string())?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(format!(
                "turn submission rejected with {status}: {}",
                sanitize(&body)
            ));
        }
        let ack: Value = response
            .json()
            .await
            .map_err(|_| "turn ACK was not JSON".to_string())?;
        let turn_id = ack["turn_id"].as_str().ok_or("turn ACK lacked turn_id")?;
        if self.session_id.is_none() {
            self.session_id = ack["session_id"].as_str().map(str::to_string);
        }
        Ok(Expect {
            turn_id: turn_id.to_string(),
            text: format!("reply:{token}"),
        })
    }

    /// Read `/v1/agent/events` from the anchor (`Last-Event-ID` replay) until
    /// the expected turn finishes, an error frame arrives, or `deadline`. An
    /// anchor the daemon no longer holds (it restarted) is answered with a
    /// reset-required gap frame; like any client, fall back to a full replay.
    async fn collect_frames(&self, expect: &Expect, deadline: Instant) -> Vec<Frame> {
        let session = self.session_id.as_deref().unwrap_or_default();
        let mut anchor = self.anchor.clone();
        'connect: loop {
            let mut url = format!("{}/v1/agent/events?session_id={session}", self.base);
            let mut request = self.client.get(&url);
            match &anchor {
                Some(anchor) => request = request.header("Last-Event-ID", anchor),
                None => {
                    url.push_str("&replay=1");
                    request = self.client.get(&url);
                }
            }
            let response = match tokio::time::timeout_at(deadline, request.send()).await {
                Err(_) => return Vec::new(),
                Ok(Ok(r)) if r.status().is_success() => r,
                Ok(_) => {
                    if Instant::now() >= deadline {
                        return Vec::new();
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let mut body = response.bytes_stream();
            let (mut buf, mut frames) = (String::new(), Vec::new());
            loop {
                match tokio::time::timeout_at(deadline, body.next()).await {
                    Ok(Some(Ok(chunk))) => {
                        buf.push_str(&String::from_utf8_lossy(&chunk));
                        frames = parse_frames(&buf);
                        if anchor.is_some() && frames.iter().any(is_anchor_gap) {
                            anchor = None;
                            continue 'connect;
                        }
                        if is_terminal(&frames, &expect.turn_id) {
                            return frames;
                        }
                    }
                    _ => return frames,
                }
            }
        }
    }

    /// The newest turn's failure reason when the session reports one (the
    /// outcome a restart leaves on an interrupted turn).
    async fn failed_turn_reason(&self) -> Option<String> {
        let session = self.session_id.as_deref()?;
        let detail: Value = self
            .client
            .get(format!("{}/v1/agent/sessions/{session}", self.base))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        let turn = &detail["turns"][0];
        if turn["status"] != "failed" {
            return None;
        }
        alert_reason(turn, &["error"])
    }

    /// Classify the frames that follow the anchor for `expect`. With `probe`
    /// (the daemon was replaced), a turn that shows nothing on the stream may
    /// still have a visible interrupted outcome on its session.
    async fn settle(&mut self, expect: &Expect, deadline: Duration, probe: bool) -> Classification {
        let frames = self.collect_frames(expect, Instant::now() + deadline).await;
        let mut result = classify(&frames, expect, &self.seen);
        if probe && !is_terminal(&frames, &resolve_expect(&frames, expect).turn_id) {
            if let Some(reason) = self.failed_turn_reason().await {
                result = Classification::new(
                    FaultOutcome::Escalated,
                    format!("interrupted turn visible on the session: {reason}"),
                );
            }
        }
        self.seen.extend(frames.iter().map(|f| f.id.clone()));
        if let Some(last) = frames.last() {
            self.anchor = Some(last.id.clone());
        }
        result
    }

    /// Submit one turn and classify the frames that follow the anchor.
    async fn run_turn(&mut self, deadline: Duration) -> Classification {
        match self.submit_turn().await {
            Ok(expect) => self.settle(&expect, deadline, false).await,
            // A refused submission is a clear, immediate error to the caller.
            Err(reason) => Classification::new(FaultOutcome::Escalated, reason),
        }
    }

    async fn run_fault(&mut self, fault: &dyn Fault, deadline: Duration) -> Classification {
        // Baseline: a healthy turn fixes the pre-fault position.
        self.stub.set(StubMode::Normal);
        let baseline = self.run_turn(deadline).await;
        if baseline.outcome != FaultOutcome::Resumed {
            return Classification::new(
                baseline.outcome,
                format!("baseline turn before fault: {}", baseline.detail),
            );
        }
        let generation = self.daemon.generation();
        fault.prepare(&self.fault_env()).await;
        let window = fault.window();
        let mut during = None;
        let mut result = if fault.mid_turn() {
            match self.submit_turn().await {
                Ok(expect) => {
                    fault.inject(&self.fault_env()).await;
                    let probe = self.daemon.generation() != generation;
                    self.settle(&expect, deadline, probe).await
                }
                Err(reason) => Classification::new(FaultOutcome::Escalated, reason),
            }
        } else {
            fault.inject(&self.fault_env()).await;
            if fault.probe_during() {
                let probe = self.run_turn(deadline).await;
                if probe.outcome == FaultOutcome::SilentStall {
                    fault.restore(&self.fault_env()).await;
                    self.stub.set(StubMode::Normal);
                    return Classification::new(
                        FaultOutcome::SilentStall,
                        format!("during fault: {}", probe.detail),
                    );
                }
                during = Some(probe);
            }
            if let Some(window) = window {
                tokio::time::sleep(window).await;
                fault.restore(&self.fault_env()).await;
            }
            self.run_turn(deadline).await
        };
        // A windowed fault was already restored when its window ended.
        if window.is_none() {
            fault.restore(&self.fault_env()).await;
        }
        if let (Some(probe), FaultOutcome::Resumed) = (during, result.outcome) {
            result.detail = format!(
                "{}; during the fault: {:?}: {}",
                result.detail, probe.outcome, probe.detail
            );
        }
        self.stub.set(StubMode::Normal);
        if result.outcome == FaultOutcome::Escalated && fault.verify_next_turn() {
            // A visible failure is only acceptable if the session is not wedged.
            let next = self.run_turn(deadline).await;
            result = if next.outcome == FaultOutcome::Resumed {
                Classification::new(
                    FaultOutcome::Escalated,
                    format!("{}; next turn after recovery completed", result.detail),
                )
            } else {
                Classification::new(
                    FaultOutcome::SilentStall,
                    format!("turn after recovery ({}): {}", result.detail, next.detail),
                )
            };
        }
        result
    }

    /// Drive the schedule: virtual-second steps, one fault at a time, each
    /// classified before the next step.
    pub async fn run(
        &mut self,
        schedule: &Schedule,
        pacing: Pacing,
        deadline: Duration,
        make_fault: &dyn Fn(FaultKind) -> Box<dyn Fault>,
    ) -> SoakReport {
        let plan = schedule.plan();
        let mut faults = Vec::new();
        for step in 0..schedule.duration_secs {
            if let Some(planned) = plan.iter().find(|p| p.offset_secs == step) {
                let fault = make_fault(planned.kind);
                let result = self.run_fault(fault.as_ref(), deadline).await;
                faults.push(FaultRecord {
                    index: faults.len(),
                    offset_secs: planned.offset_secs,
                    kind: fault.kind(),
                    outcome: result.outcome,
                    detail: result.detail,
                });
            }
            if matches!(pacing, Pacing::Real) {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        SoakReport {
            seed: schedule.seed,
            duration_secs: schedule.duration_secs,
            interval_secs: schedule.interval_secs,
            faults,
        }
    }

    /// The stub's control handle, for assertions on what the model saw.
    pub fn stub(&self) -> &StubControl {
        &self.stub
    }

    /// Where reports go: `OCEAN_SOAK_REPORT_DIR` if set, else the test temp dir.
    pub fn write_report(&self, report: &SoakReport) -> PathBuf {
        match std::env::var_os("OCEAN_SOAK_REPORT_DIR") {
            Some(dir) => {
                std::fs::create_dir_all(&dir).expect("create report dir");
                report.write(Path::new(&dir))
            }
            None => report.write(&self.root),
        }
    }
}

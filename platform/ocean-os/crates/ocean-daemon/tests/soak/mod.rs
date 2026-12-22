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
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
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
    frames.iter().any(|f| {
        f.kind() == "error" || (f.kind() == "turn_finished" && f.data["turn_id"] == turn_id)
    })
}

/// Classify the frames delivered after the pre-fault anchor. `seen` holds every
/// frame id delivered before the fault; a replayed id is a duplicate.
pub fn classify(frames: &[Frame], expect: &Expect, seen: &HashSet<String>) -> Classification {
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
        1 if text == expect.text => {
            Classification::new(FaultOutcome::Resumed, "transcript continued")
        }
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
    pub state_dir: &'a Path,
}

pub trait Fault {
    fn kind(&self) -> FaultKind;
    fn inject(&self, env: &FaultEnv<'_>);
}

/// Placeholder: injects nothing, so the session must simply keep going.
pub struct NoopFault(pub FaultKind);

impl Fault for NoopFault {
    fn kind(&self) -> FaultKind {
        self.0
    }
    fn inject(&self, _env: &FaultEnv<'_>) {}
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
}

#[derive(Clone)]
pub struct StubControl(Arc<AtomicU8>);

impl StubControl {
    pub fn set(&self, mode: StubMode) {
        self.0.store(mode as u8, Ordering::SeqCst);
    }

    fn mode(&self) -> StubMode {
        match self.0.load(Ordering::SeqCst) {
            1 => StubMode::Freeze,
            2 => StubMode::Error,
            _ => StubMode::Normal,
        }
    }
}

fn soak_token(request: &Value) -> String {
    let prompt = request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|m| m["role"] == "user")
        .map(|m| m["content"].to_string())
        .unwrap_or_default();
    match prompt.find("soak-") {
        Some(at) => prompt[at..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect(),
        None => "unknown".to_string(),
    }
}

fn sse_chunk(content: &str) -> Bytes {
    Bytes::from(format!(
        "data: {}\n\n",
        json!({"choices": [{"delta": {"content": content}}]})
    ))
}

async fn stub_handler(control: StubControl, Json(request): Json<Value>) -> Response {
    match control.mode() {
        StubMode::Freeze => std::future::pending().await,
        StubMode::Error => (
            StatusCode::TOO_MANY_REQUESTS,
            [("Retry-After", "0")],
            Json(json!({"error": {"code": "1302", "message": "fixture rate limit"}})),
        )
            .into_response(),
        StubMode::Normal => {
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
// Harness
// ---------------------------------------------------------------------------

struct DaemonProcess(Child);

impl Drop for DaemonProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Harness {
    daemon: DaemonProcess,
    stub: StubControl,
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
        let control = StubControl(Arc::new(AtomicU8::new(StubMode::Normal as u8)));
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
        let provider_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let stub_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let fixture = tempfile::tempdir().expect("daemon fixture tempdir");
        // The daemon rejects a `cwd` containing symlinks (macOS /var -> /private/var).
        let root = fixture.path().canonicalize().expect("resolve fixture dir");
        std::fs::create_dir(root.join("config")).expect("create config dir");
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

            let member = format!("soak-{}", uuid::Uuid::new_v4());
            let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"));
            command.env_clear();
            for key in ["PATH", "SYSTEMROOT", "TMPDIR", "TEMP", "TMP"] {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
            let mut daemon = DaemonProcess(
                command
                    .env("HOME", &root)
                    .env("USERPROFILE", &root)
                    .env("XDG_CONFIG_HOME", root.join("xdg"))
                    .env("OCEAN_CONFIG_DIR", root.join("config"))
                    .env("OCEAN_AUTH_FILE", root.join("auth.json"))
                    .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
                    .env("CLAUDE_CONFIG_DIR", root.join("claude"))
                    .env("OCEAN_MEMBER_ID", &member)
                    .env("OCEAN_BIND", addr.to_string())
                    .env("OCEAN_UNSUPERVISED", "1")
                    .env("OCEAN_LONGHOUSE_MODE", "disabled")
                    .env("OCEAN_MODEL", "glm/glm-5.4")
                    // Never fall back to a real provider.
                    .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4")
                    .env("OCEAN_YOLO", "1")
                    .env("OCEAN_GLM_API_KEY", "fixture-key")
                    .env("OCEAN_GLM_BASE_URL", &provider_url)
                    .env("OCEAN_RETRY_MAX_ATTEMPTS", "3")
                    // A frozen stub must stay silent for the whole classify
                    // deadline, so the daemon's own stall alarms stay out of it.
                    .env("OCEAN_PROVIDER_ROUND_TIMEOUT_SECS", "600")
                    .env("OCEAN_PROVIDER_STALL_SECS", "600")
                    .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
                    .current_dir(&root)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("spawn real ocean-daemon"),
            );

            let base = format!("http://{addr}");
            let ready = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if daemon.0.try_wait().unwrap().is_some() {
                        return false;
                    }
                    if let Ok(resp) = client
                        .get(format!("{base}/v1/identity"))
                        .timeout(Duration::from_secs(3))
                        .send()
                        .await
                    {
                        if resp.status().is_success() {
                            let identity: Value = resp.json().await.expect("identity JSON");
                            assert_eq!(identity["member_id"], member, "not the fixture daemon");
                            return true;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("timed out waiting for real ocean-daemon startup");
            if ready {
                started = Some((daemon, base));
                break;
            }
            // The port reserved above can be taken by a parallel harness before
            // the daemon binds it: pick a new one and try again.
        }
        let (daemon, base) = started.expect("real ocean-daemon failed to start");

        Self {
            daemon,
            stub: control,
            stub_task,
            client,
            base,
            root,
            _fixture: fixture,
            session_id: None,
            anchor: None,
            seen: HashSet::new(),
            turns: 0,
        }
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
    /// the expected turn finishes, an error frame arrives, or `deadline`.
    async fn collect_frames(&self, expect: &Expect, deadline: Instant) -> Vec<Frame> {
        let session = self.session_id.as_deref().unwrap_or_default();
        loop {
            let mut url = format!("{}/v1/agent/events?session_id={session}", self.base);
            let mut request = self.client.get(&url);
            match &self.anchor {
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
                        if is_terminal(&frames, &expect.turn_id) {
                            return frames;
                        }
                    }
                    _ => return frames,
                }
            }
        }
    }

    /// Submit one turn and classify the frames that follow the anchor.
    async fn run_turn(&mut self, deadline: Duration) -> Classification {
        let expect = match self.submit_turn().await {
            Ok(expect) => expect,
            // A refused submission is a clear, immediate error to the caller.
            Err(reason) => return Classification::new(FaultOutcome::Escalated, reason),
        };
        let frames = self
            .collect_frames(&expect, Instant::now() + deadline)
            .await;
        let result = classify(&frames, &expect, &self.seen);
        self.seen.extend(frames.iter().map(|f| f.id.clone()));
        if let Some(last) = frames.last() {
            self.anchor = Some(last.id.clone());
        }
        result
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
        fault.inject(&FaultEnv {
            stub: &self.stub,
            state_dir: &self.root,
        });
        let result = self.run_turn(deadline).await;
        self.stub.set(StubMode::Normal);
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

//! Async daemon client for the shell. Mirrors the wire contract the blocking
//! `DaemonClient` in `main.rs` uses, but non-blocking so the render loop never
//! stalls on the network.
//!
//! Endpoints used in Phase 1:
//!   GET  /health                       liveness
//!   POST /v1/agent/sessions            eager session mint (scopes the stream)
//!   POST /v1/agent/turns               submit a turn (streams over SSE)
//!   GET  /v1/agent/events?session_id=  SSE of AgentTurnEvent
//!
//! Scoped event streams reconnect from Last-Event-ID. Synchronized session
//! replacement restarts the stream strictly after the daemon-issued fence.

mod logins;
mod notes;
mod owner;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use futures::StreamExt;
use ocean_agent_sdk::undo::{SessionChanges, UndoPlan, UndoRequest};
use ocean_agent_sdk::{
    AgentSessionCreateRequest, AgentSessionCreateResponse, AgentSessionId, AgentTurnEvent,
    AgentTurnRequest, AgentTurnResponse, ThinkingLevel,
};
use ocean_cli::once::{self, SendError};
use ocean_core::usage_answers::{LoginLimits, UsageBy, UsageReport};
use ocean_core::{
    extensions::{read_extensions, ListedExtension},
    CompactResponse, ContextBreakdown, EventEnvelope, FolderRules, HandoffFile, HandoffRequest,
    HealthResponse, PermissionControlResponse, PermissionDecision, PermissionDecisionRequest,
    PermissionId, PermissionMode, PermissionSettingsRequest, PermissionSettingsResponse,
    PermissionsResponse, RequestId, SessionDiff, SessionGoal, SessionGoalUpdate,
    SessionSyncResponse,
};
use ocean_observatory::{
    observer_token_for_child, observer_token_from_file, EventEnvelope as ObservatoryEventEnvelope,
    EventPayload, ObservatorySnapshot,
};
use reqwest::Method;
use tokio::sync::{mpsc, Notify};

pub use self::logins::{ProviderLogins, SignedOut};
pub use self::owner::{
    Access, Asking, Code, Device, Devices, Joining, JoiningState, Machine, OwnerError,
};
use super::action::{Action, CompactFailure, ComponentAnswer, HealthSource, Settle};
use super::inspect::DaemonStatus;
use super::sessions::{resume_order, HiddenCounts, ResumeDiscovery, Session};

#[derive(Clone, serde::Deserialize)]
pub(super) struct DaemonHealth {
    #[serde(flatten)]
    _health: HealthResponse,
    pub revision: Option<String>,
    pub release: Option<String>,
    /// Whether it has the web app that a connected device opens. None if it is
    /// too old to say.
    #[serde(default)]
    pub web_app: Option<bool>,
    #[serde(default)]
    problems: Vec<serde::de::IgnoredAny>,
    #[serde(default)]
    settings_problems: Vec<serde::de::IgnoredAny>,
}

impl DaemonHealth {
    /// What the bottom row says while something needs the owner.
    pub(super) fn needs_owner(&self) -> Option<String> {
        match self.problems.len() + self.settings_problems.len() {
            0 => None,
            1 => Some("1 problem, /status".into()),
            many => Some(format!("{many} problems, /status")),
        }
    }
}

/// The deadman of a turn that Ocean has not acknowledged.
const TURN_LIMIT: Duration = Duration::from_secs(1800);

/// Submission certainty matters because a turn may contain side-effecting
/// tools. Only `DefinitelyUnsent` is safe to retry/restore automatically;
/// `OutcomeUnknown` means the daemon may already be executing the prompt: no try
/// got an answer, or the daemon starts no message id once.
#[derive(Debug)]
pub enum TurnSubmitError {
    DefinitelyUnsent(String),
    Rejected(String),
    SessionBusy,
    OutcomeUnknown(String),
}

impl std::fmt::Display for TurnSubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DefinitelyUnsent(message)
            | Self::Rejected(message)
            | Self::OutcomeUnknown(message) => f.write_str(message),
            Self::SessionBusy => f.write_str("session is still working"),
        }
    }
}

#[derive(Clone)]
pub struct DaemonClient {
    /// Short-lived health/control/session requests.
    http: reqwest::Client,
    /// Fire-and-ack turn submission. This client has a long deadman timeout for
    /// a wedged daemon, but normal turns return as soon as they are accepted and
    /// continue over SSE.
    turn_http: reqwest::Client,
    /// Follows no proxy and no redirect, for what carries the owner's key.
    pub(super) direct: reqwest::Client,
    pub(super) owner_key: PathBuf,
    base: String,
    /// Asks the global event stream for the permissions that wait now.
    permissions_wanted: Arc<Notify>,
}

/// Where the settings and the owner's key of this account are.
pub(super) fn config_dir() -> PathBuf {
    // A test must not find those of whoever runs it.
    let config = ocean_providers::default_config_dir().filter(|_| !cfg!(test));
    config.unwrap_or_else(|| PathBuf::from(".ocean-rs"))
}

impl DaemonClient {
    pub fn new(base_url: &str) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(1800))
            .build()?;
        // Turn submission is infrequent, and an older daemon runs a request that
        // comes twice as two turns. Reusing an idle
        // HTTP/1 connection lets a server-side keep-alive close race the next
        // POST: the daemon can accept the turn while reqwest reports that the
        // acknowledgement connection closed. A fresh localhost connection per
        // submission removes that false outcome-unknown path without retrying
        // any request that may have reached the daemon.
        let turn_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(TURN_LIMIT)
            .pool_max_idle_per_host(0)
            .build()?;
        let direct = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(0)
            .build()?;
        Ok(Self {
            http,
            turn_http,
            direct,
            owner_key: config_dir().join(ocean_providers::OPERATOR_KEY_FILE),
            base: base_url.trim_end_matches('/').to_string(),
            permissions_wanted: Arc::default(),
        })
    }
    /// The daemon's base URL (e.g. `http://127.0.0.1:4780`).
    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub(super) async fn health(&self) -> Result<DaemonHealth, reqwest::Error> {
        self.http
            .get(format!("{}/health", self.base))
            .send()
            .await
            .and_then(|r| r.error_for_status())?
            .json::<DaemonHealth>()
            .await
    }

    /// Session mint with mid-blip retry — see [`Self::agent_turn_retrying`] for
    /// the policy (connect-class failures only).
    pub async fn create_agent_session_retrying(
        &self,
        workspace_root: &str,
        model: Option<&str>,
        on_retry: impl FnMut(usize, usize),
    ) -> Result<AgentSessionCreateResponse, String> {
        let req = AgentSessionCreateRequest {
            workspace_root: workspace_root.to_string(),
            project_id: None,
            model: model.map(str::to_string),
            client_type: Some("tui".into()),
        };
        let url = format!("{}/v1/agent/sessions", self.base);
        self.post_json_retrying(&url, &req, on_retry).await
    }

    /// Submit a fire-and-ack turn, riding out a daemon restart without risking
    /// duplicate side effects: [`once::send`] says when the request goes again.
    pub async fn agent_turn_retrying(
        &self,
        req: &AgentTurnRequest,
        on_retry: impl FnMut(usize, usize),
    ) -> Result<AgentTurnResponse, TurnSubmitError> {
        let post = self.post_for_person(&once::turns_at(&self.base)).await;
        let sent = once::send_by(&self.turn_http, &self.base, post, req, on_retry).await;
        sent.map_err(|error| match error {
            SendError::Unsent(error) => TurnSubmitError::DefinitelyUnsent(format!(
                "daemon unreachable after {} attempts: {error}",
                once::PAUSES.len() + 1
            )),
            SendError::Unknown(why) => TurnSubmitError::OutcomeUnknown(why),
            SendError::TooOld => TurnSubmitError::Rejected(error.to_string()),
            SendError::Refused { status, reason } => refused_turn(status, reason),
        })
    }

    /// POST `body` as JSON and decode a JSON response, retrying connect-class
    /// transport failures after the [`once::PAUSES`]. Used for session mint.
    async fn post_json_retrying<B: serde::Serialize, T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        body: &B,
        mut on_retry: impl FnMut(usize, usize),
    ) -> Result<T, String> {
        let total = once::PAUSES.len() + 1;
        let mut attempt = 0usize;
        loop {
            attempt += 1;
            let sent = self.http.post(url).json(body).send().await;
            match sent {
                Ok(resp) => {
                    // A rejection reports the daemon's own reason when the
                    // body carries one, so a refused request says why. The
                    // reason replaces reqwest's status line and is marked as
                    // the daemon's words, so it is shown as written.
                    let Err(status) = resp.error_for_status_ref() else {
                        return resp.json::<T>().await.map_err(|e| e.to_string());
                    };
                    let reason = resp
                        .text()
                        .await
                        .ok()
                        .and_then(|text| rejection_reason(&text));
                    return Err(match reason {
                        Some(reason) => {
                            format!("{}{reason}", super::errfmt::DAEMON_REASON_PREFIX)
                        }
                        None => status.to_string(),
                    });
                }
                // No connection was established: the daemon is down or
                // mid-restart and the request never landed — safe to retry.
                Err(e) if e.is_connect() && attempt < total => {
                    on_retry(attempt + 1, total);
                    tokio::time::sleep(once::PAUSES[attempt - 1]).await;
                }
                Err(e) => {
                    return Err(if e.is_connect() {
                        format!("daemon unreachable after {attempt} attempts: {e}")
                    } else {
                        e.to_string()
                    });
                }
            }
        }
    }

    /// Subscribe to `/v1/agent/events` scoped to `session_id`, forwarding each
    /// decoded `AgentTurnEvent` onto the action channel. SELF-HEALING: when the
    /// stream drops (daemon restart, idle timeout, network blip), it reconnects
    /// with the daemon's `Last-Event-ID` replay (OCEAN-129) so no deltas are
    /// lost — a dead stream was silently eating turn output before this.
    /// Returns the task handle so a superseding subscription (session switch)
    /// can abort this one.
    pub fn spawn_event_stream(
        &self,
        session_id: AgentSessionId,
        actions: mpsc::UnboundedSender<Action>,
        replay_first: bool,
        initial_last_event_id: Option<String>,
        binding_generation: u64,
        stream_generation: u64,
    ) -> tokio::task::JoinHandle<()> {
        let http = self.http.clone();
        // `replay=1` (OCEAN-305): a scoped subscriber with no Last-Event-ID gets
        // the session's buffered history replayed — closing the race where the
        // subscription lands moments after the turn's first deltas.
        // Replay only for a FRESH chat (mint path): it closes the race where
        // the subscription lands after the turn's first deltas. A resumed chat
        // already loaded its transcript from disk — replay would duplicate it.
        let url = format!(
            "{}/v1/agent/events?session_id={}&live_output=1{}",
            self.base,
            session_id,
            if replay_first { "&replay=1" } else { "" }
        );
        tokio::spawn(async move {
            let mut last_event_id = initial_last_event_id;
            loop {
                // The client's default 120s TOTAL timeout would kill a live
                // SSE body after 2 minutes (the original silent-stream-death
                // bug) — override per-request with an effectively-infinite cap.
                let mut req = http
                    .get(&url)
                    .timeout(std::time::Duration::from_secs(60 * 60 * 24 * 365));
                if let Some(id) = &last_event_id {
                    req = req.header("Last-Event-ID", id.clone());
                }
                if let Ok(resp) = req.send().await.and_then(|r| r.error_for_status()) {
                    // Typed recovery: clears ONLY the SSE source — no
                    // connected/reconnected success text is rendered.
                    let _ = actions.send(Action::HealthRecovered(HealthSource::Sse));
                    let mut stream = resp.bytes_stream();
                    let mut buf = Vec::new();
                    while let Some(chunk) = stream.next().await {
                        let Ok(bytes) = chunk else { break };
                        buf.extend_from_slice(&bytes);
                        while let Some(frame) = take_sse_frame(&mut buf) {
                            if let Some(id) = parse_sse_id(&frame) {
                                last_event_id = Some(id);
                            }
                            if parse_sse_event(&frame) == Some("error") {
                                let _ = actions.send(Action::BoundAgentReplayResetRequired {
                                    session_id,
                                    binding_generation,
                                    stream_generation,
                                });
                                return;
                            } else if let Some(evt) = parse_sse_frame(&frame) {
                                let _ = actions.send(Action::BoundAgentEvent {
                                    session_id,
                                    binding_generation,
                                    stream_generation,
                                    event: Box::new(evt),
                                });
                            }
                        }
                    }
                }
                // Dropped (or failed to connect): mark the SSE source degraded,
                // brief backoff, then resubscribe with the last seen id so the
                // daemon replays what we missed. The typed transition persists
                // until THIS source reconnects — unrelated notices can't clear it.
                let _ = actions.send(Action::BoundAgentStreamGap {
                    session_id,
                    binding_generation,
                    stream_generation,
                });
                let _ = actions.send(Action::HealthDegraded {
                    source: HealthSource::Sse,
                    condition: "stream reconnecting".into(),
                });
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        })
    }

    /// Maintain a truthful daemon-wide Observatory projection: load the
    /// boot-bound local summary token, fetch an authoritative snapshot, then
    /// tail cursor-ordered lifecycle events. Any auth failure, daemon restart,
    /// reset, gap, or cursor discontinuity retains the last UI graph as stale
    /// and restarts from a fresh token + snapshot rather than guessing.
    pub fn spawn_observatory_stream(
        &self,
        actions: mpsc::UnboundedSender<Action>,
    ) -> tokio::task::JoinHandle<()> {
        let http = self.http.clone();
        let base = self.base.clone();
        let config_dir =
            ocean_providers::default_config_dir().unwrap_or_else(|| PathBuf::from(".ocean-rs"));
        tokio::spawn(async move {
            // An environment token is a boot-bound launch credential. If it
            // receives 401 after daemon restart, permanently fall back to the
            // rotating secure token file for this TUI process.
            let mut allow_environment_token = true;
            loop {
                let token_dir = config_dir.clone();
                let use_environment = allow_environment_token;
                let token = match tokio::task::spawn_blocking(move || {
                    if use_environment {
                        observer_token_for_child(&token_dir)
                    } else {
                        observer_token_from_file(&token_dir)
                    }
                })
                .await
                {
                    Ok(Ok(Some(token))) => token,
                    _ => {
                        let _ = actions.send(Action::ObservatoryDisconnected);
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        continue;
                    }
                };

                let snapshot_response = http
                    .get(format!("{base}/v1/observatory/snapshot?detail=summary"))
                    .bearer_auth(&token)
                    .send()
                    .await;
                let snapshot = match snapshot_response {
                    Ok(response) if response.status() == reqwest::StatusCode::UNAUTHORIZED => {
                        allow_environment_token = false;
                        let _ = actions.send(Action::ObservatoryDisconnected);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    Ok(response) => match response.error_for_status() {
                        Ok(response) => match response.json::<ObservatorySnapshot>().await {
                            Ok(snapshot) => snapshot,
                            Err(_) => {
                                let _ = actions.send(Action::ObservatoryDisconnected);
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                continue;
                            }
                        },
                        Err(_) => {
                            let _ = actions.send(Action::ObservatoryDisconnected);
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            continue;
                        }
                    },
                    Err(_) => {
                        let _ = actions.send(Action::ObservatoryDisconnected);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                };
                let mut cursor = snapshot.watermark_cursor;
                let daemon_instance_id = snapshot.daemon_instance_id.clone();
                let _ = actions.send(Action::ObservatorySnapshot(Box::new(snapshot)));

                let response = http
                    .get(format!(
                        "{base}/v1/observatory/events?after={}&scope=summary",
                        cursor.as_string()
                    ))
                    .bearer_auth(&token)
                    .header("Last-Event-ID", cursor.as_string())
                    .timeout(Duration::from_secs(60 * 60 * 24 * 365))
                    .send()
                    .await;
                let response = match response {
                    Ok(response) if response.status() == reqwest::StatusCode::UNAUTHORIZED => {
                        allow_environment_token = false;
                        let _ = actions.send(Action::ObservatoryDisconnected);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    Ok(response) => match response.error_for_status() {
                        Ok(response) => response,
                        Err(_) => {
                            let _ = actions.send(Action::ObservatoryDisconnected);
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            continue;
                        }
                    },
                    Err(_) => {
                        let _ = actions.send(Action::ObservatoryDisconnected);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                };

                let mut stream = response.bytes_stream();
                let mut buffer = Vec::new();
                let mut rebaseline = false;
                while let Some(chunk) = stream.next().await {
                    let Ok(bytes) = chunk else { break };
                    buffer.extend_from_slice(&bytes);
                    while let Some(frame) = take_sse_frame(&mut buffer) {
                        let event = match parse_observatory_frame(&frame) {
                            ObservatoryFrame::KeepAlive => continue,
                            ObservatoryFrame::Rebaseline => {
                                rebaseline = true;
                                break;
                            }
                            ObservatoryFrame::Event(event) => event,
                        };
                        if event.daemon_instance_id != daemon_instance_id
                            || !event.cursor.is_consecutive_after(cursor)
                            || matches!(
                                event.payload,
                                EventPayload::StreamGap { .. } | EventPayload::StreamReset { .. }
                            )
                        {
                            rebaseline = true;
                            break;
                        }
                        cursor = event.cursor;
                        let _ = actions.send(Action::ObservatoryEvent(event));
                    }
                    if rebaseline {
                        break;
                    }
                }
                let _ = actions.send(Action::ObservatoryDisconnected);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
    }
}

impl DaemonClient {
    /// A short request to a route of the daemon.
    pub(super) fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method, format!("{}{path}", self.base));
        request.timeout(Duration::from_secs(10))
    }

    /// The same to another server, which answers soon or is not there.
    pub(super) fn request_elsewhere(&self, url: &str) -> reqwest::RequestBuilder {
        self.http.get(url).timeout(Duration::from_secs(3))
    }

    /// Whether the daemon has an address of this computer.
    pub(super) fn is_on_this_computer(&self) -> bool {
        reqwest::Url::parse(&self.base).is_ok_and(|url| ocean_providers::is_loopback_url(&url))
    }

    /// Show the permissions that already wait in the chat that was just opened.
    /// The event stream asks, so a newer event is never undone by the answer.
    pub fn refresh_permissions(&self) {
        self.permissions_wanted.notify_one();
    }

    /// Subscribe to the GLOBAL `/v1/events` stream (permission requests and
    /// decisions ride here, not on the agent stream), forwarding each decoded
    /// `EventEnvelope` onto the action channel. Fire-and-forget task.
    pub fn spawn_global_event_stream(&self, actions: mpsc::UnboundedSender<Action>) {
        let client = self.clone();
        tokio::spawn(async move {
            let mut last_event_id = None;
            let mut reconnecting = false;
            while !actions.is_closed() {
                let req = client.global_event_request(last_event_id.as_deref());
                let resp = match req.send().await.and_then(|r| r.error_for_status()) {
                    Ok(r) => r,
                    Err(_) => {
                        reconnecting = true;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        continue; // self-heal: permissions must keep flowing
                    }
                };
                if reconnecting {
                    // Subscribe first so live events crossing the snapshot seam
                    // are queued for delivery after the snapshot.
                    client.reconcile_permissions(&actions).await;
                }
                reconnecting = true;
                let mut stream = resp.bytes_stream();
                let mut buf = Vec::new();
                loop {
                    let chunk = tokio::select! {
                        _ = actions.closed() => return,
                        _ = client.permissions_wanted.notified() => {
                            client.reconcile_permissions(&actions).await;
                            continue;
                        }
                        chunk = stream.next() => chunk,
                    };
                    let Some(chunk) = chunk else { break };
                    let Ok(bytes) = chunk else { break };
                    buf.extend_from_slice(&bytes);
                    while let Some(frame) = take_sse_frame(&mut buf) {
                        match parse_global_event_frame(&frame, &mut last_event_id) {
                            GlobalEventFrame::Event(env) => {
                                if actions.send(Action::OceanEvent(env)).is_err() {
                                    return;
                                }
                            }
                            GlobalEventFrame::Lagged => {
                                client.reconcile_permissions(&actions).await
                            }
                            GlobalEventFrame::Ignore => {}
                        }
                    }
                }
                // Dropped: brief backoff, then resubscribe.
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    fn global_event_request(&self, last_event_id: Option<&str>) -> reqwest::RequestBuilder {
        let req = self
            .http
            .get(format!("{}/v1/events", self.base))
            .timeout(Duration::from_secs(60 * 60 * 24 * 365));
        match last_event_id {
            Some(id) => req.header("Last-Event-ID", id),
            None => req,
        }
    }

    async fn reconcile_permissions(&self, actions: &mpsc::UnboundedSender<Action>) {
        let result = async {
            self.http
                .get(format!("{}/v1/permissions", self.base))
                .timeout(Duration::from_secs(10))
                .send()
                .await?
                .error_for_status()?
                .json::<PermissionsResponse>()
                .await
        }
        .await;
        match result {
            Ok(response) if response.ok => {
                let _ = actions.send(Action::PendingPermissions(response.permissions));
            }
            Ok(_) => tracing::warn!("daemon rejected pending permission reconciliation"),
            Err(error) => tracing::warn!(%error, "pending permission reconciliation failed"),
        }
    }

    /// The sessions to offer for `root`: those that ran in it or beneath it,
    /// else those of every other workspace.
    pub async fn resume_sessions(
        &self,
        root: &Path,
        include_all: bool,
    ) -> Result<ResumeDiscovery, String> {
        let mut found = self.list_sessions(Some(root), include_all).await?;
        // A daemon that does not know `under` lists every session.
        found
            .sessions
            .retain(|session| session.cwd.starts_with(root));
        if found.sessions.is_empty() {
            found = self.list_sessions(None, include_all).await?;
            found.fell_back_global = true;
        }
        found.sessions = resume_order(root, found.sessions);
        Ok(found)
    }

    async fn list_sessions(
        &self,
        under: Option<&Path>,
        include_all: bool,
    ) -> Result<ResumeDiscovery, String> {
        #[derive(serde::Deserialize)]
        struct Page {
            sessions: Vec<ocean_core::SessionSummary>,
            next_cursor: Option<String>,
            #[serde(default)]
            hidden: HiddenCounts,
        }
        let mut found = ResumeDiscovery::default();
        let mut seen = std::collections::HashSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut request = self
                .http
                .get(format!("{}/v1/sessions", self.base))
                .timeout(Duration::from_secs(5))
                .query(&[("limit", "1000")]);
            if !include_all {
                request = request.query(&[("interactive", "true")]);
            }
            if let Some(folder) = under {
                request = request.query(&[("under", folder.to_string_lossy())]);
            }
            if let Some(after) = &cursor {
                request = request.query(&[("cursor", after)]);
            }
            let page = async {
                request
                    .send()
                    .await?
                    .error_for_status()?
                    .json::<Page>()
                    .await
            }
            .await
            .map_err(|error| format!("daemon session list unavailable: {error}"))?;
            let known = seen.len();
            for summary in page.sessions {
                if seen.insert(summary.id) {
                    found.sessions.extend(Session::from_summary(summary));
                }
            }
            if !include_all {
                found.hidden = page.hidden;
            }
            // A cursor whose session is gone starts the list again.
            cursor = page.next_cursor.filter(|_| seen.len() > known);
            if cursor.is_none() {
                return Ok(found);
            }
        }
    }

    /// Reload a synchronized, identity-checked session baseline. This is the
    /// only recovery path after a compact outcome or replay anchor is uncertain.
    pub async fn refresh_compacted_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<SessionSyncResponse, CompactFailure> {
        self.synchronize(session_id, &[("limit", SESSION_PAGE)])
            .await
    }

    /// What a chat holds that is being opened. While a turn runs in it, the answer
    /// is not `ok` and has a `window` and no snapshot.
    pub async fn open_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<SessionSyncResponse, CompactFailure> {
        self.synchronize(session_id, &[("limit", SESSION_PAGE), ("running", "true")])
            .await
    }

    /// The messages of a session before the one that `before` names.
    pub async fn session_page(
        &self,
        session_id: AgentSessionId,
        before: ocean_core::TranscriptCursor,
    ) -> Result<ocean_core::SessionDetail, String> {
        let request = self
            .http
            .get(format!("{}/v1/sessions/{}", self.base, session_id.0))
            .query(&[("limit", SESSION_PAGE), ("before", &String::from(before))]);
        self.ask("PageUp", request, "/session").await
    }

    async fn synchronize(
        &self,
        session_id: AgentSessionId,
        query: &[(&str, &str)],
    ) -> Result<SessionSyncResponse, CompactFailure> {
        let response = self
            .http
            .get(format!("{}/v1/sessions/{}/sync", self.base, session_id.0))
            .query(query)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| CompactFailure {
                message: format!("session sync failed: {error}"),
                transcript_may_have_changed: true,
            })?;
        let status = response.status();
        let sync = response
            .json::<SessionSyncResponse>()
            .await
            .map_err(|error| CompactFailure {
                message: format!("session sync failed: {error}"),
                transcript_may_have_changed: true,
            })?;
        let window = sync.window.as_ref().map(|window| window.id);
        if sync.session_id != session_id.0 || window.is_some_and(|id| id != session_id.0) {
            return Err(CompactFailure {
                message: "session sync response named a different session".into(),
                transcript_may_have_changed: true,
            });
        }
        if status == reqwest::StatusCode::CONFLICT && window.is_some() {
            return Ok(sync);
        }
        if !status.is_success() || !sync.ok {
            return Err(CompactFailure {
                message: sync
                    .error
                    .clone()
                    .unwrap_or_else(|| format!("session sync failed ({status})")),
                transcript_may_have_changed: true,
            });
        }
        let snapshot = sync.snapshot.as_ref().ok_or_else(|| CompactFailure {
            message: "session sync response omitted its authoritative snapshot".into(),
            transcript_may_have_changed: true,
        })?;
        if snapshot.session_id != session_id.0 {
            return Err(CompactFailure {
                message: "session sync snapshot named a different session".into(),
                transcript_may_have_changed: true,
            });
        }
        crate::shell::sessions::history_from_sync_snapshot(snapshot).map_err(|message| {
            CompactFailure {
                message,
                transcript_may_have_changed: true,
            }
        })?;
        if sync
            .fence
            .as_ref()
            .and_then(|fence| fence.event_id)
            .is_none()
        {
            return Err(CompactFailure {
                message: "session sync response omitted its replay fence".into(),
                transcript_may_have_changed: true,
            });
        }
        Ok(sync)
    }

    /// Compact a bound session. The daemon returns the replacement transcript
    /// and replay fence from inside the same per-session operation lease; no
    /// independent GET is allowed across that synchronization seam.
    pub async fn compact_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<CompactResponse, CompactFailure> {
        let url = format!("{}/v1/sessions/{}/compact", self.base, session_id.0);
        let response = self
            .post_for_person(&url)
            .await
            .send()
            .await
            .map_err(|error| CompactFailure {
                message: error.to_string(),
                // A pure connection failure proves the POST was not accepted;
                // every later transport failure has an unknown commit outcome.
                transcript_may_have_changed: !error.is_connect(),
            })?;
        let status = response.status();
        let compact = response
            .json::<CompactResponse>()
            .await
            .map_err(|error| CompactFailure {
                message: error.to_string(),
                // Without the typed body there is no proof the daemon rejected
                // before commit, regardless of the proxy/status code observed.
                transcript_may_have_changed: true,
            })?;
        if compact.session_id != session_id.0 {
            return Err(CompactFailure {
                message: "compact response named a different session".into(),
                transcript_may_have_changed: true,
            });
        }
        if !status.is_success() {
            let documented_precommit_rejection = !compact.ok
                && matches!(
                    status,
                    reqwest::StatusCode::NOT_FOUND
                        | reqwest::StatusCode::CONFLICT
                        | reqwest::StatusCode::TOO_MANY_REQUESTS
                );
            return Err(CompactFailure {
                message: if compact.stderr.trim().is_empty() {
                    format!("compact failed ({status})")
                } else {
                    compact.stderr.clone()
                },
                transcript_may_have_changed: !documented_precommit_rejection,
            });
        }
        if !compact.ok {
            return Err(CompactFailure {
                message: if compact.stderr.trim().is_empty() {
                    "compact failed".into()
                } else {
                    compact.stderr.clone()
                },
                transcript_may_have_changed: false,
            });
        }
        let snapshot = compact.sync.as_ref().ok_or_else(|| CompactFailure {
            message: "compact response omitted its authoritative snapshot".into(),
            transcript_may_have_changed: true,
        })?;
        if snapshot.session_id != session_id.0 {
            return Err(CompactFailure {
                message: "compact snapshot named a different session".into(),
                transcript_may_have_changed: true,
            });
        }
        crate::shell::sessions::history_from_sync_snapshot(snapshot).map_err(|message| {
            CompactFailure {
                message,
                transcript_may_have_changed: true,
            }
        })?;
        if compact
            .fence
            .as_ref()
            .and_then(|fence| fence.event_id)
            .is_none()
        {
            return Err(CompactFailure {
                message: "compact response omitted its replay fence".into(),
                transcript_may_have_changed: true,
            });
        }
        Ok(compact)
    }

    /// Cancel the daemon request backing the active turn. This mirrors the
    /// working MacBook TUI path from `5f3fddd6`: the agent turn id is also the
    /// daemon request id.
    pub async fn cancel_request(&self, request_id: RequestId) -> Result<String, String> {
        let response = self
            .http
            .post(format!("{}/v1/requests/{request_id}/cancel", self.base))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let value = response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| error.to_string())?;
        let ok = value
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let message = value
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("cancel request failed")
            .to_string();
        if status.is_success() && ok {
            Ok(message)
        } else {
            Err(message)
        }
    }

    /// Look up the daemon's active non-terminal request for `session_id` and
    /// cancel it. Covers reattached or re-synced sessions where the TUI does
    /// not have `active_request_id` cached locally.
    pub async fn cancel_session_active_request(
        &self,
        session_id: AgentSessionId,
    ) -> Result<String, String> {
        let response = self
            .http
            .get(format!("{}/v1/requests", self.base))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("could not read active requests ({status})"));
        }
        let value = response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| error.to_string())?;
        let target_session = session_id.to_string();
        let active_id = value
            .get("requests")
            .and_then(serde_json::Value::as_array)
            .and_then(|requests| {
                requests.iter().rev().find_map(|req| {
                    let sid = req.get("session_id").and_then(serde_json::Value::as_str)?;
                    if sid != target_session {
                        return None;
                    }
                    let state = req.get("state").and_then(serde_json::Value::as_str)?;
                    if !matches!(
                        state,
                        "queued" | "running" | "waiting_for_permission" | "cancelling"
                    ) {
                        return None;
                    }
                    let raw_id = req.get("request_id").and_then(serde_json::Value::as_str)?;
                    uuid::Uuid::parse_str(raw_id).ok()
                })
            });
        match active_id {
            Some(request_id) => self.cancel_request(request_id).await,
            None => Err("no active request on daemon".into()),
        }
    }

    /// `POST /v1/permissions/{id}/decision`, replaying the turn's decision
    /// token (OCEAN-185) so the daemon accepts the approval.
    pub async fn permission_decision(
        &self,
        permission_id: PermissionId,
        decision: PermissionDecision,
        by_person: bool,
        decision_token: Option<String>,
    ) -> Result<(), String> {
        let body = PermissionDecisionRequest {
            permission_id,
            decision,
            decision_token,
            by_person,
        };
        let response = self
            .http
            .post(format!(
                "{}/v1/permissions/{permission_id}/decision",
                self.base
            ))
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        Err(response
            .json::<PermissionControlResponse>()
            .await
            .map_or_else(|_| status.to_string(), |refusal| refusal.message))
    }

    /// Fetch the daemon-owned global approval policy for `/permissions`.
    pub async fn permission_settings(&self) -> Result<PermissionSettingsResponse, String> {
        let response = self
            .http
            .get(format!("{}/v1/settings/permissions", self.base))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?
            .json::<PermissionSettingsResponse>()
            .await
            .map_err(|e| e.to_string())?;
        if response.ok {
            Ok(response)
        } else {
            Err(response
                .error
                .unwrap_or_else(|| "daemon rejected permission settings read".into()))
        }
    }

    /// Persist a new daemon-owned approval policy. The response is authoritative
    /// because `OCEAN_YOLO` may mask the saved choice.
    pub async fn set_permission_mode(
        &self,
        mode: PermissionMode,
    ) -> Result<PermissionSettingsResponse, String> {
        let response = self
            .http
            .post(format!("{}/v1/settings/permissions", self.base))
            .json(&PermissionSettingsRequest { mode })
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?
            .json::<PermissionSettingsResponse>()
            .await
            .map_err(|e| e.to_string())?;
        if response.ok {
            Ok(response)
        } else {
            Err(response
                .error
                .unwrap_or_else(|| "daemon rejected permission mode save".into()))
        }
    }

    /// `POST /v1/component/event` — deliver a user interaction event for a
    /// rendered component to a waiting `component_wait` tool call.
    pub async fn post_component_event(
        &self,
        session_id: AgentSessionId,
        component_id: &str,
        event: serde_json::Value,
    ) -> Result<(), String> {
        let body = component_event_body(session_id, component_id, event);
        let response = self
            .http
            .post(format!("{}/v1/component/event", self.base))
            .timeout(Duration::from_secs(10))
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                format!(
                    "component event request failed: {}",
                    sanitize_error_text(&error.without_url().to_string())
                )
            })?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body_text = response.text().await.unwrap_or_default();
        let detail = extract_component_event_error(&body_text);
        Err(match detail {
            Some(reason) => format!("component event failed ({status}): {reason}"),
            None => format!("component event failed ({status})"),
        })
    }

    /// Convenience wrapper around [`Self::post_component_event`] for operator
    /// answers to component cards.
    pub async fn post_component_answer(
        &self,
        session_id: AgentSessionId,
        component_id: &str,
        answer: &ComponentAnswer,
    ) -> Result<(), String> {
        self.post_component_event(session_id, component_id, answer.event())
            .await
    }
}

/// Build the JSON payload expected by `POST /v1/component/event`.
pub fn component_event_body(
    session_id: AgentSessionId,
    component_id: &str,
    event: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "session_id": session_id.to_string(),
        "component_id": component_id,
        "event": event,
    })
}

/// Build the `POST /v1/component/event` JSON payload for a component answer.
#[cfg(test)]
pub fn component_answer_event_body(
    session_id: AgentSessionId,
    component_id: &str,
    answer: &ComponentAnswer,
) -> serde_json::Value {
    component_event_body(session_id, component_id, answer.event())
}

fn extract_component_event_error(body: &str) -> Option<String> {
    let raw = if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        value
            .get("error")
            .or_else(|| value.get("status"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    } else {
        let trimmed = body.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }?;
    let sanitized = sanitize_error_text(&raw);
    (!sanitized.is_empty()).then_some(sanitized)
}

/// Strip credentials, signed URL components, and long secret-like tokens from
/// HTTP/transport error text before surfacing it to callers.
fn sanitize_error_text(raw: &str) -> String {
    const MAX_CHARS: usize = 200;
    let normalized: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let step1 = strip_url_secrets(&normalized);
    let step2 = strip_auth_and_kv_secrets(&step1);
    let step3 = strip_long_key_runs(&step2);
    let collapsed = step3.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(MAX_CHARS).collect();
    if collapsed.chars().count() > MAX_CHARS {
        out.push('…');
    }
    out
}

fn is_url_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b')' | b']' | b'}' | b'>' | b',' | b';')
}

fn strip_url_secrets(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let scheme_len = if bytes[i..].starts_with(b"https://") {
            Some(8)
        } else if bytes[i..].starts_with(b"http://") {
            Some(7)
        } else {
            None
        };
        if let Some(len) = scheme_len {
            let mut end = i + len;
            while end < bytes.len() && !is_url_delimiter(bytes[end]) {
                end += 1;
            }
            out.push_str(&input[i..i + len]);
            let rest = &input[i + len..end];
            let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let authority = &rest[..authority_end];
            let after_authority = &rest[authority_end..];
            let host = match authority.rfind('@') {
                Some(at) => &authority[at + 1..],
                None => authority,
            };
            out.push_str(host);
            let path_end = after_authority
                .find(['?', '#'])
                .unwrap_or(after_authority.len());
            out.push_str(&after_authority[..path_end]);
            i = end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_value_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'&' | b';' | b',' | b')' | b']' | b'}' | b'"' | b'\'')
}

fn strip_auth_and_kv_secrets(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some((prefix_end, redact_end)) = match_sensitive_span(input, i) {
            out.push_str(&input[i..prefix_end]);
            out.push_str("[redacted]");
            i = redact_end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn match_sensitive_span(input: &str, start: usize) -> Option<(usize, usize)> {
    let bytes = input.as_bytes();
    if start > 0 {
        let prev = bytes[start - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return None;
        }
    }
    let rest = &input[start..];
    // Bearer / Basic auth scheme followed by whitespace and a credential value.
    for scheme in ["bearer", "basic"] {
        if rest.len() > scheme.len()
            && rest.as_bytes()[..scheme.len()].eq_ignore_ascii_case(scheme.as_bytes())
            && rest.as_bytes()[scheme.len()].is_ascii_whitespace()
        {
            let mut val_start = start + scheme.len();
            while val_start < bytes.len() && bytes[val_start].is_ascii_whitespace() {
                val_start += 1;
            }
            let mut val_end = val_start;
            while val_end < bytes.len() && !is_value_delimiter(bytes[val_end]) {
                val_end += 1;
            }
            if val_end > val_start {
                return Some((val_start, val_end));
            }
        }
    }
    // Identifier followed by '=' or ':' (token=, *_key=, secret, password, signature, cookie).
    let mut key_end = start;
    while key_end < bytes.len()
        && (bytes[key_end].is_ascii_alphanumeric() || matches!(bytes[key_end], b'_' | b'-'))
    {
        key_end += 1;
    }
    if key_end == start || key_end >= bytes.len() {
        return None;
    }
    let sep = bytes[key_end];
    if sep != b'=' && sep != b':' {
        return None;
    }
    let key_lower = input[start..key_end].to_ascii_lowercase();
    let is_sensitive_key = key_lower == "token"
        || key_lower.ends_with("_key")
        || key_lower == "secret"
        || key_lower == "password"
        || key_lower == "signature"
        || key_lower == "cookie";
    if !is_sensitive_key {
        return None;
    }
    let mut val_start = key_end + 1;
    while val_start < bytes.len() && bytes[val_start].is_ascii_whitespace() {
        val_start += 1;
    }
    if val_start < bytes.len() && matches!(bytes[val_start], b'"' | b'\'') {
        val_start += 1;
    }
    let mut val_end = val_start;
    while val_end < bytes.len() && !is_value_delimiter(bytes[val_end]) {
        val_end += 1;
    }
    (val_end > val_start).then_some((val_start, val_end))
}

fn is_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'/' | b'=' | b'-')
}

fn strip_long_key_runs(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if is_key_char(bytes[i]) {
            let mut end = i;
            while end < bytes.len() && is_key_char(bytes[end]) {
                end += 1;
            }
            if end - i >= 32 {
                out.push_str("[redacted]");
            } else {
                out.push_str(&input[i..end]);
            }
            i = end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Remove one complete SSE frame from a byte buffer. Keeping the bytes until
/// the delimiter arrives prevents arbitrary HTTP chunk boundaries from
/// splitting a UTF-8 code point before it can be decoded.
fn take_sse_frame(buffer: &mut Vec<u8>) -> Option<String> {
    let index = buffer.windows(2).position(|window| window == b"\n\n")?;
    let frame = buffer.drain(..index).collect::<Vec<_>>();
    buffer.drain(..2);
    Some(String::from_utf8_lossy(&frame).into_owned())
}

/// One entry from `GET /v1/models` — the daemon's model registry plus the
/// readiness stamp (is the provider's credential visible to the daemon?).
/// `ready` defaults to true so a pre-readiness daemon still yields a fully
/// selectable menu instead of an all-grey one.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ModelEntry {
    #[serde(default)]
    pub tier: Option<ModelTier>,
    pub id: String,
    pub provider: String,
    pub label: String,
    #[serde(default = "bool_true")]
    pub ready: bool,
    /// Effort levels this model's wire encoder actually distinguishes, from
    /// the daemon's authoritative catalog. Empty = the route sends no effort
    /// parameter, so clients render no thinking control. Older daemons omit
    /// the field and deserialize to empty.
    #[serde(default)]
    pub effort_levels: Vec<String>,
    /// Picker group heading from the daemon's `picker` (`Claude`, `Local`, …).
    /// Empty for entries read from `routes`/`models`; the provider id heads
    /// those instead.
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub local: Option<LocalState>,
    /// Only on hosted models. Older daemons omit it.
    #[serde(default)]
    pub facts: Option<HostedFacts>,
}

/// What the picker shows of the daemon's facts about a hosted model.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct HostedFacts {
    pub context_window: u64,
    #[serde(default)]
    pub price: Option<Price>,
}

/// US dollars per million tokens on the provider's API.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    Featured,
    Legacy,
    Internal,
    #[serde(other)]
    Standard,
}

/// Local serving metadata is optional even when the endpoint is known.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct LocalState {
    #[serde(default)]
    pub loaded: Option<bool>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default)]
    #[allow(dead_code)] // Carried by the picker payload for endpoint and expiry context.
    pub expires_at: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    /// What a gateway lists.
    #[serde(default)]
    pub price: Option<Price>,
}

/// One heading of the daemon's `picker`: the models of one provider (or all
/// local models) that can run on this daemon, newest first.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PickerGroup {
    pub group: String,
    #[serde(default)]
    pub models: Vec<ModelEntry>,
}

impl ModelEntry {
    pub fn visible_by_default(&self) -> bool {
        self.ready
            && match self.local.as_ref().and_then(|local| local.loaded) {
                Some(loaded) => loaded,
                None => !matches!(self.tier, Some(ModelTier::Legacy | ModelTier::Internal)),
            }
    }

    /// Whether the daemon catalog offers this effort level for this exact
    /// route. Canonical names only — the catalog never emits the slash
    /// command's aliases.
    pub fn offers_thinking_level(&self, level: ThinkingLevel) -> bool {
        self.effort_levels.iter().any(|name| name == level.as_str())
    }
}

fn bool_true() -> bool {
    true
}

/// The daemon's currently-selected global model.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct CurrentModel {
    pub model: String,
    #[serde(default)]
    pub route: Option<String>,
}

/// Response shape of `GET /v1/models`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ModelsResponse {
    pub current: CurrentModel,
    #[serde(default)]
    pub models: Vec<ModelEntry>,
    #[serde(default)]
    pub routes: Option<Vec<ModelEntry>>,
    /// The daemon-built picker: only routes that can run, grouped, one entry
    /// per model. Older daemons omit it and the full `routes` list is shown;
    /// a present empty picker (everything hidden) stays empty.
    #[serde(default)]
    pub picker: Option<Vec<PickerGroup>>,
    #[serde(default)]
    pub pull_peers: Option<Vec<String>>,
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum ModelPullStatus {
    Pulling {
        completed_bytes: u64,
        total_bytes: u64,
        /// The model whose download runs first.
        #[serde(default)]
        waits_behind: Option<String>,
    },
    Creating {
        context_tokens: Option<u32>,
    },
    Done {
        tools: Option<bool>,
        warning: Option<serde::de::IgnoredAny>,
    },
    Failed {
        context_tokens: Option<u32>,
        #[serde(default)]
        error: Option<String>,
    },
}

impl ModelsResponse {
    pub fn into_choices(self) -> (String, Vec<ModelEntry>) {
        if let Some(groups) = self.picker {
            let entries = groups
                .into_iter()
                .flat_map(|group| {
                    let name = group.group;
                    group.models.into_iter().map(move |mut entry| {
                        entry.group = name.clone();
                        entry
                    })
                })
                .collect();
            return (self.current.route.unwrap_or(self.current.model), entries);
        }
        match self.routes {
            Some(routes) => (self.current.route.unwrap_or(self.current.model), routes),
            None => (self.current.model, self.models),
        }
    }
}
/// Authoritative model pin for one daemon-owned session.
#[derive(Debug, Clone)]
pub struct SessionConfigResponse {
    pub session_id: AgentSessionId,
    pub model: String,
    pub config_revision: u64,
}

/// Authoritative title returned by the daemon after `PATCH /v1/agent/sessions/{id}/config`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct SessionTitleResponse {
    pub session_id: AgentSessionId,
    pub title: String,
}

async fn read_undo_answer<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<T, String> {
    // The first copy of a large project takes a while.
    let answer = request.timeout(Duration::from_secs(180)).send().await;
    let answer = answer.map_err(|_| "could not reach daemon".to_string())?;
    let accepted = answer.status().is_success();
    let body = answer.text().await;
    let body = body.map_err(|_| "could not read the daemon's answer".to_string())?;
    if !accepted {
        let too_old = || "this daemon does not support /rewind yet; update and restart it".into();
        return Err(rejection_reason(&body).unwrap_or_else(too_old));
    }
    serde_json::from_str(&body).map_err(|_| "the daemon's answer was not understood".into())
}

/// The daemon's stated reason in a rejected request's JSON body (`error`),
/// bounded so a long "valid ids" listing cannot flood the transcript notice.
fn rejection_reason(body: &str) -> Option<String> {
    once::stated_reason(body).map(bounded_reason)
}

fn bounded_reason(reason: String) -> String {
    const MAX_CHARS: usize = 240;
    match reason.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", &reason[..end]),
        None => reason,
    }
}

/// What a refused turn means here.
fn refused_turn(status: reqwest::StatusCode, reason: Option<String>) -> TurnSubmitError {
    use reqwest::StatusCode;
    if status == StatusCode::CONFLICT && reason.as_deref() == Some(SESSION_ACTIVE_OPERATION) {
        return TurnSubmitError::SessionBusy;
    }
    TurnSubmitError::Rejected(match (status, reason) {
        (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, _) => {
            "turn authorization was rejected".into()
        }
        (StatusCode::TOO_MANY_REQUESTS, _) => "too many concurrent turns; try again shortly".into(),
        (StatusCode::CONFLICT, _) => "turn conflicted with current session state".into(),
        (_, Some(reason)) => {
            let reason = bounded_reason(reason);
            format!("{}{reason}", super::errfmt::DAEMON_REASON_PREFIX)
        }
        (StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY, None) => {
            "turn request was rejected".into()
        }
        _ => format!("turn rejected ({})", status.as_u16()),
    })
}

/// How many messages a chat opens with, and reads back at a time.
const SESSION_PAGE: &str = "200";
const UNREADABLE: &str = "could not read the daemon's answer";

fn too_old(command: &str) -> String {
    format!("this daemon does not support {command} yet; update and restart it")
}

/// Preserve explicit daemon provider authority; bare input uses catalog aliases.
/// Custom ids (including multi-slash routes like `mesh/hf.co/org/repo:Q4@host`
/// or `openrouter/anthropic/claude-...`) and legacy responses remain compatible.
pub fn model_route_id(model: &str, provider: Option<&str>) -> String {
    if let Some(provider) = provider.filter(|p| !p.is_empty() && *p != "fake") {
        let prefix = format!("{provider}/");
        if model.starts_with(&prefix) {
            return model.to_owned();
        }
        return format!("{provider}/{model}");
    }
    if model.contains('/') {
        return model.to_owned();
    }
    ocean_providers::catalog_model(model)
        .map(|m| format!("{}/{}", m.provider, m.id))
        .unwrap_or_else(|| model.to_owned())
}

pub fn model_routes_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if bare_id_names_local_route(a, b) || bare_id_names_local_route(b, a) {
        return true;
    }
    // The daemon answers a pin on an alias or a retired id with the model it means.
    let selected = |id: &str| {
        ocean_providers::catalog_model(id)
            .map_or_else(|| id.to_owned(), |m| format!("{}/{}", m.provider, m.id))
    };
    selected(a) == selected(b)
}

/// Whether `route` is the qualified local route of the bare id `bare`. The
/// catalog has no route for a bare local model id (including HuggingFace
/// `hf.co/org/repo:quant` tags), and the daemon pins one as `<provider>/<id>`
/// on the endpoint that serves it, so the two name the same selection. Hosted
/// catalog ids keep their strict comparison.
fn bare_id_names_local_route(bare: &str, route: &str) -> bool {
    const LOCAL_PROVIDERS: [&str; 4] = ["openai-compatible", "ollama", "llama-cpp", "mesh"];
    ocean_providers::catalog_model(bare).is_none()
        && ocean_providers::catalog_model(route).is_some_and(|known| {
            known.id == bare && LOCAL_PROVIDERS.contains(&known.provider.as_str())
        })
}

impl<'de> serde::Deserialize<'de> for SessionConfigResponse {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Wire {
            session_id: AgentSessionId,
            model: String,
            #[serde(default)]
            provider: Option<String>,
            #[serde(default)]
            config_revision: u64,
        }
        let wire = Wire::deserialize(deserializer)?;
        Ok(Self {
            session_id: wire.session_id,
            model: wire.provider.as_deref().map_or_else(
                || wire.model.clone(),
                |provider| model_route_id(&wire.model, Some(provider)),
            ),
            config_revision: wire.config_revision,
        })
    }
}

#[derive(serde::Serialize)]
struct SessionModelPatch<'a> {
    model: &'a str,
}

#[derive(serde::Serialize)]
struct SessionTitlePatch<'a> {
    title: &'a str,
}

const SESSION_ACTIVE_OPERATION: &str = "session has an active operation; try again shortly";
const SESSION_MODEL_RETRY_DELAY: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 500 });

impl DaemonClient {
    /// Fetch trusted command metadata for the daemon-resolved project root.
    pub async fn project_commands(
        &self,
        cwd: &str,
    ) -> Result<ocean_agent_sdk::ProjectCommandCatalog, String> {
        self.http
            .get(format!("{}/v1/agent/project-commands", self.base))
            .query(&[("cwd", cwd)])
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())
    }

    /// `GET /v1/models` — the registry with per-model readiness, for the
    /// `/models` picker overlay.
    pub async fn models(&self) -> Result<ModelsResponse, String> {
        self.model_catalog(false).await
    }

    pub async fn models_with_pull_peers(&self) -> Result<ModelsResponse, String> {
        self.model_catalog(true).await
    }

    async fn model_catalog(&self, pull_peers: bool) -> Result<ModelsResponse, String> {
        let request = self.http.get(format!("{}/v1/models", self.base));
        let request = if pull_peers {
            request.query(&[("pull_peers", true)])
        } else {
            request
        };
        request
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| "Could not read the model catalog.".to_owned())?
            .json::<ModelsResponse>()
            .await
            .map_err(|_| "The daemon returned an invalid model catalog.".to_owned())
    }

    pub async fn start_model_pull(
        &self,
        endpoint: &str,
        name: &str,
        context: serde_json::Value,
    ) -> Result<uuid::Uuid, String> {
        #[derive(serde::Deserialize)]
        struct Started {
            job: uuid::Uuid,
        }

        let response = self
            .http
            .post(format!("{}/v1/models/pull", self.base))
            .timeout(Duration::from_secs(10))
            .json(&serde_json::json!({ "endpoint": endpoint, "name": name, "context": context }))
            .send()
            .await
            .map_err(|_| "Could not reach the daemon to start the download.")?;
        match response.status() {
            reqwest::StatusCode::ACCEPTED => response
                .json::<Started>()
                .await
                .map(|started| started.job)
                .map_err(|_| "The daemon returned an invalid download job.".into()),
            reqwest::StatusCode::CONFLICT => {
                Err("Too many downloads already wait for this machine.".into())
            }
            reqwest::StatusCode::BAD_REQUEST => {
                Err("Check the model name, context, and Ollama machine.".into())
            }
            reqwest::StatusCode::NOT_FOUND => {
                Err("The daemon could not find this machine or the download route.".into())
            }
            _ => Err("The daemon refused to start the download.".into()),
        }
    }

    /// Send an operator message into a session's open turn. Returns the
    /// daemon's `steer_id` on acceptance. Callers queue the text as a
    /// follow-up turn when steering is unavailable and keep it in the composer
    /// when the daemon refuses it; `Unsupported` means the daemon predates the
    /// steer route. Passing `expected_turn_id` prevents a late request from
    /// being accepted into a successor turn's inbox.
    pub async fn steer_session(
        &self,
        session_id: &str,
        text: &str,
        expected_turn_id: Option<RequestId>,
    ) -> Result<String, SteerError> {
        let response = self
            .http
            .post(format!(
                "{}/v1/agent/sessions/{}/steer",
                self.base, session_id
            ))
            .timeout(Duration::from_secs(10))
            .json(&steer_request_body(text, expected_turn_id))
            .send()
            .await
            .map_err(|_| SteerError::Transport)?;
        let status = response.status();
        let body = response.text().await.map_err(|_| SteerError::Transport)?;
        classify_steer_response(status, &body)
    }

    pub async fn model_pull_status(&self, job: uuid::Uuid) -> Result<ModelPullStatus, String> {
        self.http
            .get(format!("{}/v1/models/pull/{}", self.base, job.simple()))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map_err(|_| "Could not read download progress from the daemon.".to_owned())?
            .json()
            .await
            .map_err(|_| "The daemon returned invalid download progress.".to_owned())
    }

    /// Stop a download. Whoever polls it learns how that went.
    pub async fn cancel_model_pull(&self, job: uuid::Uuid) {
        let path = format!("{}/v1/models/pull/{}", self.base, job.simple());
        let request = self.http.delete(path).timeout(Duration::from_secs(10));
        if let Err(error) = request.send().await {
            tracing::warn!(%error, "could not cancel a model download");
        }
    }

    /// Preloading uses the owner's key.
    pub async fn load_model(&self, route: &str) -> Result<(), String> {
        let body = serde_json::json!({ "route": route });
        let limit = Duration::from_secs(20);
        let response = self
            .owner(Method::POST, "/v1/models/load", Some(&body), limit)
            .await
            .map_err(|error| match error {
                OwnerError::Elsewhere => "Loading requires a local Ocean daemon.",
                OwnerError::NoKey => "Could not read the local Ocean operator key.",
                _ => "Could not reach the daemon to load the model.",
            })?;

        use reqwest::StatusCode;
        // The conflict body can include endpoint-controlled names. Map status
        // codes to plain messages without copying arbitrary response bodies.
        let reason = match response.status() {
            StatusCode::ACCEPTED => return Ok(()),
            StatusCode::BAD_REQUEST => "Loading is only supported for Ollama models.",
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                "The daemon refused the operator key."
            }
            StatusCode::NOT_FOUND => "The model or load endpoint was not found.",
            StatusCode::CONFLICT => "This endpoint is already loading a model.",
            StatusCode::SERVICE_UNAVAILABLE => "The daemon could not authorize the model load.",
            StatusCode::BAD_GATEWAY => "The daemon could not read the Ollama model listing.",
            _ => "The daemon rejected the model load request.",
        };
        Err(reason.to_owned())
    }

    /// Read the model actually pinned to a session. The TUI never infers this
    /// from the daemon-wide `/v1/models.current` fallback.
    pub async fn session_config(
        &self,
        session_id: AgentSessionId,
    ) -> Result<SessionConfigResponse, String> {
        self.http
            .get(format!(
                "{}/v1/agent/sessions/{session_id}/config",
                self.base
            ))
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map_err(|error| error.to_string())?
            .json::<SessionConfigResponse>()
            .await
            .map_err(|error| error.to_string())
    }

    /// Send what `command` asks of the daemon and take the value at `pointer`
    /// out of the answer. An older daemon lacks the route or the value.
    async fn ask<T: serde::de::DeserializeOwned>(
        &self,
        command: &str,
        request: reqwest::RequestBuilder,
        pointer: &str,
    ) -> Result<T, String> {
        let (status, body) = Self::answer(request).await?;
        if !status.is_success() {
            return Err(match rejection_reason(&body) {
                Some(reason) => reason,
                None if status == reqwest::StatusCode::NOT_FOUND => too_old(command),
                None => format!("the daemon answered {status}"),
            });
        }
        let mut answer: serde_json::Value = serde_json::from_str(&body).map_err(|_| UNREADABLE)?;
        let value = answer
            .pointer_mut(pointer)
            .ok_or_else(|| too_old(command))?;
        serde_json::from_value(value.take()).map_err(|_| UNREADABLE.into())
    }

    /// Whatever the daemon answers, or why it does not.
    async fn answer(
        request: reqwest::RequestBuilder,
    ) -> Result<(reqwest::StatusCode, String), String> {
        let response = request
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    "the daemon took too long to answer"
                } else {
                    "could not reach daemon"
                }
            })?;
        let status = response.status();
        let body = response.text().await.map_err(|_| UNREADABLE)?;
        Ok((status, body))
    }

    /// `GET /v1/extensions`, for the `/extensions` panel.
    pub async fn extensions(&self) -> Result<Vec<ListedExtension>, String> {
        let request = self.http.get(format!("{}/v1/extensions", self.base));
        let (status, body) = Self::answer(request).await?;
        read_extensions(status.as_u16(), &body).map_err(str::to_string)
    }

    /// Read the session goal, or change it, and return it as the daemon now has
    /// it. A change while a turn runs is refused by the daemon, not retried.
    pub async fn session_goal(
        &self,
        session_id: AgentSessionId,
        update: Option<&SessionGoalUpdate>,
    ) -> Result<Option<SessionGoal>, String> {
        let url = format!("{}/v1/agent/sessions/{session_id}/config", self.base);
        let request = match update {
            Some(update) => self
                .http
                .patch(url)
                .json(&serde_json::json!({ "goal": update })),
            None => self.http.get(url),
        };
        self.ask("/goal", request, "/goal")
            .await
            .map_err(|error| match error.as_str() {
                // What an older daemon says of a key it does not know.
                "invalid_request" => too_old("/goal"),
                SESSION_ACTIVE_OPERATION => {
                    "the session is busy; try again when the turn ends".into()
                }
                _ => error,
            })
    }

    /// `GET /v1/sessions/{id}`: what filled the model's window at the session's
    /// latest answer, if that was measured.
    pub async fn session_context(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<ContextBreakdown>, String> {
        let request = self
            .http
            .get(format!("{}/v1/sessions/{session_id}", self.base))
            .query(&[("limit", 1)]);
        self.ask("/context", request, "/session/context").await
    }

    /// `GET /v1/sessions/{id}/diff`: what the session changed in its folder.
    pub async fn session_diff(&self, session_id: AgentSessionId) -> Result<SessionDiff, String> {
        let url = format!("{}/v1/sessions/{session_id}/diff", self.base);
        self.ask("/diff", self.http.get(url), "/diff").await
    }

    /// `GET /v1/usage`: what the requests since `since_ms` used, all of them or those of
    /// one session.
    pub async fn usage(
        &self,
        by: UsageBy,
        since_ms: i64,
        session: Option<AgentSessionId>,
    ) -> Result<UsageReport, String> {
        let request = self
            .http
            .get(format!("{}/v1/usage", self.base))
            .query(&[("by", by)])
            .query(&[("since", since_ms)])
            .query(&session.map(|id| [("session", id.to_string())]));
        self.ask("/spend", request, "/usage").await
    }

    /// `GET /v1/limits`: what is left of each login's limits.
    pub async fn limits(&self) -> Result<Vec<LoginLimits>, String> {
        let request = self.http.get(format!("{}/v1/limits", self.base));
        self.ask("/spend", request, "/limits").await
    }

    /// `GET /v1/status`, for the `/status` panel.
    pub async fn status(&self) -> Result<DaemonStatus, String> {
        let request = self.http.get(format!("{}/v1/status", self.base));
        self.ask("/status", request, "").await
    }

    /// `GET /v1/jobs`: the commands that a chat runs or had in the background, and what
    /// it waits for.
    pub async fn jobs(&self, session_id: AgentSessionId) -> Result<Vec<Job>, String> {
        let request = self
            .http
            .get(format!("{}/v1/jobs", self.base))
            .query(&[("session_id", session_id.to_string())]);
        self.ask("/jobs", request, "/jobs").await
    }

    /// Stop one job, or everything that a chat without a running turn still has.
    /// Returns what to tell the person.
    pub async fn stop_jobs(
        &self,
        session_id: AgentSessionId,
        number: Option<i64>,
    ) -> Result<String, String> {
        if let Some(number) = number {
            let request = self
                .http
                .post(format!("{}/v1/jobs/{number}/stop", self.base));
            let state: String = self.ask("/jobs", request, "/job/state").await?;
            return Ok(match state.as_str() {
                "running" => format!("job {number} has been told to stop"),
                state => format!("job {number}: {state}"),
            });
        }
        let request = self
            .http
            .post(format!("{}/v1/messages/cancel", self.base))
            .json(&serde_json::json!({ "session_id": session_id }));
        let stopped: Vec<serde_json::Value> = self.ask("/stop", request, "/messages").await?;
        Ok(match stopped.len() {
            0 => "nothing is running".into(),
            1 => "stopped 1 command in the background".into(),
            many => format!("stopped {many} commands in the background"),
        })
    }

    /// `GET /v1/agent/rules`: what a turn in `cwd` loads.
    pub async fn rules(&self, cwd: &str) -> Result<FolderRules, String> {
        let request = self
            .http
            .get(format!("{}/v1/agent/rules", self.base))
            .query(&[("cwd", cwd), ("client_type", "tui")]);
        self.ask("/rules", request, "").await
    }

    /// `POST /v1/sessions/{id}/handoff`: write a handover of the session.
    pub async fn write_handoff(
        &self,
        session_id: AgentSessionId,
        note: Option<String>,
    ) -> Result<HandoffFile, String> {
        let request = self
            .http
            .post(format!("{}/v1/sessions/{session_id}/handoff", self.base))
            .json(&HandoffRequest { note });
        self.ask("/handoff", request, "/handoff").await
    }

    /// `GET /v1/agent/handoff`: the newest handover in the workspace of `cwd`.
    pub async fn latest_handoff(&self, cwd: &str) -> Result<Option<HandoffFile>, String> {
        let request = self
            .http
            .get(format!("{}/v1/agent/handoff", self.base))
            .query(&[("cwd", cwd)]);
        self.ask("/handoff", request, "/handoff").await
    }

    /// What the turns of a session changed in its project.
    pub async fn session_changes(
        &self,
        session_id: AgentSessionId,
    ) -> Result<SessionChanges, String> {
        let url = format!("{}/v1/sessions/{session_id}/changes", self.base);
        read_undo_answer(self.http.get(url)).await
    }

    /// Plan to take turns back, or carry out the plan whose digest `request` has.
    pub async fn undo_turns(
        &self,
        session_id: AgentSessionId,
        request: &UndoRequest,
    ) -> Result<UndoPlan, String> {
        let url = format!("{}/v1/sessions/{session_id}/undo", self.base);
        read_undo_answer(self.http.post(url).json(request)).await
    }

    /// Persist a title on the daemon-owned session and return the authoritative
    /// persisted title (normalized/truncated by the daemon).
    pub async fn set_session_title(
        &self,
        session_id: AgentSessionId,
        title: &str,
    ) -> Result<SessionTitleResponse, String> {
        let response = self
            .http
            .patch(format!(
                "{}/v1/agent/sessions/{session_id}/config",
                self.base
            ))
            .json(&SessionTitlePatch { title })
            .send()
            .await
            .map_err(|_| "could not reach daemon".to_string())?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|_| "invalid session title response".to_string())?;
        if !status.is_success() {
            return Err(
                rejection_reason(&body).unwrap_or_else(|| "daemon rejected session title".into())
            );
        }
        let decoded: SessionTitleResponse = serde_json::from_str(&body)
            .map_err(|_| "invalid session title response".to_string())?;
        if decoded.session_id != session_id {
            return Err("daemon returned mismatched session id".into());
        }
        if decoded.title.trim().is_empty() {
            return Err("daemon returned empty session title".into());
        }
        Ok(decoded)
    }

    /// Persist a title once the daemon's session operation lease is idle,
    /// retrying 409 active-operation conflicts so a rename is not lost.
    pub async fn set_session_title_when_idle(
        &self,
        session_id: AgentSessionId,
        title: &str,
        mut on_wait: impl FnMut(),
    ) -> Result<SessionTitleResponse, String> {
        let mut announced_wait = false;
        loop {
            match self.set_session_title(session_id, title).await {
                Err(error) if error == SESSION_ACTIVE_OPERATION => {
                    if !announced_wait {
                        announced_wait = true;
                        on_wait();
                    }
                    tokio::time::sleep(SESSION_MODEL_RETRY_DELAY).await;
                }
                result => return result,
            }
        }
    }

    /// Persist a model selection on the daemon-owned session and return the
    /// authoritative catalog-resolved model/provider pair.
    pub async fn set_session_model(
        &self,
        session_id: AgentSessionId,
        model: &str,
    ) -> Result<SessionConfigResponse, String> {
        let response = self
            .http
            .patch(format!(
                "{}/v1/agent/sessions/{session_id}/config",
                self.base
            ))
            .json(&SessionModelPatch { model })
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        let payload = response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("invalid session model response: {error}"))?;
        if !status.is_success() {
            return Err(payload
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("daemon rejected session model")
                .to_string());
        }
        serde_json::from_value(payload)
            .map_err(|error| format!("invalid session model response: {error}"))
    }

    /// Persist a model as soon as the daemon-owned session operation lease is
    /// idle. A running turn legitimately makes PATCH return 409; treating that
    /// as a terminal save failure made the picker snap back to the old model.
    /// The caller owns/aborts this future when a newer pick or session binding
    /// supersedes it, so only the latest generation may release queued work.
    pub async fn set_session_model_when_idle(
        &self,
        session_id: AgentSessionId,
        model: &str,
        mut on_wait: impl FnMut(),
    ) -> Result<SessionConfigResponse, String> {
        let mut announced_wait = false;
        loop {
            match self.set_session_model(session_id, model).await {
                Err(error) if error == SESSION_ACTIVE_OPERATION => {
                    if !announced_wait {
                        announced_wait = true;
                        on_wait();
                    }
                    tokio::time::sleep(SESSION_MODEL_RETRY_DELAY).await;
                }
                result => return result,
            }
        }
    }

    /// `POST /v1/voice/stt` — daemon-owned xAI batch transcription. The TUI
    /// sends a bounded WAV and never handles provider credentials itself.
    pub async fn transcribe_voice(&self, wav: Vec<u8>) -> Result<String, String> {
        let response = self
            .http
            .post(format!("{}/v1/voice/stt", self.base))
            .header(reqwest::header::CONTENT_TYPE, "audio/wav")
            .body(wav)
            .send()
            .await
            .map_err(|error| format!("dictation could not reach the daemon: {error}"))?;
        let status = response.status();
        let payload = response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("dictation response was not valid JSON: {error}"))?;
        if !status.is_success() {
            return Err(payload
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("dictation transcription failed")
                .to_string());
        }
        let text = payload
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            Err("didn't catch that".into())
        } else {
            Ok(text)
        }
    }

    /// `GET /v1/lsp?cwd=<workspace>` — language servers relevant to the
    /// workspace + their install/ready state, for the `/lsp` panel.
    pub async fn lsp(&self, cwd: &str) -> Result<Vec<LspServer>, String> {
        let request = self
            .http
            .get(format!("{}/v1/lsp", self.base))
            .query(&[("cwd", cwd)]);
        self.ask("/lsp", request, "/servers").await
    }

    // ── persistent rooms (board projection surface) ──────────────────────
    //
    // The board view is a projection over a room transcript. These are the
    // only room endpoints the TUI consumes: the roster (`snapshot`), the board
    // that the daemon folds (`board`), the live tail (`events` SSE), and the
    // single existing write path (`messages` POST). There is no board-specific
    // write authority anywhere in this lane.

    pub async fn room_owner(&self) -> Result<RoomOwner, String> {
        self.http
            .get(format!("{}/v1/me", self.base))
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map_err(|error| format!("could not read the daemon room identity: {error}"))?
            .json()
            .await
            .map_err(|error| format!("invalid daemon room identity: {error}"))
    }

    fn room_url(&self, room_key: &str, endpoint: &str) -> Result<reqwest::Url, String> {
        if matches!(room_key.trim(), "" | "." | "..") {
            return Err("invalid room key".into());
        }
        let mut url = reqwest::Url::parse(&self.base).map_err(|error| error.to_string())?;
        url.path_segments_mut()
            .map_err(|_| "invalid daemon URL".to_string())?
            .pop_if_empty()
            .extend(["v1", "rooms", "persistent", room_key, endpoint]);
        Ok(url)
    }

    /// What `/board` opens with. The daemon classifies post authors by exact
    /// id+kind roster match, so the operator joins an open room before any card
    /// op can land; the board comes last and names the message it reaches.
    pub async fn open_room_board(&self, room_key: &str) -> Result<RoomBoard, String> {
        let roster: RoomRoster = self
            .read_room(room_key, "snapshot", &[("tail", "true"), ("limit", "1")])
            .await?;
        if !roster.closed {
            let owner = self.room_owner().await?;
            let joined = roster.participants.iter().any(|participant| {
                participant.id == owner.participant_id
                    && participant.kind == ocean_core::RoomParticipantKind::Human
            });
            if !joined {
                self.join_room(room_key, &owner.participant_id, &owner.display_name)
                    .await?;
            }
        }
        self.read_room(room_key, "board", &[]).await
    }

    /// `GET /v1/rooms/persistent/{key}/{endpoint}`.
    async fn read_room<T: serde::de::DeserializeOwned>(
        &self,
        room_key: &str,
        endpoint: &str,
        query: &[(&str, &str)],
    ) -> Result<T, String> {
        let payload = self
            .http
            .get(self.room_url(room_key, endpoint)?)
            .query(query)
            .send()
            .await
            .map_err(|e| format!("room {endpoint} could not reach the daemon: {e}"))?
            .json::<serde_json::Value>()
            .await
            .map_err(|e| format!("room {endpoint} response was not valid JSON: {e}"))?;
        ok_or_payload_error(&payload)?;
        serde_json::from_value(payload).map_err(|e| format!("invalid room {endpoint}: {e}"))
    }

    /// `POST /v1/rooms/persistent/{key}/participants` — join the roster. The
    /// caller joins only when the snapshot roster lacks the id (join-if-absent);
    /// the daemon classifies post authors by exact id+kind roster match.
    pub async fn join_room(
        &self,
        room_key: &str,
        id: &str,
        display_name: &str,
    ) -> Result<(), String> {
        let payload = self
            .http
            .post(self.room_url(room_key, "participants")?)
            .json(&serde_json::json!({
                "id": id,
                "display_name": display_name,
                "kind": "human",
            }))
            .send()
            .await
            .map_err(|e| format!("room join could not reach the daemon: {e}"))?
            .json::<serde_json::Value>()
            .await
            .map_err(|e| format!("room join response was not valid JSON: {e}"))?;
        ok_or_payload_error(&payload)
    }

    /// `POST /v1/rooms/persistent/{key}/messages` — the only write path. For
    /// card ops the body is the entire encoded `CardEnvelope`; the resulting
    /// card change arrives back over the events SSE tail, never from this
    /// response.
    pub async fn post_room_message(
        &self,
        room_key: &str,
        author_id: &str,
        body: &str,
    ) -> Result<(), String> {
        let payload = self
            .http
            .post(self.room_url(room_key, "messages")?)
            .json(&serde_json::json!({
                "author_id": author_id,
                "author_kind": "human",
                "body": body,
            }))
            .send()
            .await
            .map_err(|e| format!("room post could not reach the daemon: {e}"))?
            .json::<serde_json::Value>()
            .await
            .map_err(|e| format!("room post response was not valid JSON: {e}"))?;
        ok_or_payload_error(&payload)
    }

    /// `POST /v1/rooms/persistent/{key}/outbox/{retry,discard}`. The change of the
    /// outbox arrives over the events tail.
    pub async fn settle_unsent(
        &self,
        room_key: &str,
        client_event_id: &str,
        settle: Settle,
    ) -> Result<(), String> {
        let mut url = self.room_url(room_key, "outbox")?;
        if let Ok(mut path) = url.path_segments_mut() {
            path.push(match settle {
                Settle::Retry => "retry",
                Settle::Discard => "discard",
            });
        }
        let payload = self
            .http
            .post(url)
            .json(&serde_json::json!({ "client_event_id": client_event_id }))
            .send()
            .await
            .map_err(|e| format!("the message could not reach the daemon: {e}"))?
            .json::<serde_json::Value>()
            .await
            .map_err(|e| format!("the answer about the message was not valid JSON: {e}"))?;
        ok_or_payload_error(&payload)
    }

    /// `GET /v1/rooms/persistent/{key}/events?after_seq=` — the room's live
    /// tail. Mirrors [`Self::spawn_event_stream`]: the default total timeout
    /// would silently kill a long-lived SSE body, so the request overrides it;
    /// reconnects resume from `Last-Event-ID` (the daemon replays strictly
    /// after it — no gaps, no duplicates). A `room_access` frame has the messages
    /// that are not sent.
    pub fn spawn_room_event_stream(
        &self,
        room_key: String,
        after_seq: Option<u64>,
        generation: u64,
        actions: mpsc::UnboundedSender<Action>,
    ) -> tokio::task::JoinHandle<()> {
        let http = self.http.clone();
        let url = self.room_url(&room_key, "events").map(|mut url| {
            if let Some(after_seq) = after_seq {
                url.query_pairs_mut()
                    .append_pair("after_seq", &after_seq.to_string());
            }
            url
        });
        tokio::spawn(async move {
            let url = match url {
                Ok(url) => url,
                Err(message) => {
                    let _ = actions.send(Action::BoardOpFailed {
                        generation,
                        message,
                    });
                    return;
                }
            };
            let mut last_event_id: Option<String> = None;
            while !actions.is_closed() {
                let mut req = http
                    .get(url.clone())
                    .timeout(std::time::Duration::from_secs(60 * 60 * 24 * 365));
                if let Some(id) = &last_event_id {
                    req = req.header("Last-Event-ID", id.clone());
                }
                if let Ok(resp) = req.send().await.and_then(|r| r.error_for_status()) {
                    let mut stream = resp.bytes_stream();
                    let mut buf = Vec::new();
                    while let Some(chunk) = stream.next().await {
                        let Ok(bytes) = chunk else { break };
                        buf.extend_from_slice(&bytes);
                        while let Some(idx) = buf.windows(2).position(|bytes| bytes == b"\n\n") {
                            let frame = String::from_utf8_lossy(&buf[..idx]).into_owned();
                            buf.drain(..idx + 2);
                            if let Some(id) = parse_sse_id(&frame) {
                                last_event_id = Some(id);
                            }
                            if let Some(action) = board_action(&frame, generation) {
                                let _ = actions.send(action);
                            }
                        }
                        if buf.len() > 1024 * 1024 || actions.is_closed() {
                            break;
                        }
                    }
                }
                // Dropped (or failed to connect): report the gap honestly, brief
                // backoff, then resubscribe from the last seen seq.
                let _ = actions.send(Action::BoardStreamGap { generation });
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        })
    }
}

/// What one frame of a room's events means for its board.
fn board_action(frame: &str, generation: u64) -> Option<Action> {
    match parse_sse_event(frame)? {
        "room_message" => Some(Action::BoardRoomMessage {
            generation,
            message: Box::new(parse_sse_data(frame)?),
        }),
        "room_access" => Some(Action::BoardUnsent {
            generation,
            items: parse_sse_data::<ocean_core::RoomAccessProjection>(frame)?.outbox,
        }),
        _ => None,
    }
}

#[derive(serde::Deserialize)]
pub struct RoomOwner {
    pub participant_id: String,
    pub display_name: String,
}

/// The pieces of `GET .../snapshot` that say who is in the room.
#[derive(serde::Deserialize)]
struct RoomRoster {
    closed: bool,
    participants: Vec<ocean_core::RoomParticipant>,
}

/// `GET .../board`.
#[derive(serde::Deserialize)]
pub struct RoomBoard {
    pub board: ocean_board::Board,
    /// The room's newest message in this board, where the events tail resumes.
    /// `None` reads the room from its start, as an empty one is read.
    pub last_seq: Option<u64>,
}

/// Room endpoints answer errors as `{ "ok": false, "error": ... }` with a
/// non-2xx status; treat a missing/false `ok` as the failure it is.
fn ok_or_payload_error(payload: &serde_json::Value) -> Result<(), String> {
    if payload["ok"].as_bool().unwrap_or(false) {
        Ok(())
    } else {
        Err(payload["error"]
            .as_str()
            .unwrap_or("the daemon rejected the room request")
            .to_string())
    }
}

/// One command or wait from `GET /v1/jobs`, for the `/jobs` panel.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Job {
    pub job: i64,
    pub command: String,
    pub state: String,
    pub exit: Option<i32>,
    /// Whether it goes on, or went on, after its call.
    pub background: bool,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    /// Set when it is no command: the chat waits for something.
    pub wait: Option<JobWait>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct JobWait {
    pub until_ms: i64,
}

/// One language server from `GET /v1/lsp`, for the `/lsp` panel.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct LspServer {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub ready: bool,
}

/// Pull the `id:` line out of one SSE frame (for Last-Event-ID replay).
fn parse_sse_id(frame: &str) -> Option<String> {
    frame.lines().find_map(|l| {
        l.strip_prefix("id:")
            .map(|rest| rest.trim().to_string())
            .filter(|s| !s.is_empty())
    })
}

fn parse_sse_event(frame: &str) -> Option<&str> {
    frame.lines().find_map(|line| {
        line.strip_prefix("event:")
            .map(str::trim)
            .filter(|event| !event.is_empty())
    })
}

enum GlobalEventFrame {
    Event(Box<EventEnvelope>),
    Lagged,
    Ignore,
}

fn parse_global_event_frame(frame: &str, last_event_id: &mut Option<String>) -> GlobalEventFrame {
    if let Some(id) = parse_sse_id(frame) {
        *last_event_id = Some(id);
    }
    if let Some(env) = parse_sse_data(frame) {
        GlobalEventFrame::Event(Box::new(env))
    } else if parse_sse_event(frame) == Some("error") {
        // The daemon's transport error has no envelope and leaves SSE open.
        GlobalEventFrame::Lagged
    } else {
        GlobalEventFrame::Ignore
    }
}

enum ObservatoryFrame {
    KeepAlive,
    Event(Box<ObservatoryEventEnvelope>),
    Rebaseline,
}

fn parse_observatory_frame(frame: &str) -> ObservatoryFrame {
    if matches!(parse_sse_event(frame), Some("reset" | "error")) {
        return ObservatoryFrame::Rebaseline;
    }
    // Keepalive/comment frames carry no data. Any data frame on this typed
    // stream that fails schema decoding is a continuity break: rebaseline now
    // rather than waiting for a later cursor gap to expose it.
    if !frame.lines().any(|line| line.starts_with("data:")) {
        return ObservatoryFrame::KeepAlive;
    }
    parse_sse_data::<ObservatoryEventEnvelope>(frame)
        .map(Box::new)
        .map(ObservatoryFrame::Event)
        .unwrap_or(ObservatoryFrame::Rebaseline)
}

/// Decode one SSE frame's `data:` payload as `T`.
fn parse_sse_data<T: serde::de::DeserializeOwned>(frame: &str) -> Option<T> {
    let mut data = String::new();
    for line in frame.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            data.push_str(rest.trim_start());
        }
    }
    if data.is_empty() {
        return None;
    }
    serde_json::from_str::<T>(&data).ok()
}

/// Pull the `data:` payload(s) out of one SSE frame and decode the JSON
/// `AgentTurnEvent`. Ignores `id:`/`event:`/comment lines.
/// Why a mid-turn steer did not land. Variants carry no daemon text, so
/// callers can log them without leaking response bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerError {
    /// The daemon has no steer route (404), so the message should queue as a
    /// new turn instead.
    Unsupported,
    /// The session has no open turn to receive the message (409).
    NoActiveTurn,
    /// The turn's steering inbox is full (429).
    Full,
    /// The message exceeds the daemon's steer size limit (413).
    TooLong,
    /// The daemon refused the message (400) or answered with another status.
    Rejected,
    /// The request never completed, or the daemon's acceptance was unreadable.
    Transport,
}

fn steer_request_body(text: &str, expected_turn_id: Option<RequestId>) -> serde_json::Value {
    let mut body = serde_json::json!({ "text": text });
    if let Some(turn_id) = expected_turn_id {
        body["expected_turn_id"] = serde_json::json!(turn_id);
    }
    body
}

/// Map a steer response to its `steer_id` or a typed refusal. Pure so the
/// status and body contract is testable without a daemon.
pub(crate) fn classify_steer_response(
    status: reqwest::StatusCode,
    body: &str,
) -> Result<String, SteerError> {
    let json: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let error = json
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(serde_json::Value::as_str);
    match status {
        reqwest::StatusCode::ACCEPTED => json
            .as_ref()
            .and_then(|value| value.get("steer_id"))
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or(SteerError::Transport),
        reqwest::StatusCode::NOT_FOUND => Err(SteerError::Unsupported),
        reqwest::StatusCode::CONFLICT if error == Some("no_active_turn") => {
            Err(SteerError::NoActiveTurn)
        }
        reqwest::StatusCode::TOO_MANY_REQUESTS if error == Some("steering_full") => {
            Err(SteerError::Full)
        }
        reqwest::StatusCode::PAYLOAD_TOO_LARGE => Err(SteerError::TooLong),
        _ => Err(SteerError::Rejected),
    }
}

fn parse_sse_frame(frame: &str) -> Option<AgentTurnEvent> {
    let mut data = String::new();
    for line in frame.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            data.push_str(rest.trim_start());
        }
    }
    if data.is_empty() {
        return None;
    }
    serde_json::from_str::<AgentTurnEvent>(&data).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_bottom_row_counts_what_needs_the_owner() {
        let said = |extra: serde_json::Value| {
            let mut health = serde_json::json!({
                "ok": true, "service": "ocean-daemon", "version": "0.1.0", "backend": "test",
            });
            let fields = health.as_object_mut().unwrap();
            fields.extend(extra.as_object().unwrap().clone());
            serde_json::from_value::<DaemonHealth>(health)
                .unwrap()
                .needs_owner()
        };
        assert_eq!(said(serde_json::json!({})), None);
        let nothing = serde_json::json!({"problems": [], "settings_problems": []});
        assert_eq!(said(nothing), None);
        let one = serde_json::json!({"problems": ["disk-low"]});
        assert_eq!(said(one).as_deref(), Some("1 problem, /status"));
        let mistake = serde_json::json!({"section": "titles", "line": 5, "reason": "x"});
        let two = serde_json::json!({"problems": ["disk-low"], "settings_problems": [mistake]});
        assert_eq!(said(two).as_deref(), Some("2 problems, /status"));
    }

    #[test]
    fn steer_accepted_returns_the_daemon_steer_id() {
        let body = r#"{"ok":true,"steer_id":"steer-1"}"#;
        assert_eq!(
            classify_steer_response(reqwest::StatusCode::ACCEPTED, body),
            Ok("steer-1".to_string())
        );
    }

    #[test]
    fn steer_accepted_without_a_usable_id_is_transport() {
        for body in ["", "not json", r#"{"ok":true}"#, r#"{"steer_id":""}"#] {
            assert_eq!(
                classify_steer_response(reqwest::StatusCode::ACCEPTED, body),
                Err(SteerError::Transport),
                "body {body:?}"
            );
        }
    }

    #[test]
    fn steer_not_found_is_unsupported_for_an_older_daemon() {
        assert_eq!(
            classify_steer_response(reqwest::StatusCode::NOT_FOUND, ""),
            Err(SteerError::Unsupported)
        );
        assert_eq!(
            classify_steer_response(reqwest::StatusCode::NOT_FOUND, r#"{"error":"x"}"#),
            Err(SteerError::Unsupported)
        );
    }

    #[test]
    fn steer_conflict_no_active_turn_is_classified() {
        let body = r#"{"ok":false,"error":"no_active_turn"}"#;
        assert_eq!(
            classify_steer_response(reqwest::StatusCode::CONFLICT, body),
            Err(SteerError::NoActiveTurn)
        );
        assert_eq!(
            classify_steer_response(reqwest::StatusCode::CONFLICT, r#"{"error":"other"}"#),
            Err(SteerError::Rejected)
        );
    }

    #[test]
    fn steer_too_many_requests_steering_full_is_full() {
        let body = r#"{"ok":false,"error":"steering_full"}"#;
        assert_eq!(
            classify_steer_response(reqwest::StatusCode::TOO_MANY_REQUESTS, body),
            Err(SteerError::Full)
        );
        assert_eq!(
            classify_steer_response(reqwest::StatusCode::TOO_MANY_REQUESTS, ""),
            Err(SteerError::Rejected)
        );
    }

    #[test]
    fn steer_payload_too_large_is_too_long() {
        assert_eq!(
            classify_steer_response(reqwest::StatusCode::PAYLOAD_TOO_LARGE, ""),
            Err(SteerError::TooLong)
        );
    }

    #[test]
    fn steer_bad_request_is_rejected() {
        let body = r#"{"ok":false,"error":"text must not be empty"}"#;
        assert_eq!(
            classify_steer_response(reqwest::StatusCode::BAD_REQUEST, body),
            Err(SteerError::Rejected)
        );
    }

    #[test]
    fn steer_request_body_includes_expected_turn_id_only_when_known() {
        assert_eq!(
            steer_request_body("use tabs", None),
            serde_json::json!({ "text": "use tabs" })
        );
        let turn_id = RequestId::new_v4();
        assert_eq!(
            steer_request_body("use tabs", Some(turn_id)),
            serde_json::json!({ "text": "use tabs", "expected_turn_id": turn_id })
        );
    }

    #[tokio::test]
    async fn steer_unreachable_daemon_is_transport() {
        let client = DaemonClient::new("http://127.0.0.1:1").expect("client");
        assert_eq!(
            client.steer_session("session-1", "use tabs", None).await,
            Err(SteerError::Transport)
        );
    }

    #[test]
    fn a_board_hears_of_messages_and_of_what_is_not_sent() {
        let access = r#"{"state":"live","outbox":[{"client_event_id":"a","source_id":"s",
            "source_sequence":1,"author_member_id":"ann","event_type":"message",
            "payload":{"body":"hi"},"mention_member_ids":[],"state":"failed"}]}"#
            .replace('\n', "");
        let action = board_action(&format!("event: room_access\ndata: {access}"), 7);
        assert!(matches!(
            action,
            Some(Action::BoardUnsent { generation: 7, items }) if items[0].client_event_id == "a"
        ));
        let sent = board_action("event: room_access\ndata: {\"state\":\"live\"}", 7);
        assert!(matches!(sent, Some(Action::BoardUnsent { items, .. }) if items.is_empty()));
        assert!(board_action("event: room_agent_run\ndata: {}", 7).is_none());
    }

    #[test]
    fn room_url_rejects_empty_whitespace_and_dot_segments() {
        let client = DaemonClient::new("http://127.0.0.1:1").expect("client");
        for key in ["", "  ", ".", "..", "  ..  "] {
            assert_eq!(
                client.room_url(key, "snapshot").expect_err("invalid key"),
                "invalid room key",
                "room key {key:?}"
            );
        }
    }

    #[test]
    fn room_url_builds_snapshot_path_with_trailing_slash_base() {
        let client = DaemonClient::new("http://127.0.0.1:1/").expect("client");
        let url = client.room_url("ops", "snapshot").expect("room URL");
        assert_eq!(url.path(), "/v1/rooms/persistent/ops/snapshot");
    }

    #[test]
    fn room_url_encodes_reserved_characters_in_room_key() {
        let client = DaemonClient::new("http://127.0.0.1:1").expect("client");
        let events = client.room_url("a/b", "events").expect("room URL");
        assert_eq!(events.path(), "/v1/rooms/persistent/a%2Fb/events");

        let messages = client.room_url("a?b#c", "messages").expect("room URL");
        assert_eq!(messages.path(), "/v1/rooms/persistent/a%3Fb%23c/messages");
        assert_eq!(messages.query(), None);
        assert_eq!(messages.fragment(), None);
    }

    #[test]
    fn global_permission_stream_resumes_from_last_frame_id() {
        let client = DaemonClient::new("http://127.0.0.1:4780").expect("client");
        let initial = client
            .global_event_request(None)
            .build()
            .expect("initial request");
        assert!(!initial.headers().contains_key("last-event-id"));

        let mut last_event_id = None;
        let id = uuid::Uuid::from_u128(308);
        // An id-only frame still advances the SSE cursor.
        assert!(matches!(
            parse_global_event_frame(&format!("id: {id}"), &mut last_event_id),
            GlobalEventFrame::Ignore
        ));
        assert!(matches!(
            parse_global_event_frame(": keep-alive", &mut last_event_id),
            GlobalEventFrame::Ignore
        ));
        let reconnect = client
            .global_event_request(last_event_id.as_deref())
            .build()
            .expect("reconnect request");
        assert_eq!(
            reconnect.headers()["last-event-id"].to_str().unwrap(),
            id.to_string()
        );
    }

    #[test]
    fn global_permission_stream_distinguishes_lag_from_request_error() {
        let envelope = EventEnvelope::new(ocean_core::OceanEvent::Error {
            message: "request failed: accès refusé".into(),
        });
        let data = serde_json::to_string(&envelope).unwrap();
        let frames = format!(
            "id: {}\nevent: error\ndata: {data}\n\nevent: error\ndata: {{\"type\":\"error\",\"message\":\"event stream lagged by 1 events\"}}\n\n",
            envelope.id
        );
        // A network chunk may end inside a UTF-8 character in the envelope.
        let (first, second) = frames.as_bytes().split_at(frames.find('è').unwrap() + 1);
        let mut buf = first.to_vec();
        assert!(take_sse_frame(&mut buf).is_none());
        buf.extend_from_slice(second);

        let mut last_event_id = None;
        let event_frame = take_sse_frame(&mut buf).expect("complete request error");
        assert!(matches!(
            parse_global_event_frame(&event_frame, &mut last_event_id),
            GlobalEventFrame::Event(event) if *event == envelope
        ));
        let lag_frame = take_sse_frame(&mut buf).expect("complete lag notice");
        assert!(matches!(
            parse_global_event_frame(&lag_frame, &mut last_event_id),
            GlobalEventFrame::Lagged
        ));
        assert_eq!(last_event_id, Some(envelope.id.to_string()));
        assert!(buf.is_empty());
    }

    #[test]
    fn a_rejected_request_reports_the_daemons_reason_bounded_to_one_line() {
        assert_eq!(
            rejection_reason(r#"{"session_id":"s","cwd":"","error":" unknown model id `x` "}"#)
                .as_deref(),
            Some("unknown model id `x`")
        );
        // No reason, an empty one, or a body that is not JSON: status line only.
        for body in [
            r#"{"session_id":"s","cwd":""}"#,
            r#"{"error":""}"#,
            "",
            "<html>",
        ] {
            assert_eq!(rejection_reason(body), None, "{body}");
        }
        let long = format!(r#"{{"error":"{}"}}"#, "v".repeat(1000));
        let bounded = rejection_reason(&long).unwrap();
        assert_eq!(bounded.chars().count(), 241);
        assert!(bounded.ends_with('…'));
    }

    #[test]
    fn parses_data_frame_ignoring_id_and_comments() {
        // A TurnFinished event framed the way the daemon emits it: an `id:`
        // line, a comment, then the `data:` JSON payload.
        let frame = ": keep-alive\nid: abc-123\ndata: {\"type\":\"turn_started\",\"turn_id\":\"00000000-0000-0000-0000-000000000001\",\"session_id\":\"00000000-0000-0000-0000-000000000002\"}";
        let evt = parse_sse_frame(frame).expect("should decode data payload");
        assert!(matches!(evt, AgentTurnEvent::TurnStarted { .. }));
    }

    #[test]
    fn sse_frame_keeps_split_utf8_bytes_until_frame_is_complete() {
        let mut buffer = b"data: ".to_vec();
        buffer.extend_from_slice(&[0xe2, 0x80]); // first two bytes of em dash
        assert!(take_sse_frame(&mut buffer).is_none());

        buffer.extend_from_slice(&[0x94]); // finish em dash
        buffer.extend_from_slice("┌界".as_bytes());
        buffer.extend_from_slice(b"\n\nnext");
        assert_eq!(take_sse_frame(&mut buffer).as_deref(), Some("data: —┌界"));
        assert_eq!(buffer, b"next");
    }

    #[test]
    fn none_when_no_data_line() {
        assert!(parse_sse_frame(": just a comment\nid: x").is_none());
    }

    #[test]
    fn recognizes_agent_stream_error_event() {
        let frame = "event: error\ndata: {\"error\":\"subscriber lagged\"}";
        assert_eq!(parse_sse_event(frame), Some("error"));
        assert!(parse_sse_frame(frame).is_none());
    }

    #[test]
    fn observatory_frames_rebaseline_on_reset_or_malformed_typed_data() {
        assert!(matches!(
            parse_observatory_frame(": keep-alive"),
            ObservatoryFrame::KeepAlive
        ));
        assert!(matches!(
            parse_observatory_frame("event: reset\ndata: {}"),
            ObservatoryFrame::Rebaseline
        ));
        assert!(matches!(
            parse_observatory_frame("event: message\ndata: {\"schema_version\":1}"),
            ObservatoryFrame::Rebaseline
        ));
    }

    #[test]
    fn models_picker_decodes_route_and_picker_tiers() {
        let response: ModelsResponse = serde_json::from_value(serde_json::json!({
            "current": {"model": "a"},
            "routes": [
                {"id":"a","provider":"p","label":"A","tier":"internal"},
                {"id":"b","provider":"p","label":"B","tier":"future"},
                {"id":"c","provider":"p","label":"C"}
            ],
            "picker": [{"group":"P","models":[
                {"id":"d","provider":"p","label":"D","tier":"legacy"},
                {"id":"e","provider":"p","label":"E","tier":"featured"}
            ]}]
        }))
        .unwrap();
        let routes = response.routes.as_ref().unwrap();
        assert_eq!(routes[0].tier, Some(ModelTier::Internal));
        assert_eq!(routes[1].tier, Some(ModelTier::Standard));
        assert!(routes[1].visible_by_default());
        assert!(routes[2].visible_by_default());
        let (_, picker) = response.into_choices();
        assert_eq!(picker[0].tier, Some(ModelTier::Legacy));
        assert_eq!(picker[1].tier, Some(ModelTier::Featured));
    }

    #[test]
    fn daemon_picker_replaces_the_full_route_list_with_its_groups() {
        let response: ModelsResponse = serde_json::from_value(serde_json::json!({
            "current": {"model": "glm-5.4", "route": "glm/glm-5.4"},
            "models": [],
            "routes": [
                {"id":"glm/glm-5.4","provider":"glm","label":"GLM 5.4","ready":true},
                {"id":"glm/glm-5.3","provider":"glm","label":"GLM 5.3","ready":true},
                {"id":"anthropic/claude-opus-5-5","provider":"anthropic","label":"Opus","ready":false}
            ],
            "picker": [
                {"group":"Local","models":[{"id":"ollama/qwen4","provider":"ollama","label":"qwen4 · Studio","ready":true}]},
                {"group":"GLM","models":[{"id":"glm/glm-5.4","provider":"glm","label":"GLM 5.4","ready":true}]}
            ]
        }))
        .unwrap();
        let (current, choices) = response.into_choices();
        assert_eq!(current, "glm/glm-5.4");
        let shown: Vec<_> = choices
            .iter()
            .map(|c| (c.group.as_str(), c.id.as_str()))
            .collect();
        assert_eq!(shown, [("Local", "ollama/qwen4"), ("GLM", "glm/glm-5.4")]);
    }

    #[test]
    fn a_present_empty_picker_hides_everything_instead_of_falling_back() {
        let response: ModelsResponse = serde_json::from_value(serde_json::json!({
            "current": {"model": "glm-5.4", "route": "glm/glm-5.4"},
            "models": [],
            "routes": [{"id":"glm/glm-5.4","provider":"glm","label":"GLM 5.4","ready":true}],
            "picker": []
        }))
        .unwrap();
        assert!(response.into_choices().1.is_empty());
    }

    #[test]
    fn qualified_catalog_and_legacy_catalog_project_their_own_current_ids() {
        for (payload, current, count) in [
            (
                serde_json::json!({"current": {"model": "gpt-6-astra"},
                "models": [{"id":"gpt-6-astra","provider":"openai-codex","label":"Astra"}]}),
                "gpt-6-astra",
                1,
            ),
            (
                serde_json::json!({"current": {"model":"gpt-6-astra","route":"openai/gpt-6-astra"},
                "models": [], "routes": [
                    {"id":"openai/gpt-6-astra","provider":"openai","label":"Astra (API)","ready":true},
                    {"id":"openai-codex/gpt-6-astra","provider":"openai-codex","label":"Astra (Codex)","ready":false}]}),
                "openai/gpt-6-astra",
                2,
            ),
        ] {
            let response: ModelsResponse = serde_json::from_value(payload).unwrap();
            let (id, choices) = response.into_choices();
            assert_eq!(id, current);
            assert_eq!(choices.len(), count);
            if count == 2 {
                assert!(!choices[1].ready);
            }
        }
    }

    #[test]
    fn session_config_keeps_auth_identity_and_legacy_without_provider() {
        for (provider, expected) in [
            (Some("openai"), "openai/gpt-6-astra"),
            (Some("openai-codex"), "openai-codex/gpt-6-astra"),
            (None, "gpt-6-astra"),
        ] {
            let response: SessionConfigResponse = serde_json::from_value(serde_json::json!({
                "session_id": uuid::Uuid::from_u128(19), "model": "gpt-6-astra",
                "provider": provider, "config_revision": 4
            }))
            .unwrap();
            assert_eq!(response.model, expected);
            assert_eq!(response.config_revision, 4);
        }
        assert_eq!(
            model_route_id("openai/gpt-6-astra", None),
            "openai/gpt-6-astra"
        );
        assert_eq!(
            model_route_id("gpt-6-astra", None),
            "openai-codex/gpt-6-astra"
        );
        assert_eq!(model_route_id("custom-model", None), "custom-model");
        assert!(model_routes_match(
            "gpt-6-astra",
            "openai-codex/gpt-6-astra"
        ));
        assert!(!model_routes_match("gpt-6-astra", "openai/gpt-6-astra"));
        for (requested, saved, same) in [
            (
                "openai-codex/gpt-5.6-terra",
                "openai-codex/gpt-6.1-terra",
                true,
            ),
            ("deepseek/deepseek-chat", "deepseek/deepseek-flash", true),
            ("openai/gpt-5.6-terra", "openai/gpt-6.1-terra", false),
            ("openai/gpt-6.1-terra", "openai-codex/gpt-6.1-terra", false),
        ] {
            let found = model_routes_match(requested, saved);
            assert_eq!(found, same, "{requested} {saved}");
        }
        // A bare local id and the qualified local route the daemon pins it as
        // are one selection; a mesh route keeps its peer in the id.
        for (bare, route) in [
            ("qwen3.8:27b-nvfp4", "openai-compatible/qwen3.8:27b-nvfp4"),
            ("qwen3.8:27b-nvfp4", "ollama/qwen3.8:27b-nvfp4"),
            ("qwen3.8:27b-nvfp4@studio", "mesh/qwen3.8:27b-nvfp4@studio"),
        ] {
            assert!(model_routes_match(bare, route), "{bare} {route}");
            assert!(model_routes_match(route, bare), "{route} {bare}");
        }
        assert!(!model_routes_match(
            "qwen3.8:27b-nvfp4",
            "mesh/qwen3.8:27b-nvfp4@studio"
        ));
        assert!(!model_routes_match(
            "qwen3.8:27b-nvfp4",
            "openai-compatible/mimo-v2.6:9b-nvfp4"
        ));
        // Multi-slash routes (HuggingFace local/mesh tags and OpenRouter models)
        // must keep their explicit provider prefix instead of dropping it on `/`.
        assert_eq!(
            model_route_id("hf.co/org/repo:Q4_K_M@studio", Some("mesh")),
            "mesh/hf.co/org/repo:Q4_K_M@studio"
        );
        assert_eq!(
            model_route_id("mesh/hf.co/org/repo:Q4_K_M@studio", Some("mesh")),
            "mesh/hf.co/org/repo:Q4_K_M@studio"
        );
        assert_eq!(
            model_route_id("anthropic/claude-opus-5-5", Some("openrouter")),
            "openrouter/anthropic/claude-opus-5-5"
        );
        assert!(model_routes_match(
            "hf.co/org/repo:Q4_K_M@studio",
            "mesh/hf.co/org/repo:Q4_K_M@studio"
        ));
        let hf_response: SessionConfigResponse = serde_json::from_value(serde_json::json!({
            "session_id": uuid::Uuid::from_u128(20),
            "model": "hf.co/org/repo:Q4_K_M@studio",
            "provider": "mesh",
            "config_revision": 5
        }))
        .unwrap();
        assert_eq!(hf_response.model, "mesh/hf.co/org/repo:Q4_K_M@studio");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn models_picker_preload_posts_qualified_route_with_operator_key() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let key = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(key.path(), "test-operator-key").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client =
            DaemonClient::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        client.owner_key = key.path().to_owned();
        let route = "mesh/glm-4.7-flash@studio";
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            assert!(headers.starts_with("POST /v1/models/load HTTP/1.1\r\n"));
            assert!(headers
                .lines()
                .any(|line| line == "x-ocean-operator: test-operator-key"));
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut body = vec![0; length];
            socket.read_exact(&mut body).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                serde_json::json!({ "route": route })
            );
            socket
                .get_mut()
                .write_all(
                    b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        });

        client.load_model(route).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn session_model_round_trip_uses_authoritative_config_routes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind session config server");
        let address = listener.local_addr().expect("mock address");
        let session_id = AgentSessionId(uuid::Uuid::from_u128(31));
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (model, provider) in [
                ("claude-opus-4-6", "anthropic"),
                ("kimi-k3", "kimi"),
                ("gpt-6-astra", "openai"),
            ] {
                let (mut socket, _) = listener.accept().await.expect("accept config request");
                let mut request = vec![0u8; 8192];
                let read = socket
                    .read(&mut request)
                    .await
                    .expect("read config request");
                requests.push(String::from_utf8_lossy(&request[..read]).to_string());
                let body = serde_json::json!({
                    "session_id": session_id,
                    "model": model,
                    "provider": provider,
                    "model_source": "session"
                })
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                socket
                    .write_all(response.as_bytes())
                    .await
                    .expect("write config response");
            }
            requests
        });

        let client = DaemonClient::new(&format!("http://{address}")).expect("client");
        let loaded = client
            .session_config(session_id)
            .await
            .expect("load config");
        assert_eq!(loaded.session_id, session_id);
        assert_eq!(loaded.model, "anthropic/claude-opus-4-6");
        let saved = client
            .set_session_model(session_id, "kimi-k3")
            .await
            .expect("save config");
        assert_eq!(saved.session_id, session_id);
        assert_eq!(saved.model, "kimi/kimi-k3");
        let api = client
            .set_session_model(session_id, "openai/gpt-6-astra")
            .await
            .expect("pin API route");
        assert_eq!(api.model, "openai/gpt-6-astra");

        let requests = server.await.expect("mock server completed");
        assert!(requests[0].starts_with(&format!(
            "GET /v1/agent/sessions/{session_id}/config HTTP/1.1"
        )));
        assert!(requests[1].starts_with(&format!(
            "PATCH /v1/agent/sessions/{session_id}/config HTTP/1.1"
        )));
        assert!(requests[1].contains(r#"{"model":"kimi-k3"}"#));
        assert!(requests[2].contains(r#"{"model":"openai/gpt-6-astra"}"#));
    }

    #[tokio::test]
    async fn session_model_waits_through_active_operation_conflicts() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind model retry server");
        let address = listener.local_addr().expect("mock address");
        let session_id = AgentSessionId(uuid::Uuid::from_u128(32));
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for attempt in 0..3 {
                let (mut socket, _) = listener.accept().await.expect("accept model patch");
                let mut request = vec![0u8; 8192];
                let read = socket.read(&mut request).await.expect("read model patch");
                requests.push(String::from_utf8_lossy(&request[..read]).to_string());
                let (status, body) = if attempt < 2 {
                    (
                        "409 Conflict",
                        serde_json::json!({
                            "ok": false,
                            "error": SESSION_ACTIVE_OPERATION,
                        })
                        .to_string(),
                    )
                } else {
                    (
                        "200 OK",
                        serde_json::json!({
                            "session_id": session_id,
                            "model": "gpt-5.6-sol",
                            "provider": "openai-codex",
                            "model_source": "session",
                        })
                        .to_string(),
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .await
                    .expect("write model patch response");
            }
            requests
        });

        let client = DaemonClient::new(&format!("http://{address}")).expect("client");
        let mut wait_notices = 0;
        let saved = client
            .set_session_model_when_idle(session_id, "gpt-5.6-sol", || wait_notices += 1)
            .await
            .expect("model persists after turn settles");

        assert_eq!(saved.model, "openai-codex/gpt-5.6-sol");
        assert_eq!(wait_notices, 1, "waiting is announced once, not per poll");
        let requests = server.await.expect("mock server completed");
        assert_eq!(requests.len(), 3);
        assert!(requests.iter().all(|request| request.starts_with(&format!(
            "PATCH /v1/agent/sessions/{session_id}/config HTTP/1.1"
        ))));
    }

    /// Answer one request on each connection, or none for `None`, and return the
    /// request lines and bodies. The connections stay open, so a client that
    /// uses one again gets no answer.
    async fn answer_in_turn(
        listener: tokio::net::TcpListener,
        answers: Vec<Option<(&str, serde_json::Value)>>,
    ) -> Vec<(String, serde_json::Value)> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let mut requests = Vec::new();
        let mut open = Vec::new();
        for answer in answers {
            let accepted = tokio::time::timeout(Duration::from_secs(10), listener.accept());
            let (socket, _) = accepted.await.expect("a new connection").unwrap();
            let mut socket = BufReader::new(socket);
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                match line.trim_end() {
                    "" => break,
                    line => lines.push(line.to_ascii_lowercase()),
                }
            }
            let length = lines
                .iter()
                .find_map(|line| line.strip_prefix("content-length: "));
            let mut body = vec![0; length.map_or(0, |length| length.parse().unwrap())];
            socket.read_exact(&mut body).await.unwrap();
            let body = serde_json::from_slice(&body).unwrap_or_default();
            requests.push((lines.remove(0), body));
            let Some((status, answer)) = answer else {
                continue;
            };
            let answer = answer.to_string();
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}",
                answer.len()
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
            open.push(socket);
        }
        requests
    }

    /// A client of a daemon that gives these answers.
    pub(crate) async fn client_of(
        answers: Vec<Option<(&'static str, serde_json::Value)>>,
    ) -> (
        DaemonClient,
        tokio::task::JoinHandle<Vec<(String, serde_json::Value)>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let daemon = tokio::spawn(answer_in_turn(listener, answers));
        (DaemonClient::new(&url).unwrap(), daemon)
    }

    pub(crate) fn health(session_messages: u32) -> Option<(&'static str, serde_json::Value)> {
        let health = serde_json::json!({"ok": true, "session_messages": session_messages});
        Some(("200 OK", health))
    }

    fn turn_request() -> AgentTurnRequest {
        AgentTurnRequest {
            session_id: Some(AgentSessionId(uuid::Uuid::from_u128(41))),
            message_id: Some(ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(42))),
            prompt: "a prompt".into(),
            cwd: "/tmp".into(),
            client_type: Some("tui".into()),
            ..Default::default()
        }
    }

    pub(crate) fn turn_answer(ok: bool, error: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "ok": ok,
            "turn_id": uuid::Uuid::from_u128(42),
            "session_id": uuid::Uuid::from_u128(41),
            "status": if ok { "running" } else { "failed" },
            "event_id_prefix": "00000000",
            "error": error,
        })
    }

    #[tokio::test]
    async fn a_refused_turn_reports_a_busy_session_or_the_daemons_reason() {
        const UNKNOWN_ROLE: &str = "unknown model role `deep`";
        let busy = turn_answer(false, Some(SESSION_ACTIVE_OPERATION));
        let unknown = turn_answer(false, Some(UNKNOWN_ROLE));
        let (client, daemon) = client_of(vec![
            health(5),
            Some(("409 Conflict", busy)),
            health(5),
            Some(("400 Bad Request", unknown)),
        ])
        .await;
        let error = client
            .agent_turn_retrying(&turn_request(), |_, _| {})
            .await
            .expect_err("busy session must reject the second turn");
        assert!(matches!(error, TurnSubmitError::SessionBusy));
        assert_eq!(error.to_string(), "session is still working");

        let error = client
            .agent_turn_retrying(&turn_request(), |_, _| {})
            .await
            .expect_err("a refused request must reject the turn");
        assert!(matches!(error, TurnSubmitError::Rejected(_)));
        assert_eq!(
            crate::shell::errfmt::humanize(&format!("turn: {error}")),
            UNKNOWN_ROLE
        );
        daemon.await.unwrap();
    }

    #[tokio::test]
    async fn a_turn_whose_answer_got_lost_is_sent_again_and_runs_once() {
        let mut repeated = turn_answer(true, None);
        repeated["repeated"] = true.into();
        let (client, daemon) =
            client_of(vec![health(5), None, health(5), Some(("200 OK", repeated))]).await;
        let mut retries = Vec::new();
        let turn = client
            .agent_turn_retrying(&turn_request(), |attempt, total| {
                retries.push((attempt, total))
            })
            .await
            .expect("the second try is answered");
        assert!(turn.repeated);
        assert_eq!(retries, [(2, 5)]);
        let requests = daemon.await.unwrap();
        assert_eq!(requests[1].0, "post /v1/agent/turns http/1.1");
        assert_eq!(requests[1], requests[3], "the same request goes again");
        assert_eq!(
            requests[1].1["message_id"],
            turn_request().message_id.unwrap().to_string()
        );
    }

    #[tokio::test]
    async fn an_older_daemon_gets_a_turn_once_and_without_an_id() {
        let accepted = Some(("202 Accepted", turn_answer(true, None)));
        let (client, daemon) = client_of(vec![health(0), accepted, health(4), None]).await;
        client
            .agent_turn_retrying(&turn_request(), |_, _| {})
            .await
            .expect("turn accepted");
        let error = client
            .agent_turn_retrying(&turn_request(), |_, _| panic!("no second try"))
            .await
            .expect_err("the answer got lost");
        assert!(matches!(error, TurnSubmitError::OutcomeUnknown(_)));
        let requests = daemon.await.unwrap();
        for sent in [&requests[1].1, &requests[3].1] {
            assert_eq!(sent["prompt"], "a prompt");
            assert!(sent.get("message_id").is_none(), "{sent}");
        }
    }

    #[tokio::test]
    async fn fenced_stream_sends_last_event_id_and_routes_error_to_reset() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock SSE server");
        let address = listener.local_addr().expect("mock address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept SSE request");
            let mut request = vec![0u8; 8192];
            let mut used = 0usize;
            loop {
                let read = socket
                    .read(&mut request[used..])
                    .await
                    .expect("read request");
                if read == 0 {
                    break;
                }
                used += read;
                if request[..used]
                    .windows(4)
                    .any(|window| window == b"\r\n\r\n")
                {
                    break;
                }
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: error\ndata: {\"code\":\"anchor_unavailable\",\"reset_required\":true}\n\n",
                )
                .await
                .expect("write SSE response");
            String::from_utf8_lossy(&request[..used]).to_ascii_lowercase()
        });

        let client = DaemonClient::new(&format!("http://{address}")).expect("client");
        let session_id = AgentSessionId(uuid::Uuid::from_u128(9001));
        let fence = uuid::Uuid::from_u128(9002).to_string();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stream = client.spawn_event_stream(session_id, tx, false, Some(fence.clone()), 7, 11);

        let reset = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(Action::BoundAgentReplayResetRequired {
                    session_id: got,
                    binding_generation,
                    stream_generation,
                }) = rx.recv().await
                {
                    break (got, binding_generation, stream_generation);
                }
            }
        })
        .await
        .expect("reset action arrived");
        assert_eq!(reset, (session_id, 7, 11));
        let request = server.await.expect("mock server completed");
        assert!(
            request.contains(&format!("last-event-id: {fence}")),
            "request carried fence header: {request}"
        );
        stream.abort();
    }

    /// Live end-to-end against the local daemon: mint a session, subscribe its
    /// stream, submit a tiny turn, and require streamed events to arrive and
    /// decode. Ignored by default (needs the daemon on :4780).
    /// Run: cargo test -p ocean-tui -- --ignored --nocapture live_turn_streams
    #[tokio::test]
    #[ignore]
    async fn live_turn_streams_events() {
        let client = DaemonClient::new("http://127.0.0.1:4780").expect("client");
        client.health().await.expect("daemon must be up");

        let ws = "/tmp/ocean-tui-live-test";
        std::fs::create_dir_all(ws).unwrap();
        let sess = client
            .create_agent_session_retrying(ws, None, |_, _| {})
            .await
            .expect("mint session");
        println!("session: {}", sess.session_id);

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _stream = client.spawn_event_stream(sess.session_id, tx, true, None, 1, 1);

        let req = AgentTurnRequest {
            project_command: None,
            session_id: Some(sess.session_id),
            prompt: "reply with exactly: ok".into(),
            cwd: ws.into(),
            guidance: None,
            project_id: None,
            client_type: Some("tui".into()),
            agent: None,
            require_named_agent: false,
            exact_model: false,
            role: None,
            thinking_level: None,
            model_id: None,
            images: None,
            decision_token: None,
            client_context: None,
            max_turns: None,
            advisor: None,
            ..Default::default()
        };
        let client2 = client.clone();
        let turn = tokio::spawn(async move { client2.agent_turn_retrying(&req, |_, _| {}).await });

        let mut got_started = false;
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
        loop {
            let ev = tokio::time::timeout_at(deadline, rx.recv()).await;
            let Ok(Some(action)) = ev else { break };
            match action {
                Action::BoundAgentEvent { event: evt, .. } => match *evt {
                    AgentTurnEvent::TurnStarted { .. } => got_started = true,
                    AgentTurnEvent::AssistantTextDelta { ref delta, .. } => {
                        text.push_str(delta);
                    }
                    AgentTurnEvent::TurnFinished { .. } => break,
                    _ => {}
                },
                Action::Status(s) => println!("status: {s}"),
                Action::Error(e) => panic!("stream error: {e}"),
                _ => {}
            }
        }
        let resp = turn.await.unwrap().expect("turn HTTP ok");
        println!("turn ok={} streamed text: {text:?}", resp.ok);
        assert!(got_started, "no TurnStarted arrived on the session stream");
        assert!(!text.is_empty(), "no assistant text streamed");
    }

    #[test]
    fn parse_sse_id_reads_id_field() {
        assert_eq!(parse_sse_id("id: 42\ndata: {}"), Some("42".into()));
        assert_eq!(parse_sse_id("id:42\ndata: {}"), Some("42".into()));
        assert_eq!(parse_sse_id("event: x\r\nid: 7\r\n"), Some("7".into()));
        assert_eq!(parse_sse_id("data: {}\nid: 9"), Some("9".into()));
    }

    #[test]
    fn parse_sse_id_ignores_comments_and_missing_ids() {
        assert_eq!(parse_sse_id(": id: 5\ndata: {}"), None);
        assert_eq!(parse_sse_id(": keep-alive"), None);
        assert_eq!(parse_sse_id("data: {}"), None);
        assert_eq!(parse_sse_id("id:\ndata: {}"), None);
        assert_eq!(parse_sse_id("id:   \n"), None);
        assert_eq!(parse_sse_id(""), None);
        // An empty id does not hide a later non-empty one.
        assert_eq!(parse_sse_id("id:\nid: 3"), Some("3".into()));
    }

    #[test]
    fn parse_sse_data_decodes_single_and_multi_line_payloads() {
        use serde_json::{json, Value};
        assert_eq!(
            parse_sse_data::<Value>("id: 1\ndata: {\"a\":1}"),
            Some(json!({"a": 1}))
        );
        assert_eq!(
            parse_sse_data::<Value>("data:{\"a\":1}"),
            Some(json!({"a": 1}))
        );
        // Multiple data fields are concatenated (leading space trimmed).
        assert_eq!(
            parse_sse_data::<Value>("data: {\"a\":\ndata: 1,\ndata: \"b\":true}"),
            Some(json!({"a": 1, "b": true}))
        );
        // Comment, id and event lines are ignored.
        assert_eq!(
            parse_sse_data::<Value>(": ping\nevent: msg\nid: 2\ndata: [1,2]"),
            Some(json!([1, 2]))
        );
    }

    #[test]
    fn parse_sse_data_tolerates_crlf() {
        use serde_json::{json, Value};
        assert_eq!(
            parse_sse_data::<Value>("id: 1\r\ndata: {\"a\":\r\ndata: 1}\r\n"),
            Some(json!({"a": 1}))
        );
    }

    #[test]
    fn parse_sse_data_rejects_invalid_or_missing_data() {
        use serde_json::Value;
        assert_eq!(parse_sse_data::<Value>("data: {not json"), None);
        assert_eq!(parse_sse_data::<Value>("data: "), None);
        assert_eq!(parse_sse_data::<Value>("data:"), None);
        assert_eq!(parse_sse_data::<Value>("id: 1\nevent: x"), None);
        assert_eq!(parse_sse_data::<Value>(": comment only"), None);
        assert_eq!(parse_sse_data::<Value>(""), None);
        // Valid JSON of the wrong shape does not decode.
        assert_eq!(parse_sse_data::<Vec<u32>>("data: {\"a\":1}"), None);
    }

    #[test]
    fn bare_id_names_local_route_matches_only_local_routes_of_the_same_id() {
        assert!(bare_id_names_local_route(
            "qwen3.8:27b-nvfp4",
            "openai-compatible/qwen3.8:27b-nvfp4"
        ));
        assert!(bare_id_names_local_route(
            "qwen3.8:27b-nvfp4",
            "ollama/qwen3.8:27b-nvfp4"
        ));
        assert!(bare_id_names_local_route(
            "qwen3.8:27b-nvfp4@studio",
            "mesh/qwen3.8:27b-nvfp4@studio"
        ));
        // Different model id behind the route.
        assert!(!bare_id_names_local_route(
            "qwen3.8:27b-nvfp4",
            "openai-compatible/mimo-v2.6:9b-nvfp4"
        ));
        // Mesh routes keep their peer in the id.
        assert!(!bare_id_names_local_route(
            "qwen3.8:27b-nvfp4",
            "mesh/qwen3.8:27b-nvfp4@studio"
        ));
        // A hosted catalog id is never a bare local id.
        assert!(!bare_id_names_local_route(
            "gpt-6-astra",
            "openai-codex/gpt-6-astra"
        ));
        // The route itself is not a bare id for another route, and unknown
        // routes never match.
        assert!(!bare_id_names_local_route(
            "ollama/qwen3.8:27b-nvfp4",
            "ollama/qwen3.8:27b-nvfp4"
        ));
        assert!(!bare_id_names_local_route("custom-model", "custom-model"));
    }

    #[test]
    fn ok_or_payload_error_accepts_ok_true() {
        assert_eq!(
            ok_or_payload_error(&serde_json::json!({ "ok": true })),
            Ok(())
        );
        // An error field is ignored when the payload says ok.
        assert_eq!(
            ok_or_payload_error(&serde_json::json!({ "ok": true, "error": "stale" })),
            Ok(())
        );
    }

    #[test]
    fn ok_or_payload_error_surfaces_the_explicit_error_string() {
        let payload = serde_json::json!({ "ok": false, "error": "room is full" });
        assert_eq!(
            ok_or_payload_error(&payload),
            Err("room is full".to_string())
        );
    }

    #[test]
    fn ok_or_payload_error_falls_back_on_missing_or_malformed_error() {
        let fallback = "the daemon rejected the room request".to_string();
        for payload in [
            serde_json::json!({ "ok": false }),
            serde_json::json!({ "ok": false, "error": null }),
            serde_json::json!({ "ok": false, "error": 42 }),
            serde_json::json!({ "ok": false, "error": { "message": "nested" } }),
            serde_json::json!({ "ok": "true" }),
            serde_json::json!({}),
            serde_json::json!(null),
            serde_json::json!("ok"),
        ] {
            assert_eq!(
                ok_or_payload_error(&payload),
                Err(fallback.clone()),
                "{payload}"
            );
        }
    }

    #[test]
    fn ok_or_payload_error_uses_error_string_when_ok_is_missing() {
        let payload = serde_json::json!({ "error": "no such room" });
        assert_eq!(
            ok_or_payload_error(&payload),
            Err("no such room".to_string())
        );
    }

    pub(crate) async fn read_http_request(
        socket: &mut tokio::net::TcpStream,
    ) -> (String, serde_json::Value) {
        use tokio::io::AsyncReadExt;

        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let n = tokio::time::timeout(Duration::from_secs(2), socket.read(&mut chunk))
                .await
                .expect("timed out reading request headers")
                .expect("read request headers");
            assert!(n > 0, "unexpected EOF before HTTP headers completed");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let headers = String::from_utf8(buf[..header_end].to_vec()).expect("utf8 headers");
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buf.len() < header_end + content_length {
            let n = tokio::time::timeout(Duration::from_secs(2), socket.read(&mut chunk))
                .await
                .expect("timed out reading request body")
                .expect("read request body");
            assert!(n > 0, "unexpected EOF before HTTP body completed");
            buf.extend_from_slice(&chunk[..n]);
        }
        let request_line = headers.lines().next().unwrap_or_default().to_string();
        let body = match &buf[header_end..header_end + content_length] {
            [] => serde_json::Value::Null,
            body => serde_json::from_slice(body).expect("valid JSON request body"),
        };
        (request_line, body)
    }

    /// A daemon that gives one prepared answer, a status and a body, to each
    /// request. The task ends with the requests.
    pub(crate) async fn prepared_daemon(
        answers: Vec<(&'static str, String)>,
    ) -> (
        DaemonClient,
        tokio::task::JoinHandle<Vec<(String, serde_json::Value)>>,
    ) {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                requests.push(read_http_request(&mut socket).await);
                let head = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length:");
                let reply = format!("{head} {}\r\n\r\n{body}", body.len());
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
            requests
        });
        let client = DaemonClient::new(&format!("http://{address}")).unwrap();
        (client, server)
    }

    /// The daemon's list alone fills the picker: a page of rows for one project,
    /// else for every other one, with what it left out.
    #[tokio::test]
    async fn resume_sessions_lists_one_project_or_else_every_other() {
        let id = |n: u128| uuid::Uuid::from_u128(n).to_string();
        let row = |n: u128, root: &str, updated_ms: u64| {
            serde_json::json!({
                "id": id(n), "model": "fake-ok", "turns": 4, "title": format!("chat {n}"),
                "workspace_root": root, "git_branch": "main", "updated_ms": updated_ms,
                "client_type": "tui", "user_messages": 2,
            })
        };
        let page = |rows: &[serde_json::Value], next_cursor: Option<&str>| {
            serde_json::json!({
                "ok": true, "sessions": rows, "next_cursor": next_cursor,
                "hidden": {"foreman": 1, "factory": 20, "headless": 0},
            })
            .to_string()
        };
        let replies = [
            page(&[row(1, "/w/app", 10)], Some("first")),
            page(&[row(2, "/w/app/trees/x", 30)], None),
            page(&[], None),
            page(&[row(3, "/elsewhere", 5)], None),
        ];
        let replies = replies.map(|body| ("200 OK", body));
        let (client, server) = prepared_daemon(replies.to_vec()).await;
        let found = client.resume_sessions(Path::new("/w/app"), false).await;
        let found = found.unwrap();
        assert!(!found.fell_back_global);
        assert_eq!((found.hidden.foreman, found.hidden.factory), (1, 20));
        let rows = found.sessions.iter();
        let rows: Vec<_> = rows.map(|s| (s.id.clone(), s.worktree.as_str())).collect();
        assert_eq!(rows, [(id(2), "trees/x"), (id(1), "main")]);
        assert_eq!(found.sessions[0].branch.as_deref(), Some("main"));
        assert_eq!(found.sessions[0].user_messages, 2);

        let found = client.resume_sessions(Path::new("/w/empty"), true).await;
        let found = found.unwrap();
        assert!(found.fell_back_global);
        assert_eq!(found.hidden.summary(), None, "show-all hides nothing");
        assert_eq!(found.sessions[0].id, id(3));

        let sent = server.await.unwrap();
        let sent: Vec<_> = sent
            .iter()
            .map(|(line, _)| line.split(' ').nth(1))
            .collect();
        assert_eq!(
            sent,
            [
                Some("/v1/sessions?limit=1000&interactive=true&under=%2Fw%2Fapp"),
                Some("/v1/sessions?limit=1000&interactive=true&under=%2Fw%2Fapp&cursor=first"),
                Some("/v1/sessions?limit=1000&under=%2Fw%2Fempty"),
                Some("/v1/sessions?limit=1000"),
            ]
        );
    }

    #[test]
    fn component_answer_event_body_matches_daemon_contract() {
        let session_id = AgentSessionId(uuid::Uuid::from_u128(0x1730));
        let expected_session = session_id.to_string();

        for confirmed in [true, false] {
            let body = component_answer_event_body(
                session_id,
                "confirm-deploy",
                &ComponentAnswer::Confirm(confirmed),
            );
            assert_eq!(
                body,
                serde_json::json!({
                    "session_id": expected_session,
                    "component_id": "confirm-deploy",
                    "event": {
                        "type": "confirm_response",
                        "payload": { "confirmed": confirmed }
                    }
                })
            );
        }
    }

    #[test]
    fn choice_component_event_body_matches_daemon_contract() {
        let session_id = AgentSessionId(uuid::Uuid::from_u128(0x2364));
        let body = |selected: Vec<String>, other: Option<String>| {
            component_answer_event_body(
                session_id,
                "choice-env",
                &ComponentAnswer::Choice { selected, other },
            )
        };
        let selected_only = body(vec!["staging".into(), "prod".into()], None);
        assert_eq!(selected_only["session_id"], session_id.to_string());
        assert_eq!(selected_only["component_id"], "choice-env");
        assert_eq!(selected_only["event"]["type"], "choice_response");
        assert_eq!(
            selected_only["event"]["payload"]["selected"],
            serde_json::json!(["staging", "prod"])
        );
        assert!(selected_only["event"]["payload"].get("other").is_none());

        let other_only = body(vec![], Some("somewhere else".into()));
        assert_eq!(
            other_only["event"]["payload"],
            serde_json::json!({ "selected": [], "other": "somewhere else" })
        );
    }

    /// An older daemon renamed the first chat when it continued a turn after a
    /// restart, so only its typed messages say that it is a person's.
    #[tokio::test]
    async fn resume_sessions_tags_a_chat_by_the_daemons_message_count() {
        let row = |n: u128, title: &str| {
            serde_json::json!({
                "id": uuid::Uuid::from_u128(n), "model": "fake-ok", "turns": 5, "title": title,
                "workspace_root": "/w/app", "updated_ms": 1, "client_type": "ocean-daemon-restart",
            })
        };
        let mut typed = row(2, "typed");
        typed["user_messages"] = 5.into();
        let page = serde_json::json!({"ok": true, "sessions": [typed, row(1, "uncounted")]});
        let (client, server) = prepared_daemon(vec![("200 OK", page.to_string())]).await;
        let found = client.resume_sessions(Path::new("/w/app"), true).await;
        server.await.unwrap();
        let tags: Vec<_> = found
            .unwrap()
            .sessions
            .iter()
            .map(|session| {
                let tag = crate::shell::sessions::session_row_tag(session);
                (session.title.clone(), session.user_messages, tag)
            })
            .collect();
        assert_eq!(
            tags,
            [
                ("typed".into(), 5, "chat".into()),
                ("uncounted".into(), 0, "headless".into())
            ]
        );
    }

    #[tokio::test]
    async fn a_decision_says_who_made_it_and_a_refusal_keeps_the_daemons_words() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let permission_id = PermissionId::new_v4();
        let refusal = PermissionControlResponse {
            ok: false,
            permission_id,
            message: "A person has to answer this.".into(),
            error: Some("needs_person".into()),
        };
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let captured = read_http_request(&mut socket).await;
            let body = serde_json::to_string(&refusal).unwrap();
            let response = format!(
                "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            captured
        });

        let refused = DaemonClient::new(&format!("http://{address}"))
            .unwrap()
            .permission_decision(
                permission_id,
                PermissionDecision::Allow,
                true,
                Some("token".into()),
            )
            .await;

        assert_eq!(refused.unwrap_err(), "A person has to answer this.");
        let (request_line, body) = server.await.unwrap();
        assert_eq!(
            request_line,
            format!("POST /v1/permissions/{permission_id}/decision HTTP/1.1")
        );
        assert_eq!(
            body,
            serde_json::json!({
                "permission_id": permission_id,
                "decision": "allow",
                "decision_token": "token",
                "by_person": true,
            })
        );
    }

    #[tokio::test]
    async fn post_component_event_sends_expected_request_and_accepts_200() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock component event server");
        let address = listener.local_addr().expect("mock address");
        let session_id = AgentSessionId(uuid::Uuid::from_u128(0x1730_0001));
        let event = serde_json::json!({
            "type": "confirm_response",
            "payload": { "confirmed": true }
        });

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener
                .accept()
                .await
                .expect("accept component event request");
            let captured = read_http_request(&mut socket).await;
            let body = serde_json::json!({ "status": "delivered" }).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write 200 response");
            captured
        });

        let client = DaemonClient::new(&format!("http://{address}")).expect("client");
        client
            .post_component_event(session_id, "cmp-confirm-1", event)
            .await
            .expect("200 OK should succeed");

        let (request_line, body) = server.await.expect("mock server completed");
        assert_eq!(request_line, "POST /v1/component/event HTTP/1.1");
        assert_eq!(
            body,
            component_answer_event_body(
                session_id,
                "cmp-confirm-1",
                &ComponentAnswer::Confirm(true)
            )
        );
    }

    #[tokio::test]
    async fn post_confirm_component_event_sends_confirm_payload_and_accepts_200() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock confirm event server");
        let address = listener.local_addr().expect("mock address");
        let session_id = AgentSessionId(uuid::Uuid::from_u128(0x1730_0002));

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener
                .accept()
                .await
                .expect("accept confirm event request");
            let captured = read_http_request(&mut socket).await;
            let body = serde_json::json!({ "status": "delivered" }).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write 200 response");
            captured
        });

        let client = DaemonClient::new(&format!("http://{address}")).expect("client");
        client
            .post_component_answer(
                session_id,
                "cmp-confirm-2",
                &ComponentAnswer::Confirm(false),
            )
            .await
            .expect("200 OK should succeed");

        let (request_line, body) = server.await.expect("mock server completed");
        assert_eq!(request_line, "POST /v1/component/event HTTP/1.1");
        assert_eq!(
            body,
            component_answer_event_body(
                session_id,
                "cmp-confirm-2",
                &ComponentAnswer::Confirm(false)
            )
        );
    }

    #[tokio::test]
    async fn post_component_event_propagates_non_2xx_errors() {
        use tokio::io::AsyncWriteExt;

        let cases = [
            (
                "404 Not Found",
                serde_json::json!({
                    "error": "no pending wait for component",
                    "session_id": "00000000-0000-0000-0000-000000001730",
                    "component_id": "cmp-missing"
                })
                .to_string(),
                "404",
                "no pending wait for component",
            ),
            (
                "500 Internal Server Error",
                serde_json::json!({ "error": "registry lock: poisoned" }).to_string(),
                "500",
                "registry lock: poisoned",
            ),
        ];

        for (status_line, response_body, expected_code, expected_message) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind mock error server");
            let address = listener.local_addr().expect("mock address");
            let session_id = AgentSessionId(uuid::Uuid::from_u128(0x1730_0003));
            let body_for_server = response_body.clone();

            let server = tokio::spawn(async move {
                let (mut socket, _) = listener
                    .accept()
                    .await
                    .expect("accept component event request");
                let _ = read_http_request(&mut socket).await;
                let response = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_for_server}",
                    body_for_server.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .await
                    .expect("write error response");
            });

            let client = DaemonClient::new(&format!("http://{address}")).expect("client");
            let err = client
                .post_component_answer(session_id, "cmp-missing", &ComponentAnswer::Confirm(true))
                .await
                .expect_err("non-2xx status must return Err");
            assert!(
                err.contains(expected_code),
                "expected status {expected_code} in error: {err}"
            );
            assert!(
                err.contains(expected_message),
                "expected message {expected_message:?} in error: {err}"
            );
            server.await.expect("mock server completed");
        }
    }

    #[test]
    fn component_event_error_sanitizer_strips_secrets_and_signed_urls() {
        let raw = "upstream failed for https://alice:s3cr3t@example.com/upload?sig=abc#frag with Bearer topsecret123 and api_key=hunter2 and key=abcdefghijklmnopqrstuvwxyz0123456789";
        let cleaned = sanitize_error_text(raw);
        assert!(!cleaned.contains("alice:s3cr3t"), "{cleaned}");
        assert!(!cleaned.contains("sig=abc"), "{cleaned}");
        assert!(!cleaned.contains("#frag"), "{cleaned}");
        assert!(!cleaned.contains("topsecret123"), "{cleaned}");
        assert!(!cleaned.contains("hunter2"), "{cleaned}");
        assert!(
            !cleaned.contains("abcdefghijklmnopqrstuvwxyz0123456789"),
            "{cleaned}"
        );
        assert!(cleaned.contains("https://example.com/upload"), "{cleaned}");
    }

    #[test]
    fn component_event_body_has_exact_keys_and_passes_event_through() {
        let session_id = AgentSessionId(uuid::Uuid::from_u128(0x2025));
        let event = serde_json::json!({"kind": "select", "value": 3, "nested": {"ok": true}});

        let body = component_event_body(session_id, "cmp-select-1", event.clone());

        let obj = body.as_object().expect("body is a JSON object");
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["component_id", "event", "session_id"]);
        assert_eq!(body["session_id"], session_id.to_string());
        assert_eq!(body["component_id"], "cmp-select-1");
        assert_eq!(body["event"], event);
    }

    fn model_with_levels(levels: &[&str]) -> ModelEntry {
        serde_json::from_value(serde_json::json!({
            "id": "route-model",
            "provider": "test-provider",
            "label": "Route Model",
            "effort_levels": levels,
        }))
        .expect("valid model entry")
    }

    #[test]
    fn offers_thinking_level_matches_only_listed_levels() {
        let model = model_with_levels(&["low", "high"]);

        assert!(model.offers_thinking_level(ThinkingLevel::High));
        assert!(model.offers_thinking_level(ThinkingLevel::Low));
        assert!(!model.offers_thinking_level(ThinkingLevel::Medium));
        assert!(!model.offers_thinking_level(ThinkingLevel::Max));
    }

    #[test]
    fn offers_thinking_level_is_false_for_every_level_when_catalog_is_empty() {
        let model = model_with_levels(&[]);

        for level in ThinkingLevel::ALL {
            assert!(!model.offers_thinking_level(level), "{level:?}");
        }
    }

    #[test]
    fn offers_thinking_level_ignores_unknown_catalog_names() {
        let only_unknown = model_with_levels(&["turbo"]);
        assert!(!only_unknown.offers_thinking_level(ThinkingLevel::High));
        assert!(!only_unknown.offers_thinking_level(ThinkingLevel::Max));

        let mixed = model_with_levels(&["turbo", "high"]);
        assert!(mixed.offers_thinking_level(ThinkingLevel::High));
        assert!(!mixed.offers_thinking_level(ThinkingLevel::Max));
    }
}

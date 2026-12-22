//! Experimental Codex app-server realtime client.
//!
//! Upstream `codex app-server` `thread/realtime/*` methods and notifications
//! are experimental and may change.

// Consumed by the upcoming realtime fallback wiring task.
#![allow(dead_code)]

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::VecDeque, fmt, io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::mpsc,
    time::Instant,
};

/// Executable override for `codex` (lets tests run a scripted mock app-server).
pub(crate) const BIN_ENV: &str = "OCEAN_CODEX_APP_SERVER_BIN";

/// Ordered realtime providers for `POST /v1/voice/realtime/session`
/// (JSON array; default `["codex-plan", "openai-api"]`).
pub(crate) const ENV_REALTIME_PROVIDERS: &str = "OCEAN_VOICE_REALTIME_PROVIDERS";

/// Labeled Codex account for the realtime session endpoint
/// (`openai-codex#N`, resolved through `ocean-providers::provider_accounts`).
pub(crate) const ENV_REALTIME_CODEX_ACCOUNT: &str = "OCEAN_VOICE_REALTIME_CODEX_ACCOUNT";

/// Minimum Codex CLI version required for experimental `thread/realtime/*`.
pub(crate) const MIN_CODEX_VERSION: (u64, u64) = (0, 169);

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const ETXTBSY_MAX_ATTEMPTS: usize = 100;
const ETXTBSY_RETRY_DELAY: Duration = Duration::from_millis(10);
const MAX_ERROR_LEN: usize = 512;

/// Typed upstream failure classification for the realtime fallback layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Error {
    /// API-key auth requirement or usage/rate limit error.
    AuthOrLimit(String),
    /// Codex executable missing, unusable, or below the version gate:
    /// provider unavailability, not a protocol failure.
    Unavailable(String),
    /// Transport/protocol error inside a running app-server session.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthOrLimit(msg) | Self::Unavailable(msg) | Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    pub(crate) fn classify(message: impl Into<String>) -> Self {
        let mut text = message.into();
        if text.len() > MAX_ERROR_LEN {
            let mut end = MAX_ERROR_LEN;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        let lower = text.to_lowercase();
        const AUTH_OR_LIMIT_MARKERS: &[&str] = &[
            "requires api key auth",
            "api key auth",
            "usage_limit_reached",
            "usage_limit_exceeded",
            "usagelimitexceeded",
            "rate_limit_exceeded",
            "ratelimitexceeded",
            "insufficient_quota",
            "usage limit",
            "usage-limit",
            "rate limit",
            "rate-limit",
            "limit reached",
            "limit exceeded",
            "too many requests",
        ];
        if AUTH_OR_LIMIT_MARKERS.iter().any(|m| lower.contains(m)) {
            Self::AuthOrLimit(text)
        } else {
            Self::Other(text)
        }
    }

    fn from_rpc_error(error: &Value) -> Self {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| error.to_string());
        let combined = match error.get("data").filter(|d| !d.is_null()) {
            Some(Value::String(data)) if !data.is_empty() => format!("{message}: {data}"),
            Some(data) => format!("{message}: {data}"),
            None => message,
        };
        Self::classify(combined)
    }
}

/// Request parameters for experimental `thread/realtime/start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RealtimeStartParams {
    pub thread_id: String,
    pub output_modality: String,
    pub transport: RealtimeTransport,
    pub voice: String,
    pub model: String,
    pub prompt: String,
}

/// Transport nested under `thread/realtime/start.transport` (`{ "webrtc": { "sdp": ... } }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RealtimeTransport {
    Webrtc(WebRtcOffer),
}

impl RealtimeTransport {
    pub(crate) fn webrtc(sdp: impl Into<String>) -> Self {
        Self::Webrtc(WebRtcOffer { sdp: sdp.into() })
    }
}

/// WebRTC SDP offer payload under `transport.webrtc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WebRtcOffer {
    pub sdp: String,
}

/// Request parameters for experimental `thread/realtime/stop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RealtimeStopParams {
    pub thread_id: String,
}

/// Notification payload for `thread/realtime/started`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Started {
    pub thread_id: Option<String>,
    pub session_id: Option<String>,
}

/// Notification payload for `thread/realtime/sdp`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Sdp {
    pub thread_id: Option<String>,
    pub sdp: String,
}

/// Notification payload for `thread/realtime/outputAudio/delta`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OutputAudioDelta {
    pub thread_id: Option<String>,
    pub audio: AudioPayload,
}

/// Audio chunk inside [`OutputAudioDelta`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioPayload {
    pub data: String,
    pub sample_rate: u32,
    pub num_channels: u32,
}

/// Notification payload for `thread/realtime/transcript/delta`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranscriptDelta {
    pub delta: String,
    pub thread_id: Option<String>,
    pub role: Option<String>,
}

/// Notification payload for `thread/realtime/transcript/done`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranscriptDone {
    pub text: String,
    pub thread_id: Option<String>,
    pub role: Option<String>,
}

/// Notification payload for `thread/realtime/error`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RealtimeError {
    pub thread_id: Option<String>,
    pub message: String,
}

/// Notification payload for `thread/realtime/closed`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Closed {
    pub thread_id: Option<String>,
    pub reason: Option<String>,
}

/// Typed envelope for experimental `thread/realtime/*` notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RealtimeNotification {
    Started(Started),
    Sdp(Sdp),
    OutputAudioDelta(OutputAudioDelta),
    TranscriptDelta(TranscriptDelta),
    TranscriptDone(TranscriptDone),
    Error(RealtimeError),
    Closed(Closed),
}

fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, Error> {
    serde_json::from_value(params).map_err(|e| Error::Other(e.to_string()))
}

impl RealtimeNotification {
    pub(crate) fn from_message(message: &Value) -> Result<Option<Self>, Error> {
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return Ok(None);
        };
        Self::parse(
            method,
            message.get("params").cloned().unwrap_or(Value::Null),
        )
    }

    pub(crate) fn parse(method: &str, params: Value) -> Result<Option<Self>, Error> {
        let parsed = match method {
            "thread/realtime/started" => Self::Started(parse_params(params)?),
            "thread/realtime/sdp" => Self::Sdp(parse_params(params)?),
            "thread/realtime/outputAudio/delta" => Self::OutputAudioDelta(parse_params(params)?),
            "thread/realtime/transcript/delta" => Self::TranscriptDelta(parse_params(params)?),
            "thread/realtime/transcript/done" => Self::TranscriptDone(parse_params(params)?),
            "thread/realtime/error" => Self::Error(parse_params(params)?),
            "thread/realtime/closed" => Self::Closed(parse_params(params)?),
            _ => return Ok(None),
        };
        Ok(Some(parsed))
    }
}

/// Parse `codex --version` output and return true when version >= 0.169.
pub(crate) fn version_supported(version: &str) -> bool {
    version.split_whitespace().any(|token| {
        let mut parts = token.trim_start_matches(['v', 'V']).split('.');
        let Some(major) = parts.next().and_then(|p| p.parse::<u64>().ok()) else {
            return false;
        };
        let Some(minor_raw) = parts.next() else {
            return false;
        };
        let Ok(minor) = minor_raw
            .split(['-', '+'])
            .next()
            .unwrap_or("")
            .parse::<u64>()
        else {
            return false;
        };
        (major, minor) >= MIN_CODEX_VERSION
    })
}

/// Resolve the Codex executable path from [`BIN_ENV`] or default `"codex"`.
pub(crate) fn resolve_bin() -> String {
    std::env::var(BIN_ENV)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "codex".into())
}

/// Spawn a command, retrying briefly on transient `ETXTBSY` ("Text file busy").
/// On Linux, when another thread forks while a freshly written script still has
/// its write descriptor open, `execve` can fail with `ETXTBSY` until the forked
/// child closes its inherited `O_CLOEXEC` descriptor at exec.
async fn spawn_retrying_busy(command: &mut Command) -> io::Result<Child> {
    let mut attempt = 0;
    loop {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(err)
                if err.kind() == io::ErrorKind::ExecutableFileBusy
                    && attempt + 1 < ETXTBSY_MAX_ATTEMPTS =>
            {
                attempt += 1;
                tokio::time::sleep(ETXTBSY_RETRY_DELAY).await;
            }
            Err(err) => return Err(err),
        }
    }
}

/// Verify that `bin --version` succeeds and reports >= 0.169.
pub(crate) async fn check_version(bin: &str) -> Result<(), Error> {
    let mut command = Command::new(bin);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(VERSION_TIMEOUT, async {
        let child = spawn_retrying_busy(&mut command).await?;
        child.wait_with_output().await
    })
    .await
    .map_err(|_| Error::Unavailable("codex version probe timed out".into()))?
    .map_err(|e| Error::Unavailable(format!("codex binary unavailable: {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let text = if stdout.trim().is_empty() {
        String::from_utf8_lossy(&output.stderr)
    } else {
        stdout
    };
    if !output.status.success() || !version_supported(&text) {
        return Err(Error::Unavailable(format!(
            "codex version must be at least {}.{}",
            MIN_CODEX_VERSION.0, MIN_CODEX_VERSION.1
        )));
    }
    Ok(())
}

/// Experimental stdio JSON-RPC client for `codex app-server`.
pub(crate) struct Client {
    child: Child,
    input: ChildStdin,
    next_id: u64,
    buffered_events: VecDeque<Value>,
    receiver: mpsc::UnboundedReceiver<Value>,
    response_rx: mpsc::UnboundedReceiver<Value>,
}

impl Client {
    /// Spawn `codex app-server` using [`BIN_ENV`] if set, otherwise `"codex"`.
    pub(crate) async fn spawn() -> Result<Self, Error> {
        Self::spawn_with_bin(&resolve_bin()).await
    }

    /// Spawn `bin app-server` after checking `bin --version` >= 0.169.
    pub(crate) async fn spawn_with_bin(bin: &str) -> Result<Self, Error> {
        Self::spawn_with_bin_and_env(bin, &[]).await
    }

    /// Spawn `bin app-server` with additional child-only environment entries.
    /// The daemon uses this to bind the child to a selected Codex account via
    /// `CODEX_HOME` without mutating the (test-shared) process environment.
    pub(crate) async fn spawn_with_bin_and_env(
        bin: &str,
        extra_env: &[(String, String)],
    ) -> Result<Self, Error> {
        check_version(bin).await?;
        let mut command = Command::new(bin);
        command
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command.envs(extra_env.iter().map(|(name, value)| (name, value)));
        #[cfg(unix)]
        command.process_group(0);
        let mut child = spawn_retrying_busy(&mut command)
            .await
            .map_err(|e| Error::Unavailable(format!("codex app-server unavailable: {e}")))?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| Error::Other("missing app-server stdin".into()))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| Error::Other("missing app-server stdout".into()))?;
        let (events_tx, receiver) = mpsc::unbounded_channel();
        let (responses_tx, response_rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut reader = BufReader::new(output);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let Ok(message) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        if message.get("id").is_some() && message.get("method").is_none() {
                            let _ = responses_tx.send(message);
                        } else if message.get("method").is_some() {
                            let _ = events_tx.send(message);
                        }
                    }
                }
            }
        });
        let mut client = Self {
            child,
            input,
            next_id: 1,
            buffered_events: VecDeque::new(),
            receiver,
            response_rx,
        };
        client
            .request(
                "initialize",
                json!({
                    "clientInfo": { "name": "ocean", "version": env!("CARGO_PKG_VERSION") },
                    "capabilities": { "experimentalApi": true }
                }),
            )
            .await?;
        client.notify("initialized", json!({})).await?;
        Ok(client)
    }

    async fn write_frame(&mut self, value: &Value) -> Result<(), Error> {
        let mut bytes = serde_json::to_vec(value).map_err(|e| Error::Other(e.to_string()))?;
        bytes.push(b'\n');
        self.input
            .write_all(&bytes)
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        self.input
            .flush()
            .await
            .map_err(|e| Error::Other(e.to_string()))
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), Error> {
        self.write_frame(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        tokio::time::timeout(REQUEST_TIMEOUT, async {
            self.write_frame(&frame).await?;
            loop {
                let msg = self
                    .response_rx
                    .recv()
                    .await
                    .ok_or_else(|| Error::Other("app-server closed stdout".into()))?;
                if msg.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(error) = msg.get("error") {
                    return Err(Error::from_rpc_error(error));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        })
        .await
        .map_err(|_| Error::Other("app-server request timed out".into()))?
    }

    /// Start a new Codex thread via `thread/start`.
    pub(crate) async fn start_thread(&mut self) -> Result<String, Error> {
        let result = self.request("thread/start", json!({})).await?;
        result["thread"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::Other("thread/start missing id".into()))
    }

    /// Call experimental `thread/realtime/start` and return the answer SDP.
    pub(crate) async fn start(&mut self, params: RealtimeStartParams) -> Result<Sdp, Error> {
        let thread_id = params.thread_id.clone();
        let result = self
            .request(
                "thread/realtime/start",
                serde_json::to_value(params).map_err(|e| Error::Other(e.to_string()))?,
            )
            .await?;
        if let Ok(sdp) = serde_json::from_value::<Sdp>(result) {
            return Ok(sdp);
        }
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        loop {
            let event = tokio::time::timeout_at(deadline, self.receiver.recv())
                .await
                .map_err(|_| Error::Other("realtime SDP timed out".into()))?
                .ok_or_else(|| Error::Other("app-server event stream closed".into()))?;
            if event["params"]["threadId"]
                .as_str()
                .is_some_and(|id| id != thread_id)
            {
                self.buffered_events.push_back(event);
                continue;
            }
            match event["method"].as_str() {
                Some("thread/realtime/sdp") => return parse_params(event["params"].clone()),
                Some("thread/realtime/error") => {
                    let msg = event["params"]["message"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| event["params"].to_string());
                    return Err(Error::classify(msg));
                }
                Some("thread/realtime/closed") => {
                    self.buffered_events.push_back(event);
                    return Err(Error::Other(
                        "realtime session closed before SDP answer".into(),
                    ));
                }
                _ => self.buffered_events.push_back(event),
            }
        }
    }

    /// Call experimental `thread/realtime/stop` for `thread_id`.
    pub(crate) async fn stop(&mut self, thread_id: &str) -> Result<(), Error> {
        let params = RealtimeStopParams {
            thread_id: thread_id.to_owned(),
        };
        self.request(
            "thread/realtime/stop",
            serde_json::to_value(params).map_err(|e| Error::Other(e.to_string()))?,
        )
        .await?;
        Ok(())
    }

    /// Receive the next raw JSON-RPC notification in FIFO order.
    pub(crate) async fn next_event(&mut self) -> Option<Value> {
        if let Some(event) = self.buffered_events.pop_front() {
            return Some(event);
        }
        self.receiver.recv().await
    }

    /// Receive and parse the next known `thread/realtime/*` notification.
    pub(crate) async fn next_notification(
        &mut self,
    ) -> Result<Option<RealtimeNotification>, Error> {
        while let Some(event) = self.next_event().await {
            if let Some(notification) = RealtimeNotification::from_message(&event)? {
                return Ok(Some(notification));
            }
        }
        Ok(None)
    }

    /// Terminate the child app-server process.
    pub(crate) async fn shutdown(&mut self) -> io::Result<()> {
        self.child.kill().await
    }
}

#[cfg(test)]
#[path = "voice_realtime_codex_tests.rs"]
mod tests;

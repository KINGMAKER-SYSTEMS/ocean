//! xAI speech endpoints (voice phase 4) with OpenAI STT fallback (`whisper-1`).
//!
//! `POST /v1/voice/stt` and `POST /v1/voice/tts` let a surface transcribe or
//! synthesize speech without ever holding a provider key: the daemon resolves
//! the xAI credential (env `XAI_API_KEY` / auth.json `xai` block) per-request
//! via `ocean-providers`, then relays the result back. The surface proxy
//! forwards its `/api/stt` and `/api/tts` routes here.
//!
//! `POST /v1/voice/stt` tries xAI first and falls back to OpenAI `whisper-1`
//! (`resolve_openai_realtime_api_key`, dedicated realtime voice credential)
//! only when xAI is unconfigured or fails with a transport/timeout error or
//! 5xx; see `transcribe_with_fallback`.
//!
//! `POST /v1/voice/tts` walks the `[voice.tts]` providers (`speak`): a local
//! OpenAI-style speech server and/or xAI, xAI alone when nothing is set.
//!
//! The handler glue lives in `main.rs`; this module owns the pure pieces
//! (multipart builder, JSON body builder, upstream calls, fallback policy) so
//! they stay unit-testable without HTTP.

use std::{fmt, str::FromStr, sync::LazyLock, time::Duration};

use regex::Regex;
use reqwest::StatusCode;

use ocean_agent::VoiceTtsConfig;
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) const DEFAULT_VOICE: &str = "leo";
/// The longest text one speech request may carry. The apps send a sentence or two.
pub(crate) const MAX_TTS_TEXT_CHARS: usize = 8_000;
pub(crate) const MAX_STT_AUDIO_BYTES: usize = 12 * 1024 * 1024;
pub(crate) const XAI_STT_URL: &str = "https://api.x.ai/v1/stt";
pub(crate) const XAI_TTS_URL: &str = "https://api.x.ai/v1/tts";
const OPENAI_STT_URL: &str = "https://api.openai.com/v1/audio/transcriptions";
pub(crate) const OPENAI_STT_MODEL: &str = "whisper-1";
pub(crate) const OPENAI_STT_FIELDS: [(&str, &str); 3] = [
    ("model", OPENAI_STT_MODEL),
    ("language", "en"),
    ("response_format", "json"),
];
const MAX_UPSTREAM_ERROR_DETAIL: usize = 1024;

/// Shared deadline across xAI + OpenAI STT attempts in `POST /v1/voice/stt`.
/// Leaves headroom inside the Surface proxy's 120s `JSON_FORWARD_TIMEOUT` for
/// upload/relay overhead while keeping fallback room after an xAI timeout.
pub(crate) const STT_TOTAL_TIMEOUT: Duration = Duration::from_secs(95);

/// Per-provider STT attempt ceiling (leaves ~40s for OpenAI fallback inside
/// `STT_TOTAL_TIMEOUT` even if xAI hangs for its full attempt).
pub(crate) const STT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(55);

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("bounded reqwest client")
});
/// 48 s at most, so the xAI attempt after it still fits the Surface proxy's
/// 120 s. No proxy: a local server is never behind one.
static LOCAL_TTS_HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(48))
        .build()
        .expect("bounded local TTS client")
});
static STT_HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .build()
        .expect("bounded STT client")
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SttProviderId {
    Local,
    Xai,
    Openai,
}
impl SttProviderId {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "xai" => Some(Self::Xai),
            "openai" => Some(Self::Openai),
            _ => None,
        }
    }
}
impl FromStr for SttProviderId {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SttUpstreamError {
    Unavailable { status: u16 },
    Rejected { status: u16 },
    Misconfigured,
    Timeout,
    RequestFailed,
    InvalidResponse,
}
impl SttUpstreamError {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used when local STT provider wiring lands")
    )]
    pub(crate) fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::Unavailable { .. } | Self::Timeout | Self::RequestFailed
        )
    }
    pub(crate) fn describe(self, provider: SttProviderId) -> String {
        match self {
            Self::Unavailable { status } => {
                format!("{} STT unavailable ({status})", provider.label())
            }
            Self::Rejected { status } => {
                format!("{} STT rejected request ({status})", provider.label())
            }
            Self::Misconfigured => format!("{} STT is misconfigured", provider.label()),
            Self::Timeout => format!("{} STT timed out", provider.label()),
            Self::RequestFailed => format!("{} STT request failed", provider.label()),
            Self::InvalidResponse => {
                format!("{} STT returned an invalid response", provider.label())
            }
        }
    }
}
impl SttProviderId {
    fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Xai => "xAI",
            Self::Openai => "OpenAI",
        }
    }
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used when local STT provider wiring lands")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalSttKind {
    Openai,
    WhisperCpp,
}
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used when local STT provider wiring lands")
)]
impl LocalSttKind {
    pub(crate) fn from_config(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "openai" => Some(Self::Openai),
            "whisper.cpp" | "whispercpp" | "whisper_cpp" | "whisper-cpp" => Some(Self::WhisperCpp),
            _ => None,
        }
    }
}

const STT_BASE_TIMEOUT_SECS: u64 = 30;
const STT_MAX_TIMEOUT_SECS: u64 = 300;
const STT_WAV_BYTES_PER_SEC: usize = 32_000;

pub(crate) fn stt_timeout() -> Duration {
    Duration::from_secs(STT_BASE_TIMEOUT_SECS)
}
pub(crate) fn stt_timeout_for_clip_len(bytes: usize) -> Duration {
    // 30 s base plus estimated clip duration at 32 kB/s (16 kHz mono 16-bit WAV), capped at 5 min.
    let base = stt_timeout();
    let clip_secs = (bytes / STT_WAV_BYTES_PER_SEC) as u64;
    base.saturating_add(Duration::from_secs(clip_secs))
        .min(Duration::from_secs(STT_MAX_TIMEOUT_SECS).max(base))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SttAudioFormat {
    WebM,
    Wav,
}
impl SttAudioFormat {
    pub(crate) fn from_content_type(content_type: Option<&str>) -> Self {
        match content_type
            .and_then(|v| v.split(';').next())
            .map(str::trim)
        {
            Some("audio/wav" | "audio/x-wav" | "audio/wave") => Self::Wav,
            _ => Self::WebM,
        }
    }
    fn filename(self) -> &'static str {
        match self {
            Self::WebM => "clip.webm",
            Self::Wav => "clip.wav",
        }
    }
    fn openai_mime(self) -> &'static str {
        match self {
            Self::WebM => "audio/webm",
            Self::Wav => "audio/wav",
        }
    }

    fn mime(self) -> &'static str {
        match self {
            Self::WebM => "application/octet-stream",
            Self::Wav => "audio/wav",
        }
    }
}
#[derive(Debug, Deserialize)]
pub(crate) struct TtsRequest {
    pub text: String,
    #[serde(default)]
    pub voice: Option<String>,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used when local STT provider wiring lands")
)]
pub(crate) fn build_local_stt_form(
    audio: &[u8],
    format: SttAudioFormat,
    model: &str,
) -> Result<reqwest::multipart::Form, SttUpstreamError> {
    let part = reqwest::multipart::Part::bytes(audio.to_vec())
        .file_name(format.filename())
        .mime_str(format.mime())
        .map_err(|_| SttUpstreamError::Misconfigured)?;
    Ok(reqwest::multipart::Form::new()
        .part("file", part)
        .text("model", model.to_owned())
        .text("response_format", "json"))
}
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used when local STT provider wiring lands")
)]
pub(crate) fn build_whispercpp_stt_form(
    audio: &[u8],
    format: SttAudioFormat,
) -> Result<reqwest::multipart::Form, SttUpstreamError> {
    let part = reqwest::multipart::Part::bytes(audio.to_vec())
        .file_name(format.filename())
        .mime_str(format.mime())
        .map_err(|_| SttUpstreamError::Misconfigured)?;
    Ok(reqwest::multipart::Form::new().part("file", part))
}
pub(crate) fn build_stt_form(
    audio: &[u8],
    format: SttAudioFormat,
) -> Result<reqwest::multipart::Form, SttUpstreamError> {
    let part = reqwest::multipart::Part::bytes(audio.to_vec())
        .file_name(format.filename())
        .mime_str(format.mime())
        .map_err(|_| SttUpstreamError::Misconfigured)?;
    Ok(reqwest::multipart::Form::new()
        .part("file", part)
        .text("model", "grok-stt")
        .text("language", "en")
        .text("response_format", "json"))
}
/// Build OpenAI's transcription multipart request without changing xAI metadata.
pub(crate) fn build_openai_stt_form(
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<reqwest::multipart::Form, String> {
    let part = reqwest::multipart::Part::bytes(audio_bytes.to_vec())
        .file_name(format.filename())
        .mime_str(format.openai_mime())
        .map_err(|e| format!("multipart mime: {e}"))?;
    let mut form = reqwest::multipart::Form::new().part("file", part);
    for (name, value) in OPENAI_STT_FIELDS {
        form = form.text(name, value);
    }
    Ok(form)
}

/// Build the JSON body for xAI TTS. Replicates the surface proxy's exact shape:
/// model `grok-tts`, text, voice, language `en`, response_format `mp3`.
///
/// Exposed for unit testing; the handler uses this to build the body before
/// calling the provider in [`speak`].
pub(crate) fn build_tts_body(text: &str, voice: &str) -> Value {
    json!({"model":"grok-tts","text":text,"voice":voice,"language":"en","response_format":"mp3"})
}
pub(crate) fn stt_text(payload: &Value) -> String {
    payload
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// STT failures retain enough structure for a separate route-level fallback policy.
#[derive(Debug)]
pub(crate) enum SttError {
    Request(String),
    Transport(String),
    Status { status: StatusCode, detail: String },
    Malformed(String),
}

impl SttError {
    pub(crate) fn warrants_fallback(&self) -> bool {
        match self {
            Self::Transport(_) => true,
            Self::Status { status, .. } => status.is_server_error(),
            Self::Request(_) | Self::Malformed(_) => false,
        }
    }
}

impl SttError {
    /// Adapt an xAI upstream failure to the fallback policy: timeouts, transport
    /// failures and 5xx may fall back; 4xx (including 429) and bad requests or
    /// responses may not. The message is the sanitized xAI description.
    pub(crate) fn from_xai(err: SttUpstreamError) -> Self {
        let detail = err.describe(SttProviderId::Xai);
        match err {
            SttUpstreamError::Unavailable { status } | SttUpstreamError::Rejected { status } => {
                match StatusCode::from_u16(status) {
                    Ok(status) => Self::Status { status, detail },
                    Err(_) => Self::Transport(detail),
                }
            }
            SttUpstreamError::Timeout | SttUpstreamError::RequestFailed => Self::Transport(detail),
            SttUpstreamError::Misconfigured => Self::Request(detail),
            SttUpstreamError::InvalidResponse => Self::Malformed(detail),
        }
    }
}

impl fmt::Display for SttError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(detail) => write!(f, "stt request failed: {detail}"),
            Self::Transport(detail) => write!(f, "stt upstream request failed: {detail}"),
            Self::Status { status, detail } => {
                write!(f, "stt upstream failed ({status}): {detail}")
            }
            Self::Malformed(detail) => write!(f, "stt upstream response was not JSON: {detail}"),
        }
    }
}

/// Error returned when neither STT provider has a credential configured.
pub(crate) const NO_STT_CREDENTIAL_ERROR: &str = "no STT credential configured: xAI (XAI_API_KEY / auth.json xai block) or OpenAI voice (OCEAN_OPENAI_REALTIME_API_KEY / OPENAI_REALTIME_API_KEY / auth.json openai-realtime block)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SttProvider {
    Xai,
    OpenAi,
}

impl SttProvider {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Xai => "xai",
            Self::OpenAi => "openai",
        }
    }
}

/// Result of the xAI-first, OpenAI-fallback STT chain.
#[derive(Debug)]
pub(crate) enum SttOutcome {
    Transcribed { provider: SttProvider, text: String },
    NoCredential,
    Failed { error: String },
}

/// Try xAI first; fall back to OpenAI when xAI has no key or fails with a
/// transport error / 5xx and an OpenAI key exists. Other xAI errors (4xx,
/// request, malformed) are returned as-is without calling OpenAI. Upstream
/// calls are injected so the order is testable without network traffic.
pub(crate) async fn transcribe_with_fallback<X, XFut, O, OFut>(
    xai_key: Option<String>,
    openai_key: Option<String>,
    xai: X,
    openai: O,
) -> SttOutcome
where
    X: FnOnce(String) -> XFut,
    XFut: std::future::Future<Output = Result<String, SttError>>,
    O: FnOnce(String) -> OFut,
    OFut: std::future::Future<Output = Result<String, SttError>>,
{
    let mut xai_failure: Option<String> = None;
    if let Some(key) = xai_key {
        match xai(key).await {
            Ok(text) => {
                tracing::info!(provider = "xai", "voice stt answered");
                return SttOutcome::Transcribed {
                    provider: SttProvider::Xai,
                    text,
                };
            }
            Err(err) if err.warrants_fallback() && openai_key.is_some() => {
                tracing::warn!(error = %err, "xai stt failed; falling back to openai");
                xai_failure = Some(err.to_string());
            }
            Err(err) => {
                return SttOutcome::Failed {
                    error: format!("xAI: {err}"),
                };
            }
        }
    }
    let Some(key) = openai_key else {
        return SttOutcome::NoCredential;
    };
    match openai(key).await {
        Ok(text) => {
            tracing::info!(provider = "openai", "voice stt answered");
            SttOutcome::Transcribed {
                provider: SttProvider::OpenAi,
                text,
            }
        }
        Err(err) => SttOutcome::Failed {
            error: match xai_failure {
                Some(xai_err) => format!("xAI: {xai_err}; OpenAI: {err}"),
                None => format!("OpenAI: {err}"),
            },
        },
    }
}

/// Map an STT outcome to the HTTP status and JSON body of `POST /v1/voice/stt`.
pub(crate) fn stt_response(outcome: SttOutcome) -> (StatusCode, Value) {
    match outcome {
        SttOutcome::Transcribed { provider, text } => {
            tracing::debug!(provider = provider.as_str(), "voice stt response");
            (StatusCode::OK, json!({ "text": text }))
        }
        SttOutcome::NoCredential => (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": NO_STT_CREDENTIAL_ERROR }),
        ),
        SttOutcome::Failed { error } => {
            tracing::warn!(error = %error, "stt upstream failed");
            (StatusCode::BAD_GATEWAY, json!({ "error": error }))
        }
    }
}

/// Bound echoed error details by Unicode characters, never splitting UTF-8.
fn bounded_detail(body: &str) -> String {
    let mut chars = body.trim().chars();
    let mut detail: String = chars.by_ref().take(MAX_UPSTREAM_ERROR_DETAIL).collect();
    if chars.next().is_some() {
        detail.push_str("...");
    }
    detail
}

/// Strip credentials, signed links, auth headers, secret key-value fields, and
/// long opaque tokens from upstream error text before bounding for logs or
/// client error responses.
fn sanitize_upstream_error(raw: &str, api_key: &str) -> String {
    static URL_USERINFO_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(https?://)[^/\s@]+@").expect("valid regex"));
    static URL_QUERY_FRAG_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b(https?://[^\s?#"'<>]+)[?#][^\s"'<>]*"#).expect("valid regex")
    });
    static AUTH_SCHEME_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b(Bearer|Basic)([ \t]+)([^\s"';,<>]+)"#).expect("valid regex")
    });
    static SECRET_KV_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)(["']?)([a-z0-9_-]*(?:_key|token|secret|password|signature|cookie)|key)(["']?)(\s*[=:]\s*)(?:"([^"]*)"|'([^']*)'|(\[REDACTED\]|[^\s;,&<>}\]]+))"#,
        )
        .expect("valid regex")
    });
    static LONG_TOKEN_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b[A-Za-z0-9_\-]{32,}\b").expect("valid regex"));

    let mut sanitized = if api_key.is_empty() {
        raw.to_owned()
    } else {
        raw.replace(api_key, "[REDACTED]")
    };
    sanitized = URL_USERINFO_RE
        .replace_all(&sanitized, "${1}[REDACTED]@")
        .into_owned();
    sanitized = URL_QUERY_FRAG_RE
        .replace_all(&sanitized, "${1}")
        .into_owned();
    sanitized = AUTH_SCHEME_RE
        .replace_all(&sanitized, |caps: &regex::Captures<'_>| {
            if &caps[3] == "[REDACTED]" {
                caps[0].to_owned()
            } else {
                format!("{}{}[REDACTED]", &caps[1], &caps[2])
            }
        })
        .into_owned();
    sanitized = SECRET_KV_RE
        .replace_all(&sanitized, |caps: &regex::Captures<'_>| {
            if caps.get(7).map(|m| m.as_str()) == Some("[REDACTED]") {
                return caps[0].to_owned();
            }
            let quote = if caps.get(5).is_some() {
                "\""
            } else if caps.get(6).is_some() {
                "'"
            } else {
                ""
            };
            format!(
                "{}{}{}{}{quote}[REDACTED]{quote}",
                &caps[1], &caps[2], &caps[3], &caps[4]
            )
        })
        .into_owned();
    sanitized = LONG_TOKEN_RE
        .replace_all(&sanitized, "[REDACTED]")
        .into_owned();
    bounded_detail(&sanitized)
}

async fn post_stt_form(
    client: &reqwest::Client,
    provider: &'static str,
    url: &str,
    api_key: &str,
    form: reqwest::multipart::Form,
) -> Result<String, SttError> {
    let resp = client
        .post(url)
        .bearer_auth(api_key)
        .multipart(form)
        .send()
        .await
        .map_err(|e| {
            let is_builder = e.is_builder();
            let detail = sanitize_upstream_error(&e.without_url().to_string(), api_key);
            if is_builder {
                SttError::Request(detail)
            } else {
                SttError::Transport(detail)
            }
        })?;
    let status = resp.status();
    // Classify HTTP errors directly from the status line without reading or
    // forwarding provider-controlled bodies: a truncated/stalled 4xx body must
    // preserve its definite 4xx status (never downgrade to Transport and trigger
    // fallback), and raw upstream error text must never reach logs or clients.
    if !status.is_success() {
        return Err(SttError::Status {
            status,
            detail: format!("{provider} transcription endpoint returned an error"),
        });
    }
    let body = resp.bytes().await.map_err(|e| {
        SttError::Transport(sanitize_upstream_error(
            &e.without_url().to_string(),
            api_key,
        ))
    })?;
    let payload: Value = serde_json::from_slice(&body)
        .map_err(|e| SttError::Malformed(sanitize_upstream_error(&e.to_string(), api_key)))?;
    Ok(stt_text(&payload))
}

pub(crate) async fn stt_post(
    url: &str,
    api_key: &str,
    form: reqwest::multipart::Form,
    timeout: Duration,
) -> Result<Value, SttUpstreamError> {
    let mut req = STT_HTTP.post(url).multipart(form).timeout(timeout);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }
    let response = req.send().await.map_err(|e| {
        if e.is_timeout() {
            SttUpstreamError::Timeout
        } else if e.is_builder() {
            SttUpstreamError::Misconfigured
        } else {
            SttUpstreamError::RequestFailed
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        return Err(if status == StatusCode::REQUEST_TIMEOUT {
            SttUpstreamError::Timeout
        } else if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            SttUpstreamError::Unavailable { status: code }
        } else if status.is_client_error() || status.is_redirection() {
            SttUpstreamError::Rejected { status: code }
        } else {
            SttUpstreamError::Unavailable { status: code }
        });
    }
    let body = response.bytes().await.map_err(|e| {
        if e.is_timeout() {
            SttUpstreamError::Timeout
        } else {
            SttUpstreamError::RequestFailed
        }
    })?;
    serde_json::from_slice(&body).map_err(|_| SttUpstreamError::InvalidResponse)
}

/// POST raw audio bytes to the configured STT endpoint and return the transcribed text.
pub(crate) async fn transcribe(
    api_key: &str,
    audio: &[u8],
    format: SttAudioFormat,
    stt_url: &str,
    timeout: Duration,
) -> Result<String, SttUpstreamError> {
    let form = build_stt_form(audio, format)?;
    Ok(stt_text(&stt_post(stt_url, api_key, form, timeout).await?))
}

/// POST raw audio bytes to OpenAI's audio transcription endpoint (`whisper-1`, fallback provider).
pub(crate) async fn transcribe_openai(
    api_key: &str,
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<String, SttError> {
    transcribe_openai_at(&HTTP, OPENAI_STT_URL, api_key, audio_bytes, format).await
}

pub(crate) async fn transcribe_openai_at(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<String, SttError> {
    let form = build_openai_stt_form(audio_bytes, format).map_err(SttError::Request)?;
    post_stt_form(client, "openai", url, api_key, form).await
}

/// Body of the OpenAI-style `POST /v1/audio/speech` that local servers answer.
/// The caller's `voice` is an xAI voice name, so it never reaches them.
/// `tts-1` and `alloy` are the names those servers accept when none is set.
fn build_local_tts_body(cfg: &VoiceTtsConfig, text: &str) -> Value {
    json!({
        "model": cfg.local_model.as_deref().unwrap_or("tts-1"),
        "input": text,
        "voice": cfg.local_voice.as_deref().unwrap_or("alloy"),
        "response_format": "wav",
    })
}

/// Reply audio, its content type, and the provider that spoke it.
#[derive(Debug)]
pub(crate) struct Speech {
    pub(crate) audio: Vec<u8>,
    pub(crate) content_type: String,
    pub(crate) provider: &'static str,
}

#[derive(Debug)]
struct TtsError {
    detail: String,
    /// False only when the provider refused this request (4xx): the text is
    /// then not sent on to anyone else.
    try_next: bool,
}

/// Why nobody speaks when `[voice.tts]` names no usable provider.
pub(crate) const NO_TTS: &str = "[voice.tts] in ocean.toml cannot be used";

/// Read `text` aloud with the first `[voice.tts]` provider that can. Errors are
/// the status and message for the caller; no key or provider body is in them.
pub(crate) async fn speak(
    cfg: &VoiceTtsConfig,
    xai_url: &str,
    xai_key: Option<String>,
    text: &str,
    voice: &str,
) -> Result<Speech, (StatusCode, String)> {
    let chain = cfg.effective_providers();
    if chain.is_empty() {
        return Err((StatusCode::SERVICE_UNAVAILABLE, NO_TTS.into()));
    }
    if !chain.contains(&"local") && xai_key.is_none() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "no xAI credential configured (XAI_API_KEY / auth.json xai block)".into(),
        ));
    }
    if text.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "text required".into()));
    }
    let mut failures: Vec<String> = Vec::new();
    for name in &chain {
        let (provider, result) = match (*name, &cfg.local_url, &xai_key) {
            ("local", Some(base), _) => {
                let url = format!("{}/v1/audio/speech", base.trim_end_matches('/'));
                let request = LOCAL_TTS_HTTP
                    .post(url)
                    .json(&build_local_tts_body(cfg, text));
                (
                    "local",
                    fetch_speech(request, "audio/wav")
                        .await
                        .and_then(audio_only),
                )
            }
            ("xai", _, Some(key)) => {
                let request = HTTP
                    .post(xai_url)
                    .bearer_auth(key)
                    .json(&build_tts_body(text, voice));
                ("xai", fetch_speech(request, "audio/mpeg").await)
            }
            _ => {
                failures.push(format!("{name}: not configured"));
                continue;
            }
        };
        match result {
            Ok((audio, content_type)) => {
                tracing::info!(provider, "voice tts answered");
                return Ok(Speech {
                    audio,
                    content_type,
                    provider,
                });
            }
            Err(err) => {
                tracing::warn!(provider, error = %err.detail, "tts upstream failed");
                failures.push(if chain.len() == 1 {
                    err.detail
                } else {
                    format!("{provider}: {}", err.detail)
                });
                if !err.try_next {
                    break;
                }
            }
        }
    }
    Err((StatusCode::BAD_GATEWAY, failures.join("; ")))
}

/// Send one TTS request; returns the audio bytes and content type.
async fn fetch_speech(
    request: reqwest::RequestBuilder,
    default_type: &str,
) -> Result<(Vec<u8>, String), TtsError> {
    let unreachable = |detail: &str| TtsError {
        detail: detail.to_string(),
        try_next: true,
    };
    let resp = request
        .send()
        .await
        .map_err(|_| unreachable("tts upstream request failed"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(TtsError {
            detail: format!("tts upstream failed ({status})"),
            try_next: !status.is_client_error(),
        });
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or(default_type)
        .to_string();
    let audio = resp
        .bytes()
        .await
        .map_err(|_| unreachable("tts upstream response failed"))?
        .to_vec();
    Ok((audio, content_type))
}

/// A wrong `local_url` can answer 200 with a web page. That is no reply to play.
fn audio_only(speech: (Vec<u8>, String)) -> Result<(Vec<u8>, String), TtsError> {
    let (audio, content_type) = &speech;
    let kind = content_type.trim().to_ascii_lowercase();
    if audio.is_empty()
        || !(kind.starts_with("audio/") || kind.starts_with("application/octet-stream"))
    {
        return Err(TtsError {
            detail: "tts upstream returned no audio".into(),
            try_next: true,
        });
    }
    Ok(speech)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
        use tokio::io::AsyncReadExt;

        let mut request = Vec::new();
        let header_end = loop {
            let mut chunk = [0; 1024];
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "request ended before headers");
            request.extend_from_slice(&chunk[..n]);
            if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let headers = String::from_utf8_lossy(&request[..header_end]);
        let length = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length: ")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        let already = request.len().saturating_sub(header_end);
        request.resize(header_end + length, 0);
        if already < length {
            stream
                .read_exact(&mut request[header_end + already..])
                .await
                .unwrap();
        }
        request
    }

    #[test]
    fn upstream_errors_are_sanitized_and_classified() {
        let error = SttUpstreamError::Unavailable { status: 503 };
        assert!(error.is_retryable());
        assert_eq!(
            error.describe(SttProviderId::Xai),
            "xAI STT unavailable (503)"
        );
        assert!(!SttUpstreamError::Rejected { status: 415 }.is_retryable());
        assert!(SttUpstreamError::Unavailable { status: 503 }.is_retryable());
        assert!(SttUpstreamError::Timeout.is_retryable());
        assert!(SttUpstreamError::RequestFailed.is_retryable());
        assert!(!SttUpstreamError::Misconfigured.is_retryable());
        assert!(!SttUpstreamError::InvalidResponse.is_retryable());
    }
    #[test]
    fn provider_parse_and_config() {
        assert_eq!(SttProviderId::parse("OpenAI"), Some(SttProviderId::Openai));
        assert_eq!(SttProviderId::parse(" local "), Some(SttProviderId::Local));
        assert_eq!(SttProviderId::parse("xai"), Some(SttProviderId::Xai));
        assert_eq!(SttProviderId::parse("other"), None);
        assert_eq!(
            LocalSttKind::from_config("openai"),
            Some(LocalSttKind::Openai)
        );
        assert_eq!(
            LocalSttKind::from_config("whisper.cpp"),
            Some(LocalSttKind::WhisperCpp)
        );
        assert_eq!(LocalSttKind::from_config("unknown"), None);
    }
    #[test]
    fn timeout_scales_by_wav_clip_size() {
        assert_eq!(stt_timeout(), Duration::from_secs(30));
        assert_eq!(stt_timeout_for_clip_len(0), Duration::from_secs(30));
        assert_eq!(stt_timeout_for_clip_len(32_000), Duration::from_secs(31));
        assert_eq!(stt_timeout_for_clip_len(320_000), Duration::from_secs(40));
        assert_eq!(stt_timeout_for_clip_len(640_000), Duration::from_secs(50));
        assert_eq!(
            stt_timeout_for_clip_len(9_600_000),
            Duration::from_secs(300)
        );
        assert_eq!(
            stt_timeout_for_clip_len(MAX_STT_AUDIO_BYTES),
            Duration::from_secs(300)
        );
    }
    #[test]
    fn form_builders_build_forms() {
        assert!(build_local_stt_form(b"a", SttAudioFormat::Wav, "configured-model").is_ok());
        assert!(build_whispercpp_stt_form(b"a", SttAudioFormat::Wav).is_ok());
    }
    #[tokio::test]
    async fn stt_http_statuses_have_retry_policy_classification() {
        use tokio::{io::AsyncWriteExt, net::TcpListener};
        for (code, reason, expected) in [
            (408, "Request Timeout", SttUpstreamError::Timeout),
            (
                429,
                "Too Many Requests",
                SttUpstreamError::Unavailable { status: 429 },
            ),
            (
                503,
                "Service Unavailable",
                SttUpstreamError::Unavailable { status: 503 },
            ),
            (302, "Found", SttUpstreamError::Rejected { status: 302 }),
            (
                415,
                "Unsupported Media Type",
                SttUpstreamError::Rejected { status: 415 },
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let _ = read_http_request(&mut stream).await;
                let response = format!(
                    "HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                let _ = stream.shutdown().await;
            });
            let result = stt_post(
                &format!("http://{addr}/"),
                "key",
                reqwest::multipart::Form::new(),
                Duration::from_secs(2),
            )
            .await;
            assert_eq!(result.unwrap_err(), expected);
            server.await.unwrap();
        }
    }
    #[tokio::test]
    async fn transcribe_accepts_injected_mock_url() {
        use tokio::{io::AsyncWriteExt, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_http_request(&mut stream).await;
            let raw = String::from_utf8_lossy(&request);
            assert!(raw.contains("POST /stt HTTP/1.1"));
            assert!(raw.contains("grok-stt"));
            assert!(raw.contains("clip.wav"));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"text\":\"hello\"}").await.unwrap();
            let _ = stream.shutdown().await;
        });
        assert_eq!(
            transcribe(
                "test",
                b"audio",
                SttAudioFormat::Wav,
                &format!("http://{addr}/stt"),
                Duration::from_secs(2)
            )
            .await
            .unwrap(),
            "hello"
        );
        server.await.unwrap();
    }
    #[test]
    fn existing_stt_helpers() {
        assert_eq!(stt_text(&json!({})), "");
        assert_eq!(
            SttAudioFormat::from_content_type(Some("audio/wav; charset=binary")),
            SttAudioFormat::Wav
        );
        assert_eq!(build_tts_body("hi", "rex")["voice"], "rex");
    }
}

#[cfg(test)]
#[path = "../tests/voice_speech/openai_client.rs"]
mod openai_client_tests;

#[cfg(test)]
#[path = "../tests/voice_speech/fallback.rs"]
mod fallback_tests;

#[cfg(test)]
#[path = "../tests/voice_speech/xai_form.rs"]
mod xai_form_tests;

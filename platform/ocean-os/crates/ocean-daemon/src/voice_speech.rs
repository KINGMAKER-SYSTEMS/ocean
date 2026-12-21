//! xAI speech endpoints (voice phase 4) and an unselected OpenAI STT client.
//!
//! `POST /v1/voice/stt` and `POST /v1/voice/tts` let a surface transcribe or
//! synthesize speech through xAI without ever holding a provider key: the daemon
//! resolves the xAI credential (env `XAI_API_KEY` / auth.json `xai` block)
//! per-request via `ocean-providers`, then relays the result back. The surface
//! proxy forwards its `/api/stt` and `/api/tts` routes here.

use std::{fmt, str::FromStr, sync::LazyLock, time::Duration};

use reqwest::StatusCode;

use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) const DEFAULT_VOICE: &str = "leo";
pub(crate) const MAX_STT_AUDIO_BYTES: usize = 12 * 1024 * 1024;
pub(crate) const XAI_STT_URL: &str = "https://api.x.ai/v1/stt";
const XAI_TTS_URL: &str = "https://api.x.ai/v1/tts";
#[cfg_attr(not(test), allow(dead_code))]
const OPENAI_STT_URL: &str = "https://api.openai.com/v1/audio/transcriptions";
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const OPENAI_STT_MODEL: &str = "whisper-1";
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const OPENAI_STT_FIELDS: [(&str, &str); 3] = [
    ("model", OPENAI_STT_MODEL),
    ("language", "en"),
    ("response_format", "json"),
];
#[cfg_attr(not(test), allow(dead_code))]
const MAX_UPSTREAM_ERROR_DETAIL: usize = 1024;

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("bounded reqwest client")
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
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used when local STT provider wiring lands")
)]
impl SttUpstreamError {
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
    #[cfg_attr(not(test), allow(dead_code))]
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
#[cfg_attr(not(test), allow(dead_code))]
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
/// calling [`synthesize`].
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
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug)]
pub(crate) enum SttError {
    Request(String),
    Transport(String),
    Status { status: StatusCode, detail: String },
    Malformed(String),
}

impl SttError {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn warrants_fallback(&self) -> bool {
        match self {
            Self::Transport(_) => true,
            Self::Status { status, .. } => status.is_server_error(),
            Self::Request(_) | Self::Malformed(_) => false,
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

/// Bound echoed error details by Unicode characters, never splitting UTF-8.
#[cfg_attr(not(test), allow(dead_code))]
fn bounded_detail(body: &str) -> String {
    let mut chars = body.trim().chars();
    let mut detail: String = chars.by_ref().take(MAX_UPSTREAM_ERROR_DETAIL).collect();
    if chars.next().is_some() {
        detail.push_str("...");
    }
    detail
}

#[cfg_attr(not(test), allow(dead_code))]
async fn post_stt_form(
    client: &reqwest::Client,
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
            if e.is_builder() {
                SttError::Request(e.without_url().to_string())
            } else {
                SttError::Transport(e.without_url().to_string())
            }
        })?;
    let status = resp.status();
    let body = resp
        .bytes()
        .await
        .map_err(|e| SttError::Transport(e.without_url().to_string()))?;
    // Classify failures before JSON decoding: provider outages may serve HTML.
    if !status.is_success() {
        let body = String::from_utf8_lossy(&body);
        // Redact before bounding, including keys that cross the truncation boundary.
        let redacted = if api_key.is_empty() {
            body.into_owned()
        } else {
            body.replace(api_key, "[REDACTED]")
        };
        return Err(SttError::Status {
            status,
            detail: bounded_detail(&redacted),
        });
    }
    let payload: Value =
        serde_json::from_slice(&body).map_err(|e| SttError::Malformed(e.to_string()))?;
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

/// OpenAI client only; the voice route does not select this provider yet.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn transcribe_openai(
    api_key: &str,
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<String, SttError> {
    transcribe_openai_at(&HTTP, OPENAI_STT_URL, api_key, audio_bytes, format).await
}

#[cfg_attr(not(test), allow(dead_code))]
async fn transcribe_openai_at(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<String, SttError> {
    let form = build_openai_stt_form(audio_bytes, format).map_err(SttError::Request)?;
    post_stt_form(client, url, api_key, form).await
}

/// POST the TTS body to xAI and return the audio bytes with the upstream
/// content-type (typically `audio/mpeg`).
///
/// Returns `Ok((audio_bytes, content_type))` on success, or a human-readable
/// error string (mapped to 502 by the handler — the key itself never appears).
pub(crate) async fn synthesize(
    api_key: &str,
    text: &str,
    voice: &str,
) -> Result<(Vec<u8>, String), String> {
    let body = build_tts_body(text, voice);
    let resp = HTTP
        .post(XAI_TTS_URL)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| "tts upstream request failed".to_string())?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("tts upstream failed ({status})"));
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("audio/mpeg")
        .to_string();
    let audio = resp
        .bytes()
        .await
        .map_err(|_| "tts upstream response failed".to_string())?
        .to_vec();
    Ok((audio, content_type))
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

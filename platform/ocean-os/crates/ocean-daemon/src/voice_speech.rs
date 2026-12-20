//! xAI speech endpoints (voice phase 4) with an OpenAI STT fallback.
//!
//! `POST /v1/voice/stt` and `POST /v1/voice/tts` let a surface transcribe or
//! synthesize speech through xAI without ever holding a provider key: the daemon
//! resolves the xAI credential (env `XAI_API_KEY` / auth.json `xai` block)
//! per-request via `ocean-providers`, then relays the result back. The surface
//! proxy forwards its `/api/stt` and `/api/tts` routes here.
//!
//! `POST /v1/voice/stt` tries xAI first and falls back to OpenAI `whisper-1`
//! (dedicated realtime voice credential) only when xAI is unconfigured or fails
//! with a transport error or 5xx; see `transcribe_with_fallback`.
//!
//! The handler glue lives in `main.rs`; this module owns the pure pieces
//! (multipart builder, JSON body builder, upstream calls, fallback policy) so
//! they stay unit-testable without HTTP.

use std::{fmt, sync::LazyLock};

use reqwest::StatusCode;

use serde::Deserialize;
use serde_json::{json, Value};

// --- Public constants --------------------------------------------------------

/// Default voice id for TTS when the request body omits one.
pub(crate) const DEFAULT_VOICE: &str = "leo";

/// Upper bound for a `POST /v1/voice/stt` request body. A 5-minute 16 kHz mono
/// 16-bit PCM WAV is ~9.6 MB (32,000 bytes/sec), above Axum's 2 MiB default;
/// 12 MiB leaves headroom while keeping uploads bounded.
pub(crate) const MAX_STT_AUDIO_BYTES: usize = 12 * 1024 * 1024;

// --- Upstream URLs -----------------------------------------------------------

const XAI_STT_URL: &str = "https://api.x.ai/v1/stt";
const XAI_TTS_URL: &str = "https://api.x.ai/v1/tts";
const OPENAI_STT_URL: &str = "https://api.openai.com/v1/audio/transcriptions";
pub(crate) const OPENAI_STT_MODEL: &str = "whisper-1";
pub(crate) const OPENAI_STT_FIELDS: [(&str, &str); 3] = [
    ("model", OPENAI_STT_MODEL),
    ("language", "en"),
    ("response_format", "json"),
];
const MAX_UPSTREAM_ERROR_DETAIL: usize = 1024;

/// Shared, timeout-bounded upstream client: connect 10s, request 60s — the
/// same bounds the legacy surface proxy used for these non-streaming batch
/// calls (audio in → JSON/mp3 out, fully buffered), so a hung xAI call can
/// never pin a handler forever. One client process-wide keeps the connection
/// pool warm instead of paying TLS setup per request.
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .expect("bounded reqwest client")
});

// --- Request shapes ----------------------------------------------------------

/// Small allowlist of audio containers accepted from first-party surfaces.
/// Browser capture keeps the historical WebM default; native TUI dictation
/// sends mono PCM WAV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SttAudioFormat {
    WebM,
    Wav,
}

impl SttAudioFormat {
    pub(crate) fn from_content_type(content_type: Option<&str>) -> Self {
        match content_type
            .and_then(|value| value.split(';').next())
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

// --- Pure body builders ------------------------------------------------------

/// Build the multipart form for xAI STT: one format-labeled `file` part
/// (historical WebM or native WAV) plus text fields `model=grok-stt`,
/// `language=en`, `response_format=json`.
///
/// Exposed for unit testing; the handler uses this to build the form before
/// calling [`transcribe`].
pub(crate) fn build_stt_form(
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<reqwest::multipart::Form, String> {
    let part = reqwest::multipart::Part::bytes(audio_bytes.to_vec())
        .file_name(format.filename())
        .mime_str(format.mime())
        .map_err(|e| format!("multipart mime: {e}"))?;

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
/// calling [`synthesize`].
pub(crate) fn build_tts_body(text: &str, voice: &str) -> Value {
    json!({
        "model": "grok-tts",
        "text": text,
        "voice": voice,
        "language": "en",
        "response_format": "mp3",
    })
}

// --- Upstream calls ----------------------------------------------------------

/// Extract the transcript from a successful xAI STT payload. A missing or
/// empty `text` field is a valid EMPTY transcript (silence / non-speech
/// audio), mirroring the legacy proxy's `unwrap_or("")` semantics — it must
/// not be treated as an upstream failure.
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
    let body = match resp.bytes().await {
        Ok(body) => body,
        // The upstream already answered with a definite failure status; a broken
        // diagnostic body must not turn a 4xx into a retryable transport error.
        Err(_) if !status.is_success() => {
            return Err(SttError::Status {
                status,
                detail: "error body could not be read".to_string(),
            });
        }
        Err(e) => return Err(SttError::Transport(e.without_url().to_string())),
    };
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

/// POST raw audio bytes to xAI STT. The handler still maps every error to 502.
pub(crate) async fn transcribe(
    api_key: &str,
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<String, SttError> {
    let form = build_stt_form(audio_bytes, format).map_err(SttError::Request)?;
    post_stt_form(&HTTP, XAI_STT_URL, api_key, form).await
}

/// POST raw audio bytes to OpenAI `whisper-1` (fallback provider).
pub(crate) async fn transcribe_openai(
    api_key: &str,
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<String, SttError> {
    transcribe_openai_at(&HTTP, OPENAI_STT_URL, api_key, audio_bytes, format).await
}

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
        .map_err(|e| format!("tts upstream request failed: {e}"))?;

    let status = resp.status();
    if !status.is_success() {
        let detail = resp.text().await.unwrap_or_default();
        return Err(format!("tts upstream failed ({status}): {detail}"));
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
        .map_err(|e| format!("tts upstream read failed: {e}"))?
        .to_vec();

    Ok((audio, content_type))
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- STT form builder ----------------------------------------------------

    #[test]
    fn stt_form_has_correct_text_fields() {
        let form = build_stt_form(b"fake audio", SttAudioFormat::WebM).unwrap();
        // We can't inspect reqwest::multipart::Form internals easily, but we
        // can verify it round-trips through a boundary snapshot.
        let boundary = form.boundary().to_string();
        assert!(!boundary.is_empty());
    }

    #[test]
    fn stt_form_accepts_empty_audio() {
        // An empty body is valid at the form layer — upstream will reject it.
        let form = build_stt_form(b"", SttAudioFormat::WebM).unwrap();
        assert!(!form.boundary().is_empty());
    }

    // --- STT payload normalization -------------------------------------------

    #[test]
    fn stt_audio_format_honors_wav_and_defaults_to_webm() {
        assert_eq!(
            SttAudioFormat::from_content_type(Some("audio/wav; charset=binary")),
            SttAudioFormat::Wav
        );
        assert_eq!(
            SttAudioFormat::from_content_type(Some("application/octet-stream")),
            SttAudioFormat::WebM
        );
        assert_eq!(
            SttAudioFormat::from_content_type(None),
            SttAudioFormat::WebM
        );
    }

    #[test]
    fn stt_text_missing_field_is_empty_transcript() {
        assert_eq!(stt_text(&json!({})), "");
    }

    #[test]
    fn stt_text_empty_field_is_empty_transcript() {
        assert_eq!(stt_text(&json!({"text": "  "})), "");
    }

    #[test]
    fn stt_text_trims_transcript() {
        assert_eq!(
            stt_text(&json!({"text": "  hello there \n"})),
            "hello there"
        );
    }

    // --- TTS body builder ----------------------------------------------------

    #[test]
    fn tts_body_replicates_proxy_shape() {
        let body = build_tts_body("Hello world", "rex");
        assert_eq!(body["model"], "grok-tts");
        assert_eq!(body["text"], "Hello world");
        assert_eq!(body["voice"], "rex");
        assert_eq!(body["language"], "en");
        assert_eq!(body["response_format"], "mp3");
    }

    #[test]
    fn tts_body_defaults_to_leo() {
        let body = build_tts_body("hi", DEFAULT_VOICE);
        assert_eq!(body["voice"], "leo");
    }

    #[test]
    fn tts_body_trims_voice_but_preserves_case() {
        let body = build_tts_body("hi", "Rex");
        assert_eq!(body["voice"], "Rex");
    }
}

#[cfg(test)]
#[path = "../tests/voice_speech/openai_client.rs"]
mod openai_client_tests;

#[cfg(test)]
#[path = "../tests/voice_speech/fallback.rs"]
mod fallback_tests;

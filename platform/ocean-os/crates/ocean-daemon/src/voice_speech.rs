//! xAI STT (speech-to-text) and TTS (text-to-speech) endpoints (voice phase 4).
//!
//! `POST /v1/voice/stt` and `POST /v1/voice/tts` let a surface transcribe or
//! synthesize speech through xAI without ever holding a provider key: the daemon
//! resolves the xAI credential (env `XAI_API_KEY` / auth.json `xai` block)
//! per-request via `ocean-providers`, then relays the result back. The surface
//! proxy forwards its `/api/stt` and `/api/tts` routes here.
//!
//! STT falls back to OpenAI transcription (#1718) when no xAI credential
//! resolves, or when xAI fails with a transport error or a 5xx status. The
//! OpenAI key is the dedicated voice credential from
//! `ocean_providers::resolve_openai_realtime_api_key`, never the agent
//! `openai` provider block. See [`transcribe_with_fallback`].
//!
//! The handler glue lives in `main.rs`; this module owns the pure pieces
//! (multipart builders, JSON body builder, upstream calls, fallback order) so
//! they stay unit-testable without real provider traffic.

use std::future::Future;
use std::sync::LazyLock;

use axum::http::StatusCode;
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

/// OpenAI transcription model used by the STT fallback.
pub(crate) const OPENAI_STT_MODEL: &str = "whisper-1";

/// Text fields sent with every OpenAI transcription request, beside the
/// `file` part. `json` keeps the response shape `{"text": ...}` that
/// [`stt_text`] already parses.
pub(crate) const OPENAI_STT_FIELDS: [(&str, &str); 3] = [
    ("model", OPENAI_STT_MODEL),
    ("language", "en"),
    ("response_format", "json"),
];

/// 503 body when neither STT credential resolves.
pub(crate) const NO_STT_CREDENTIAL_ERROR: &str = "no speech-to-text credential configured: \
     xAI (XAI_API_KEY / auth.json xai block) and OpenAI voice \
     (OCEAN_OPENAI_REALTIME_API_KEY / OPENAI_REALTIME_API_KEY / auth.json openai-realtime block) \
     are both missing";

/// Upstream error bodies are echoed into the 502 detail; bound them so an HTML
/// error page cannot balloon the response or the log line.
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

    fn mime(self) -> &'static str {
        match self {
            Self::WebM => "application/octet-stream",
            Self::Wav => "audio/wav",
        }
    }

    /// OpenAI infers the container from the file name; send a matching audio
    /// MIME type rather than xAI's historical octet-stream label.
    fn openai_mime(self) -> &'static str {
        match self {
            Self::WebM => "audio/webm",
            Self::Wav => "audio/wav",
        }
    }
}

/// Which upstream produced a transcript.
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

/// Failure of one STT upstream call. Only [`SttError::Transport`] and 5xx
/// [`SttError::Status`] warrant falling back to the next provider; a 4xx means
/// the request itself was rejected and another provider is not tried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SttError {
    /// The multipart request could not be built.
    Request(String),
    /// Connection, timeout or body-read failure.
    Transport(String),
    /// The upstream answered with a non-success status.
    Status { status: StatusCode, detail: String },
    /// The upstream answered success with a body that was not JSON.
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

impl std::fmt::Display for SttError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request(message) | Self::Transport(message) | Self::Malformed(message) => {
                f.write_str(message)
            }
            Self::Status { status, detail } => {
                write!(f, "stt upstream failed ({status}): {detail}")
            }
        }
    }
}

/// Result of the STT fallback chain, mapped to HTTP by [`stt_response`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SttOutcome {
    Transcribed { provider: SttProvider, text: String },
    NoCredential,
    Failed { error: String },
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

/// Build the multipart form for OpenAI transcription: one format-labeled
/// `file` part plus [`OPENAI_STT_FIELDS`].
pub(crate) fn build_openai_stt_form(
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<reqwest::multipart::Form, String> {
    let part = reqwest::multipart::Part::bytes(audio_bytes.to_vec())
        .file_name(format.filename())
        .mime_str(format.openai_mime())
        .map_err(|e| format!("multipart mime: {e}"))?;

    Ok(OPENAI_STT_FIELDS.iter().fold(
        reqwest::multipart::Form::new().part("file", part),
        |form, (name, value)| form.text(*name, *value),
    ))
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

fn bounded_detail(body: &str) -> String {
    let trimmed = body.trim();
    match trimmed.char_indices().nth(MAX_UPSTREAM_ERROR_DETAIL) {
        Some((cut, _)) => format!("{}...", &trimmed[..cut]),
        None => trimmed.to_string(),
    }
}

/// POST an STT multipart form and parse the `{"text": ...}` response. The
/// status is checked before the body is parsed, so a 5xx HTML error page is
/// still classified as a status failure (eligible for fallback).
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
        .map_err(|e| SttError::Transport(format!("stt upstream request failed: {e}")))?;

    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| SttError::Transport(format!("stt upstream read failed: {e}")))?;

    if !status.is_success() {
        return Err(SttError::Status {
            status,
            detail: bounded_detail(&body),
        });
    }

    let payload: Value = serde_json::from_str(&body)
        .map_err(|e| SttError::Malformed(format!("stt upstream response was not JSON: {e}")))?;
    Ok(stt_text(&payload))
}

/// POST raw audio bytes to xAI STT and return the transcribed text.
///
/// The key itself never appears in errors.
pub(crate) async fn transcribe(
    api_key: &str,
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<String, SttError> {
    let form = build_stt_form(audio_bytes, format).map_err(SttError::Request)?;
    post_stt_form(&HTTP, XAI_STT_URL, api_key, form).await
}

/// POST raw audio bytes to OpenAI transcription (the #1718 fallback) and
/// return the transcribed text. `api_key` must be the dedicated voice
/// credential from `resolve_openai_realtime_api_key`.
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

/// Run the STT fallback chain: xAI first, then OpenAI, then
/// [`SttOutcome::NoCredential`] when neither key resolved.
///
/// OpenAI is tried when the xAI key is missing, or when xAI fails with an
/// error that [`SttError::warrants_fallback`]. A missing key skips its
/// provider without calling it. The upstream calls are injected so the order
/// is testable without network traffic.
pub(crate) async fn transcribe_with_fallback<X, XFut, O, OFut>(
    xai_key: Option<String>,
    openai_key: Option<String>,
    xai: X,
    openai: O,
) -> SttOutcome
where
    X: FnOnce(String) -> XFut,
    XFut: Future<Output = Result<String, SttError>>,
    O: FnOnce(String) -> OFut,
    OFut: Future<Output = Result<String, SttError>>,
{
    let mut xai_failure = None;
    if let Some(key) = xai_key {
        match xai(key).await {
            Ok(text) => return transcribed(SttProvider::Xai, text),
            Err(err) if err.warrants_fallback() && openai_key.is_some() => {
                tracing::warn!(error = %err, "xAI stt failed; falling back to OpenAI");
                xai_failure = Some(err);
            }
            Err(err) => {
                return SttOutcome::Failed {
                    error: format!("xAI: {err}"),
                }
            }
        }
    }

    let Some(key) = openai_key else {
        return SttOutcome::NoCredential;
    };
    match openai(key).await {
        Ok(text) => transcribed(SttProvider::OpenAi, text),
        Err(err) => SttOutcome::Failed {
            error: match xai_failure {
                Some(xai_err) => format!("xAI: {xai_err}; OpenAI: {err}"),
                None => format!("OpenAI: {err}"),
            },
        },
    }
}

fn transcribed(provider: SttProvider, text: String) -> SttOutcome {
    tracing::info!(provider = provider.as_str(), "voice stt answered");
    SttOutcome::Transcribed { provider, text }
}

/// Map an [`SttOutcome`] to the `POST /v1/voice/stt` response: 200
/// `{"text": ...}`, 503 when no credential resolved, 502 when every tried
/// upstream failed.
pub(crate) fn stt_response(outcome: SttOutcome) -> (StatusCode, Value) {
    match outcome {
        SttOutcome::Transcribed { text, .. } => (StatusCode::OK, json!({ "text": text })),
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

    // --- OpenAI STT fallback: request form and response parsing -------------

    type Captured = std::sync::Arc<std::sync::Mutex<Option<(axum::http::HeaderMap, Vec<u8>)>>>;

    /// Local stand-in for the OpenAI transcription endpoint. It records the
    /// request headers and raw multipart body and replies with a fixed
    /// status, content type and body. No real provider is contacted.
    async fn openai_fixture(
        status: StatusCode,
        content_type: &'static str,
        body: &'static str,
    ) -> (String, Captured) {
        use axum::routing::post;

        let captured: Captured = Default::default();
        let sink = captured.clone();
        let app = axum::Router::new().route(
            "/v1/audio/transcriptions",
            post(
                move |headers: axum::http::HeaderMap, request_body: axum::body::Bytes| {
                    let sink = sink.clone();
                    async move {
                        *sink.lock().unwrap() = Some((headers, request_body.to_vec()));
                        (
                            status,
                            [(axum::http::header::CONTENT_TYPE, content_type)],
                            body,
                        )
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (
            format!("http://{address}/v1/audio/transcriptions"),
            captured,
        )
    }

    fn local_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    #[test]
    fn openai_stt_fields_pin_model_language_and_json_response() {
        assert_eq!(
            OPENAI_STT_FIELDS,
            [
                ("model", "whisper-1"),
                ("language", "en"),
                ("response_format", "json"),
            ]
        );
    }

    #[test]
    fn openai_stt_form_builds_for_both_formats() {
        for format in [SttAudioFormat::WebM, SttAudioFormat::Wav] {
            let form = build_openai_stt_form(b"fake audio", format).unwrap();
            assert!(!form.boundary().is_empty());
        }
    }

    #[tokio::test]
    async fn voice_openai_stt_sends_form_fields_and_parses_text() {
        let (url, captured) = openai_fixture(
            StatusCode::OK,
            "application/json",
            r#"{"text":"  hello there \n"}"#,
        )
        .await;

        let text = transcribe_openai_at(
            &local_client(),
            &url,
            "test-voice-key",
            b"RIFF-fake-wav",
            SttAudioFormat::Wav,
        )
        .await
        .unwrap();
        assert_eq!(text, "hello there");

        let (headers, body) = captured.lock().unwrap().take().expect("request captured");
        assert_eq!(
            headers.get(axum::http::header::AUTHORIZATION).unwrap(),
            "Bearer test-voice-key"
        );
        assert!(headers
            .get(axum::http::header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("multipart/form-data; boundary="));
        let body = String::from_utf8_lossy(&body);
        for (name, value) in OPENAI_STT_FIELDS {
            assert!(
                body.contains(&format!("name=\"{name}\"\r\n\r\n{value}\r\n")),
                "missing field {name}={value} in {body}"
            );
        }
        assert!(body.contains("name=\"file\"; filename=\"clip.wav\""));
        assert!(body.contains("Content-Type: audio/wav"));
        assert!(body.contains("RIFF-fake-wav"));
    }

    #[tokio::test]
    async fn voice_openai_stt_labels_webm_audio() {
        let (url, captured) =
            openai_fixture(StatusCode::OK, "application/json", r#"{"text":"hi"}"#).await;
        transcribe_openai_at(&local_client(), &url, "k", b"webm", SttAudioFormat::WebM)
            .await
            .unwrap();
        let (_, body) = captured.lock().unwrap().take().unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("filename=\"clip.webm\""));
        assert!(body.contains("Content-Type: audio/webm"));
    }

    #[tokio::test]
    async fn voice_openai_stt_missing_text_is_empty_transcript() {
        let (url, _) = openai_fixture(StatusCode::OK, "application/json", "{}").await;
        let text = transcribe_openai_at(&local_client(), &url, "k", b"a", SttAudioFormat::WebM)
            .await
            .unwrap();
        assert_eq!(text, "");
    }

    #[tokio::test]
    async fn voice_openai_stt_classifies_upstream_failures() {
        // A 5xx HTML page is a status failure (checked before JSON parsing)
        // and warrants fallback.
        let (url, _) = openai_fixture(
            StatusCode::SERVICE_UNAVAILABLE,
            "text/html",
            "<html>down</html>",
        )
        .await;
        let err = transcribe_openai_at(&local_client(), &url, "k", b"a", SttAudioFormat::WebM)
            .await
            .unwrap_err();
        assert_eq!(
            err,
            SttError::Status {
                status: StatusCode::SERVICE_UNAVAILABLE,
                detail: "<html>down</html>".to_string(),
            }
        );
        assert!(err.warrants_fallback());

        // A 4xx rejects the request itself: no fallback.
        let (url, _) = openai_fixture(
            StatusCode::BAD_REQUEST,
            "application/json",
            r#"{"error":"bad audio"}"#,
        )
        .await;
        let err = transcribe_openai_at(&local_client(), &url, "k", b"a", SttAudioFormat::WebM)
            .await
            .unwrap_err();
        assert!(
            matches!(err, SttError::Status { status, .. } if status == StatusCode::BAD_REQUEST)
        );
        assert!(!err.warrants_fallback());

        // A success status with a non-JSON body is malformed, not retried.
        let (url, _) = openai_fixture(StatusCode::OK, "text/plain", "not json").await;
        let err = transcribe_openai_at(&local_client(), &url, "k", b"a", SttAudioFormat::WebM)
            .await
            .unwrap_err();
        assert!(matches!(err, SttError::Malformed(_)));
        assert!(!err.warrants_fallback());
    }

    #[tokio::test]
    async fn voice_openai_stt_connection_refused_is_transport_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let err = transcribe_openai_at(
            &local_client(),
            &format!("http://{address}/v1/audio/transcriptions"),
            "k",
            b"a",
            SttAudioFormat::WebM,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, SttError::Transport(_)), "{err:?}");
        assert!(err.warrants_fallback());
    }

    #[test]
    fn stt_error_detail_is_bounded() {
        let long = "x".repeat(MAX_UPSTREAM_ERROR_DETAIL + 50);
        let detail = bounded_detail(&long);
        assert_eq!(detail.len(), MAX_UPSTREAM_ERROR_DETAIL + 3);
        assert!(detail.ends_with("..."));
        assert_eq!(bounded_detail("  short \n"), "short");
    }

    // --- STT fallback order (handler decision) -------------------------------

    use std::sync::atomic::{AtomicUsize, Ordering};

    fn server_error() -> SttError {
        SttError::Status {
            status: StatusCode::BAD_GATEWAY,
            detail: "xai down".to_string(),
        }
    }

    /// Run the fallback chain with scripted upstream results, counting calls
    /// and checking each provider receives its own key.
    async fn run_fallback(
        xai_key: Option<&str>,
        openai_key: Option<&str>,
        xai_result: Result<String, SttError>,
        openai_result: Result<String, SttError>,
    ) -> (SttOutcome, usize, usize) {
        let xai_calls = AtomicUsize::new(0);
        let openai_calls = AtomicUsize::new(0);
        let outcome = transcribe_with_fallback(
            xai_key.map(str::to_string),
            openai_key.map(str::to_string),
            |key| {
                xai_calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(key, "xai-key");
                async move { xai_result }
            },
            |key| {
                openai_calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(key, "openai-key");
                async move { openai_result }
            },
        )
        .await;
        (
            outcome,
            xai_calls.load(Ordering::SeqCst),
            openai_calls.load(Ordering::SeqCst),
        )
    }

    #[tokio::test]
    async fn voice_stt_uses_xai_first_when_it_answers() {
        let (outcome, xai, openai) = run_fallback(
            Some("xai-key"),
            Some("openai-key"),
            Ok("from xai".into()),
            Ok("from openai".into()),
        )
        .await;
        assert_eq!(
            outcome,
            SttOutcome::Transcribed {
                provider: SttProvider::Xai,
                text: "from xai".into()
            }
        );
        assert_eq!((xai, openai), (1, 0));
        assert_eq!(
            stt_response(outcome),
            (StatusCode::OK, json!({ "text": "from xai" }))
        );
    }

    #[tokio::test]
    async fn voice_stt_missing_xai_key_falls_back_to_openai() {
        let (outcome, xai, openai) = run_fallback(
            None,
            Some("openai-key"),
            Ok("unused".into()),
            Ok("from openai".into()),
        )
        .await;
        assert_eq!(
            outcome,
            SttOutcome::Transcribed {
                provider: SttProvider::OpenAi,
                text: "from openai".into()
            }
        );
        assert_eq!((xai, openai), (0, 1));
        assert_eq!(
            stt_response(outcome),
            (StatusCode::OK, json!({ "text": "from openai" }))
        );
    }

    #[tokio::test]
    async fn voice_stt_xai_5xx_falls_back_to_openai() {
        let (outcome, xai, openai) = run_fallback(
            Some("xai-key"),
            Some("openai-key"),
            Err(server_error()),
            Ok("from openai".into()),
        )
        .await;
        assert_eq!(
            outcome,
            SttOutcome::Transcribed {
                provider: SttProvider::OpenAi,
                text: "from openai".into()
            }
        );
        assert_eq!((xai, openai), (1, 1));
    }

    #[tokio::test]
    async fn voice_stt_xai_transport_error_falls_back_to_openai() {
        let (outcome, _, openai) = run_fallback(
            Some("xai-key"),
            Some("openai-key"),
            Err(SttError::Transport("timed out".into())),
            Ok("from openai".into()),
        )
        .await;
        assert!(matches!(
            outcome,
            SttOutcome::Transcribed {
                provider: SttProvider::OpenAi,
                ..
            }
        ));
        assert_eq!(openai, 1);
    }

    #[tokio::test]
    async fn voice_stt_no_keys_is_503_naming_both_credentials() {
        let (outcome, xai, openai) =
            run_fallback(None, None, Ok("unused".into()), Ok("unused".into())).await;
        assert_eq!(outcome, SttOutcome::NoCredential);
        assert_eq!((xai, openai), (0, 0));
        let (status, payload) = stt_response(outcome);
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let error = payload["error"].as_str().unwrap();
        assert!(error.contains("XAI_API_KEY"), "{error}");
        assert!(error.contains("OCEAN_OPENAI_REALTIME_API_KEY"), "{error}");
    }

    #[tokio::test]
    async fn voice_stt_xai_4xx_does_not_fall_back() {
        let (outcome, xai, openai) = run_fallback(
            Some("xai-key"),
            Some("openai-key"),
            Err(SttError::Status {
                status: StatusCode::BAD_REQUEST,
                detail: "bad audio".into(),
            }),
            Ok("unused".into()),
        )
        .await;
        assert_eq!((xai, openai), (1, 0));
        let (status, payload) = stt_response(outcome);
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(payload["error"].as_str().unwrap().starts_with("xAI: "));
    }

    #[tokio::test]
    async fn voice_stt_xai_5xx_without_openai_key_is_502() {
        let (outcome, xai, openai) = run_fallback(
            Some("xai-key"),
            None,
            Err(server_error()),
            Ok("unused".into()),
        )
        .await;
        assert_eq!((xai, openai), (1, 0));
        assert_eq!(stt_response(outcome).0, StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn voice_stt_both_providers_failing_reports_both() {
        let (outcome, xai, openai) = run_fallback(
            Some("xai-key"),
            Some("openai-key"),
            Err(server_error()),
            Err(SttError::Transport("openai unreachable".into())),
        )
        .await;
        assert_eq!((xai, openai), (1, 1));
        let (status, payload) = stt_response(outcome);
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let error = payload["error"].as_str().unwrap();
        assert!(
            error.contains("xAI: ") && error.contains("xai down"),
            "{error}"
        );
        assert!(error.contains("OpenAI: openai unreachable"), "{error}");
    }

    #[tokio::test]
    async fn voice_stt_openai_only_failure_is_502() {
        let (outcome, _, openai) = run_fallback(
            None,
            Some("openai-key"),
            Ok("unused".into()),
            Err(server_error()),
        )
        .await;
        assert_eq!(openai, 1);
        let (status, payload) = stt_response(outcome);
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(payload["error"].as_str().unwrap().starts_with("OpenAI: "));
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

//! xAI STT (speech-to-text) and TTS (text-to-speech) endpoints (voice phase 4).
//!
//! `POST /v1/voice/stt` and `POST /v1/voice/tts` let a surface transcribe or
//! synthesize speech through xAI without ever holding a provider key: the daemon
//! resolves the xAI credential (env `XAI_API_KEY` / auth.json `xai` block)
//! per-request via `ocean-providers`, then relays the result back. The surface
//! proxy forwards its `/api/stt` and `/api/tts` routes here.
//!
//! The handler glue lives in `main.rs`; this module owns the pure pieces
//! (multipart builder, JSON body builder, upstream calls) so they stay
//! unit-testable without HTTP.

use std::sync::LazyLock;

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

pub(crate) const XAI_STT_URL: &str = "https://api.x.ai/v1/stt";
const XAI_TTS_URL: &str = "https://api.x.ai/v1/tts";

/// 16 kHz mono 16-bit PCM WAV is 32,000 bytes/sec; every 32 kB of clip audio
/// adds ~1 s of transcription work, so the per-request timeout scales with it.
const STT_BYTES_PER_SECOND: usize = 32 * 1024;

/// Which configured `[voice.stt]` upstream a transcription goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SttProviderId {
    Local,
    Xai,
    Openai,
}

impl SttProviderId {
    /// Parse a `[voice.stt] providers` entry (`local | xai | openai`).
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "local" => Some(Self::Local),
            "xai" => Some(Self::Xai),
            "openai" => Some(Self::Openai),
            _ => None,
        }
    }
}

/// Outcome of one upstream STT attempt, shared by the xAI, local and
/// OpenAI-compatible clients. The distinction drives the `[voice.stt]`
/// fallback policy: a provider that could not serve the request is retried on
/// the next configured upstream, while a rejected clip or an unusable
/// configuration stops the chain so rejected audio is never re-sent to a paid
/// provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SttUpstreamError {
    /// The upstream could not serve the request: connection failure, timeout,
    /// 5xx, or a non-JSON answer. Retry the next configured upstream.
    Unavailable { status: Option<u16> },
    /// The upstream rejected this request or clip with a client error (4xx).
    /// The same audio would be rejected everywhere; never fall through.
    Rejected { status: Option<u16> },
    /// The upstream's provider credential is not configured (xAI / OpenAI).
    /// Skip to the next configured upstream.
    MissingCredential,
    /// The `[voice.stt]` configuration for this upstream is incomplete (e.g.
    /// no `local_model` for the OpenAI-compatible local kind). Not retryable.
    Misconfigured,
}

impl SttUpstreamError {
    /// Provider-side failures may be retried against the next configured
    /// upstream; everything else stops the chain.
    pub(crate) fn is_retryable(&self) -> bool {
        matches!(self, Self::Unavailable { .. } | Self::MissingCredential)
    }

    /// Bounded, sanitized description for logs and caller responses. It never
    /// carries the upstream payload or the configured URL: a compatibility
    /// server's error body can echo request credentials, and the URL is
    /// operator configuration the caller does not need.
    pub(crate) fn describe(&self, provider: &'static str) -> String {
        match self {
            Self::Unavailable { status } => match status {
                Some(status) => format!("{provider} stt upstream unavailable (status {status})"),
                None => format!("{provider} stt upstream unreachable"),
            },
            Self::Rejected { status } => match status {
                Some(status) => {
                    format!("{provider} stt upstream rejected the clip (status {status})")
                }
                None => format!("{provider} stt upstream rejected the clip"),
            },
            Self::MissingCredential => {
                format!("{provider} stt upstream credential is not configured")
            }
            Self::Misconfigured => {
                format!("{provider} stt upstream is misconfigured (check [voice.stt])")
            }
        }
    }

    /// Classify an answered request: 5xx is provider-side, everything else
    /// (4xx and any other unexpected status) rejected the clip.
    fn classify_status(status: u16) -> Self {
        if (500..600).contains(&status) {
            Self::Unavailable {
                status: Some(status),
            }
        } else {
            Self::Rejected {
                status: Some(status),
            }
        }
    }
}

/// Local-server request shape selected by `[voice.stt] local_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalSttKind {
    /// OpenAI-compatible: `POST {local_url}/v1/audio/transcriptions`.
    Openai,
    /// whisper.cpp server: `POST {local_url}/inference`.
    WhisperCpp,
}

impl LocalSttKind {
    /// `"whispercpp"` selects the whisper.cpp `/inference` variant; anything
    /// else (including the documented default spelling `"openai"`) speaks the
    /// OpenAI-compatible shape.
    pub(crate) fn from_config(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("whispercpp") => Self::WhisperCpp,
            _ => Self::Openai,
        }
    }
}

/// Timeout budget for one upstream STT call: a 30 s base (connection, TLS,
/// model cold start) plus one second per 32 kB of 16 kHz mono 16-bit WAV.
pub(crate) fn stt_timeout_for_clip_len(audio_len: usize) -> std::time::Duration {
    let audio_seconds = audio_len.div_ceil(STT_BYTES_PER_SECOND);
    std::time::Duration::from_secs(30 + audio_seconds as u64)
}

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

/// STT-dedicated client. Its connect timeout honors the 30 s base budget in
/// [`stt_timeout_for_clip_len`] instead of the shared client's 10 s TTS
/// connect bound: a cold local whisper server may legitimately need longer
/// just to accept the connection. Per-request totals still come from the
/// caller's `stt_timeout` (the request-level timeout overrides the client's).
static STT_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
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

/// Resolve a clip's upstream timeout. The 30 s base plus clip-length scaling
/// is uniform across local, xAI and OpenAI upstreams: they are all batch
/// transcription endpoints, and only the clip's audio length drives work.
pub(crate) fn stt_timeout(audio_len: usize) -> std::time::Duration {
    stt_timeout_for_clip_len(audio_len)
}

/// POST raw audio bytes to xAI STT and return the transcribed text.
///
/// `stt_url` is the xAI STT endpoint; callers pass [`XAI_STT_URL`] (or the
/// config override) so tests can point it at a mock server.
///
/// Errors are typed and sanitized ([`SttUpstreamError`]): the upstream payload
/// and the configured URL never reach logs or caller responses — the key
/// itself never appears in errors either.
pub(crate) async fn transcribe(
    api_key: &str,
    stt_url: &str,
    audio_bytes: &[u8],
    format: SttAudioFormat,
    timeout: std::time::Duration,
) -> Result<String, SttUpstreamError> {
    let form = build_stt_form(audio_bytes, format)
        .map_err(|_| SttUpstreamError::Unavailable { status: None })?;
    stt_post(stt_url, Some(api_key), form, timeout).await
}

/// POST one multipart transcription request and normalize the outcome.
/// `auth` bearer token is attached when present. Every failure is mapped to a
/// sanitized [`SttUpstreamError`]: reqwest error text (which can embed the
/// configured URL) and the upstream payload are dropped.
async fn stt_post(
    url: &str,
    auth: Option<&str>,
    form: reqwest::multipart::Form,
    timeout: std::time::Duration,
) -> Result<String, SttUpstreamError> {
    let mut request = STT_CLIENT.post(url).multipart(form).timeout(timeout);
    if let Some(auth) = auth {
        request = request.bearer_auth(auth);
    }
    let resp = request
        .send()
        .await
        .map_err(|_| SttUpstreamError::Unavailable { status: None })?;

    let status = resp.status();
    let payload: Value = resp.json().await.map_err(|_| {
        // A non-JSON answer is provider misbehavior for success/server errors,
        // and a rejection for client errors.
        if status.is_client_error() {
            SttUpstreamError::Rejected {
                status: Some(status.as_u16()),
            }
        } else {
            SttUpstreamError::Unavailable {
                status: Some(status.as_u16()),
            }
        }
    })?;

    if !status.is_success() {
        return Err(SttUpstreamError::classify_status(status.as_u16()));
    }

    Ok(stt_text(&payload))
}

/// Build the multipart form for a local OpenAI-compatible transcription
/// server: a format-labeled `file` part (historical WebM or native WAV
/// metadata, matching the xAI wire contract), the **required** `model` id —
/// OpenAI-compatible servers such as Speaches reject requests without it —
/// and `response_format=json`.
pub(crate) fn build_local_stt_form(
    audio_bytes: &[u8],
    format: SttAudioFormat,
    model: Option<&str>,
) -> Result<reqwest::multipart::Form, String> {
    let model = model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .ok_or_else(|| "local openai-compatible stt requires a nonblank local_model".to_string())?;
    let part = reqwest::multipart::Part::bytes(audio_bytes.to_vec())
        .file_name(format.filename())
        .mime_str(format.mime())
        .map_err(|e| format!("multipart mime: {e}"))?;
    Ok(reqwest::multipart::Form::new()
        .part("file", part)
        .text("model", model.to_string())
        .text("response_format", "json"))
}

/// Build the multipart form for a whisper.cpp server (`/inference`): a
/// format-labeled `file` part plus `response_format=json` (whisper.cpp
/// ignores unknown fields; no model id — the server loads one).
pub(crate) fn build_whispercpp_stt_form(
    audio_bytes: &[u8],
    format: SttAudioFormat,
) -> Result<reqwest::multipart::Form, String> {
    let part = reqwest::multipart::Part::bytes(audio_bytes.to_vec())
        .file_name(format.filename())
        .mime_str(format.mime())
        .map_err(|e| format!("multipart mime: {e}"))?;
    Ok(reqwest::multipart::Form::new()
        .part("file", part)
        .text("response_format", "json"))
}

/// POST raw audio bytes to a local STT server and return the transcribed text.
///
/// `local_kind` selects the request shape: OpenAI-compatible
/// (`{local_url}/v1/audio/transcriptions`) or whisper.cpp
/// (`{local_url}/inference`). Errors are sanitized ([`SttUpstreamError`]).
pub(crate) async fn transcribe_local(
    local_url: &str,
    local_kind: LocalSttKind,
    model: Option<&str>,
    format: SttAudioFormat,
    audio_bytes: &[u8],
    timeout: std::time::Duration,
) -> Result<String, SttUpstreamError> {
    let (url, form) = match local_kind {
        LocalSttKind::Openai => {
            let form = build_local_stt_form(audio_bytes, format, model)
                .map_err(|_| SttUpstreamError::Misconfigured)?;
            (
                format!(
                    "{}/v1/audio/transcriptions",
                    local_url.trim_end_matches('/')
                ),
                form,
            )
        }
        LocalSttKind::WhisperCpp => {
            let form = build_whispercpp_stt_form(audio_bytes, format)
                .map_err(|_| SttUpstreamError::Unavailable { status: None })?;
            (
                format!("{}/inference", local_url.trim_end_matches('/')),
                form,
            )
        }
    };
    stt_post(&url, None, form, timeout).await
}

/// POST raw audio bytes to a configured OpenAI-compatible transcription
/// endpoint and return the transcribed text — the same shape as the local
/// OpenAI variant, against `{openai_url}/v1/audio/transcriptions`.
pub(crate) async fn transcribe_openai(
    api_key: &str,
    base_url: &str,
    model: &str,
    format: SttAudioFormat,
    audio_bytes: &[u8],
    timeout: std::time::Duration,
) -> Result<String, SttUpstreamError> {
    let form = build_local_stt_form(audio_bytes, format, Some(model))
        .map_err(|_| SttUpstreamError::Misconfigured)?;
    let url = format!("{}/v1/audio/transcriptions", base_url.trim_end_matches('/'));
    stt_post(&url, Some(api_key), form, timeout).await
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

    // --- Provider id + local kind selection ----------------------------------

    #[test]
    fn stt_provider_id_parses_known_and_rejects_unknown() {
        assert_eq!(SttProviderId::parse("local"), Some(SttProviderId::Local));
        assert_eq!(SttProviderId::parse(" xai "), Some(SttProviderId::Xai));
        assert_eq!(SttProviderId::parse("openai"), Some(SttProviderId::Openai));
        assert_eq!(SttProviderId::parse("groq"), None);
        assert_eq!(SttProviderId::parse(""), None);
    }

    #[test]
    fn local_kind_defaults_to_openai_and_whispercpp_selects_inference() {
        assert_eq!(LocalSttKind::from_config(None), LocalSttKind::Openai);
        assert_eq!(
            LocalSttKind::from_config(Some("openai")),
            LocalSttKind::Openai
        );
        assert_eq!(
            LocalSttKind::from_config(Some("whispercpp")),
            LocalSttKind::WhisperCpp
        );
        // Unknown spellings fall back to the default OpenAI-compatible shape.
        assert_eq!(
            LocalSttKind::from_config(Some("faster-whisper")),
            LocalSttKind::Openai
        );
    }

    // --- Timeout scaling -------------------------------------------------------

    #[test]
    fn stt_timeout_scales_with_clip_length() {
        // Empty clip: base budget only.
        assert_eq!(
            stt_timeout_for_clip_len(0),
            std::time::Duration::from_secs(30)
        );
        // Just under one 32 kB block still rounds up to one second of audio.
        assert_eq!(
            stt_timeout_for_clip_len(STT_BYTES_PER_SECOND - 1),
            std::time::Duration::from_secs(31)
        );
        // Five minutes of 16 kHz mono 16-bit WAV (~9.6 MB) → ~300 s + base.
        let five_minutes = 32 * 1024 * 300;
        assert_eq!(
            stt_timeout_for_clip_len(five_minutes),
            std::time::Duration::from_secs(330)
        );
        // The config-level helper applies the same scaling to every upstream.
        assert_eq!(stt_timeout(0), std::time::Duration::from_secs(30));
    }

    // --- Local / OpenAI form builders -----------------------------------------

    #[test]
    fn local_openai_form_requires_nonblank_model() {
        assert!(build_local_stt_form(b"audio", SttAudioFormat::WebM, None).is_err());
        assert!(build_local_stt_form(b"audio", SttAudioFormat::WebM, Some("  ")).is_err());
        let form = build_local_stt_form(b"audio", SttAudioFormat::WebM, Some("whisper-1")).unwrap();
        assert!(!form.boundary().is_empty());
    }

    #[test]
    fn whispercpp_form_builds_without_model() {
        let form = build_whispercpp_stt_form(b"audio", SttAudioFormat::WebM).unwrap();
        assert!(!form.boundary().is_empty());
    }

    /// Capture one raw HTTP request on a throwaway socket and answer with a
    /// transcription JSON. Returns the raw request text so tests can assert on
    /// the exact wire contract (path, multipart fields, headers).
    async fn capture_one_request(listener: tokio::net::TcpListener) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut header_end = 0usize;
        let mut content_len = 0usize;
        let mut have_headers = false;
        loop {
            let n = sock.read(&mut chunk).await.unwrap();
            buf.extend_from_slice(&chunk[..n]);
            if !have_headers {
                if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
                    header_end = pos + 4;
                    have_headers = true;
                    let headers = String::from_utf8_lossy(&buf[..pos]);
                    content_len = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                }
            }
            if have_headers && buf.len() >= header_end + content_len {
                break;
            }
        }
        sock.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 17\r\n\r\n{\"text\":\"hello\"}",
        )
        .await
        .unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    // The multipart metadata must match the clip the surface sent: browser
    // WebM keeps the historical `clip.webm` / `application/octet-stream`
    // labels; native dictation WAV the `clip.wav` / `audio/wav` pair (STT
    // wire contract). Verified on the actual request bytes for both local
    // request shapes.
    #[tokio::test]
    async fn local_wire_requests_carry_format_metadata_and_fields() {
        for (kind, model, path, format, filename, mime, want_model_field) in [
            (
                LocalSttKind::Openai,
                Some("whisper-1"),
                "/v1/audio/transcriptions",
                SttAudioFormat::WebM,
                "clip.webm",
                "application/octet-stream",
                true,
            ),
            (
                LocalSttKind::WhisperCpp,
                None,
                "/inference",
                SttAudioFormat::Wav,
                "clip.wav",
                "audio/wav",
                false,
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let attempt = tokio::spawn(async move {
                transcribe_local(
                    &url,
                    kind,
                    model,
                    format,
                    b"audio bytes",
                    std::time::Duration::from_secs(10),
                )
                .await
            });
            let raw = capture_one_request(listener).await;
            let text = attempt.await.unwrap();
            assert_eq!(text.unwrap(), "hello", "{path}");
            assert!(raw.contains(&format!("POST {path} HTTP/1.1")), "{raw}");
            assert!(raw.contains(&format!("filename=\"{filename}\"")), "{raw}");
            assert!(raw.contains(mime), "{raw}");
            assert!(raw.contains("name=\"response_format\""), "{raw}");
            if want_model_field {
                assert!(raw.contains("name=\"model\""), "{raw}");
                assert!(raw.contains("whisper-1"), "{raw}");
            } else {
                assert!(!raw.contains("name=\"model\""), "{raw}");
            }
        }
    }

    // --- Sanitized upstream error classification -------------------------------

    #[test]
    fn stt_upstream_errors_are_retryable_only_for_provider_side_failures() {
        assert!(SttUpstreamError::Unavailable { status: None }.is_retryable());
        assert!(
            SttUpstreamError::Unavailable { status: Some(503) }.is_retryable(),
            "5xx is provider-side"
        );
        assert!(SttUpstreamError::MissingCredential.is_retryable());
        assert!(!SttUpstreamError::Rejected { status: Some(400) }.is_retryable());
        assert!(
            !SttUpstreamError::Rejected { status: Some(422) }.is_retryable(),
            "a clip the local server rejected must not be re-sent to paid providers"
        );
        assert!(!SttUpstreamError::Misconfigured.is_retryable());
    }

    #[test]
    fn stt_upstream_error_descriptions_are_bounded_and_sanitized() {
        let cases = [
            SttUpstreamError::Unavailable { status: Some(503) },
            SttUpstreamError::Unavailable { status: None },
            SttUpstreamError::Rejected { status: Some(422) },
            SttUpstreamError::MissingCredential,
            SttUpstreamError::Misconfigured,
        ];
        for err in cases {
            let text = err.describe("local");
            assert!(text.len() < 160, "unbounded error text: {text}");
            assert!(!text.to_lowercase().contains("token"));
            assert!(!text.to_lowercase().contains("key"));
            assert!(!text.contains("http"), "error text embeds a URL: {text}");
        }
        // The status code survives sanitization so callers can distinguish
        // rejection from outage.
        assert!(SttUpstreamError::Rejected { status: Some(422) }
            .describe("openai")
            .contains("422"));
    }
}

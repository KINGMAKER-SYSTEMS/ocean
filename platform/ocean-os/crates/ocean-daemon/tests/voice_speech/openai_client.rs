use super::*;
use axum::{body::Bytes, http::HeaderMap, routing::post, Router};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

const AUDIO: &[u8] = b"synthetic audio\x00\x01";

struct Fixture {
    url: String,
    request: oneshot::Receiver<(HeaderMap, Bytes)>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fixture(status: StatusCode, body: impl Into<Bytes>) -> Fixture {
    let body = body.into();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/audio/transcriptions",
        listener.local_addr().unwrap()
    );
    let (sender, request) = oneshot::channel();
    let sender = std::sync::Arc::new(std::sync::Mutex::new(Some(sender)));
    let app = Router::new().route(
        "/v1/audio/transcriptions",
        post(move |headers: HeaderMap, bytes: Bytes| {
            let sender = sender.clone();
            let body = body.clone();
            async move {
                sender
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap()
                    .send((headers, bytes))
                    .unwrap();
                (status, body)
            }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Fixture { url, request, task }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap()
}

#[test]
fn openai_fields_match_transcription_contract() {
    assert_eq!(OPENAI_STT_MODEL, "whisper-1");
    assert_eq!(
        OPENAI_STT_FIELDS,
        [
            ("model", "whisper-1"),
            ("language", "en"),
            ("response_format", "json")
        ]
    );
    assert_eq!(
        OPENAI_STT_URL,
        "https://api.openai.com/v1/audio/transcriptions"
    );
    // Keep the future entry point type-checked without calling a real provider.
    let _ = transcribe_openai;
}

#[test]
fn openai_form_builds_for_both_formats_and_empty_audio() {
    for format in [SttAudioFormat::WebM, SttAudioFormat::Wav] {
        for audio in [AUDIO, b"".as_slice()] {
            let form = build_openai_stt_form(audio, format).unwrap();
            assert!(!form.boundary().is_empty());
        }
    }
    assert_eq!(SttAudioFormat::WebM.openai_mime(), "audio/webm");
    assert_eq!(SttAudioFormat::Wav.openai_mime(), "audio/wav");
    assert_eq!(SttAudioFormat::WebM.mime(), "application/octet-stream");
    assert_eq!(SttAudioFormat::Wav.mime(), "audio/wav");
}

async fn assert_multipart(format: SttAudioFormat, filename: &str, mime: &str) {
    let mut fixture = fixture(StatusCode::OK, r#"{"text":"  hello there \n"}"#).await;
    let text = transcribe_openai_at(&client(), &fixture.url, "fixture-key", AUDIO, format)
        .await
        .unwrap();
    assert_eq!(text, "hello there");
    let (headers, body) = (&mut fixture.request).await.unwrap();
    assert_eq!(headers["authorization"], "Bearer fixture-key");
    let content_type = headers["content-type"].to_str().unwrap();
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let mut expected = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
    ).into_bytes();
    expected.extend_from_slice(AUDIO);
    expected.extend_from_slice(b"\r\n");
    for (name, value) in [
        ("model", "whisper-1"),
        ("language", "en"),
        ("response_format", "json"),
    ] {
        expected.extend_from_slice(
            format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
            .as_bytes(),
        );
    }
    expected.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    assert_eq!(body.as_ref(), expected);
}

#[tokio::test]
async fn openai_wav_authorization_and_multipart_wire_contract() {
    assert_multipart(SttAudioFormat::Wav, "clip.wav", "audio/wav").await;
}

#[tokio::test]
async fn openai_webm_authorization_and_multipart_wire_contract() {
    assert_multipart(SttAudioFormat::WebM, "clip.webm", "audio/webm").await;
}

#[tokio::test]
async fn openai_missing_text_is_an_empty_transcript() {
    let fixture = fixture(StatusCode::OK, "{}").await;
    assert_eq!(
        transcribe_openai_at(
            &client(),
            &fixture.url,
            "fixture-key",
            AUDIO,
            SttAudioFormat::Wav
        )
        .await
        .unwrap(),
        ""
    );
}

#[tokio::test]
async fn openai_server_html_errors_warrant_fallback() {
    for status in [
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        let fixture = fixture(status, " \n<html>unavailable</html>\n ").await;
        let error = transcribe_openai_at(
            &client(),
            &fixture.url,
            "fixture-key",
            AUDIO,
            SttAudioFormat::WebM,
        )
        .await
        .unwrap_err();
        assert!(error.warrants_fallback());
        assert!(
            matches!(error, SttError::Status { status: actual, ref detail }
            if actual == status && detail == "<html>unavailable</html>")
        );
    }
}

#[tokio::test]
async fn openai_client_errors_do_not_warrant_fallback() {
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::UNAUTHORIZED,
        StatusCode::TOO_MANY_REQUESTS,
    ] {
        let fixture = fixture(status, r#"{"error":"rejected"}"#).await;
        let error = transcribe_openai_at(
            &client(),
            &fixture.url,
            "fixture-key",
            AUDIO,
            SttAudioFormat::Wav,
        )
        .await
        .unwrap_err();
        assert!(!error.warrants_fallback());
        assert!(
            matches!(error, SttError::Status { status: actual, ref detail }
            if actual == status && detail == r#"{"error":"rejected"}"#)
        );
    }
}

#[tokio::test]
async fn upstream_errors_redact_credentials_before_truncation() {
    const KEY: &str = "synthetic-provider-credential";
    for status in [StatusCode::UNAUTHORIZED, StatusCode::BAD_GATEWAY] {
        let prefix = format!("<html>Bearer {KEY}; key={KEY}; ");
        let padding = "界".repeat(MAX_UPSTREAM_ERROR_DETAIL - prefix.chars().count() - 3);
        let body = format!("{prefix}{padding}{KEY}{}</html>", "界".repeat(100));
        let fixture = fixture(status, body).await;
        let error = transcribe_openai_at(&client(), &fixture.url, KEY, AUDIO, SttAudioFormat::Wav)
            .await
            .unwrap_err();
        assert!(!error.to_string().contains(KEY));
        let SttError::Status {
            status: actual,
            detail,
        } = error
        else {
            panic!("expected an HTTP status error");
        };
        assert_eq!(actual, status);
        assert!(detail.starts_with("<html>Bearer [REDACTED]; key=[REDACTED]; "));
        assert!(!detail.contains("synthetic"));
        assert!(detail.ends_with("..."));
        assert_eq!(detail.chars().count(), MAX_UPSTREAM_ERROR_DETAIL + 3);
    }
}

#[tokio::test]
async fn invalid_credentials_are_request_errors_without_network_or_fallback() {
    let mut fixture = fixture(StatusCode::OK, r#"{"text":"unexpected"}"#).await;
    let error = transcribe_openai_at(
        &client(),
        &fixture.url,
        "invalid\ncredential",
        AUDIO,
        SttAudioFormat::Wav,
    )
    .await
    .unwrap_err();
    assert!(!error.warrants_fallback());
    assert!(matches!(error, SttError::Request(_)));
    assert!(matches!(
        fixture.request.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn openai_invalid_utf8_success_is_malformed_without_fallback() {
    let fixture = fixture(StatusCode::OK, b"{\"text\":\"invalid \xff\"}".as_slice()).await;
    let error = transcribe_openai_at(
        &client(),
        &fixture.url,
        "fixture-key",
        AUDIO,
        SttAudioFormat::Wav,
    )
    .await
    .unwrap_err();
    assert!(!error.warrants_fallback());
    assert!(matches!(error, SttError::Malformed(_)));
}

#[tokio::test]
async fn openai_success_non_json_is_malformed_without_fallback() {
    let fixture = fixture(StatusCode::OK, "<html>not JSON</html>").await;
    let error = transcribe_openai_at(
        &client(),
        &fixture.url,
        "fixture-key",
        AUDIO,
        SttAudioFormat::Wav,
    )
    .await
    .unwrap_err();
    assert!(!error.warrants_fallback());
    assert!(matches!(error, SttError::Malformed(_)));
}

#[tokio::test]
async fn openai_connection_refused_is_transport_with_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/audio/transcriptions",
        listener.local_addr().unwrap()
    );
    drop(listener);
    let error = transcribe_openai_at(&client(), &url, "fixture-key", AUDIO, SttAudioFormat::Wav)
        .await
        .unwrap_err();
    assert!(error.warrants_fallback());
    assert!(matches!(error, SttError::Transport(_)));
}

#[test]
fn bounded_detail_trims_and_truncates_at_unicode_character_boundary() {
    assert_eq!(bounded_detail(" \n short error \t"), "short error");
    assert_eq!(bounded_detail(" \n\t "), "");
    let exact = "界".repeat(MAX_UPSTREAM_ERROR_DETAIL);
    assert_eq!(bounded_detail(&format!(" \n{exact} \n")), exact);
    let over = format!("{exact}é");
    assert_eq!(bounded_detail(&over), format!("{exact}..."));
    assert_eq!(
        bounded_detail(&over).chars().count(),
        MAX_UPSTREAM_ERROR_DETAIL + 3
    );
}

#[test]
fn structured_errors_display_and_only_transient_errors_warrant_fallback() {
    let cases = [
        (
            SttError::Request("invalid form".into()),
            false,
            "stt request failed: invalid form",
        ),
        (
            SttError::Transport("connection closed".into()),
            true,
            "stt upstream request failed: connection closed",
        ),
        (
            SttError::Malformed("invalid JSON".into()),
            false,
            "stt upstream response was not JSON: invalid JSON",
        ),
        (
            SttError::Status {
                status: StatusCode::BAD_GATEWAY,
                detail: "offline".into(),
            },
            true,
            "stt upstream failed (502 Bad Gateway): offline",
        ),
        (
            SttError::Status {
                status: StatusCode::TEMPORARY_REDIRECT,
                detail: "moved".into(),
            },
            false,
            "stt upstream failed (307 Temporary Redirect): moved",
        ),
    ];
    for (error, fallback, display) in cases {
        assert_eq!(error.warrants_fallback(), fallback);
        assert_eq!(error.to_string(), display);
    }
}

async fn truncated_response_error(status_line: &str) -> SttError {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/audio/transcriptions",
        listener.local_addr().unwrap()
    );
    let head = format!("HTTP/1.1 {status_line}\r\nContent-Length: 500\r\n\r\npartial");
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = socket.read(&mut buf).await;
        socket.write_all(head.as_bytes()).await.unwrap();
        // Close before the declared Content-Length is delivered.
        drop(socket);
    });
    let error = transcribe_openai_at(&client(), &url, "fixture-key", AUDIO, SttAudioFormat::Wav)
        .await
        .unwrap_err();
    task.abort();
    error
}

#[tokio::test]
async fn truncated_4xx_body_keeps_status_and_does_not_warrant_fallback() {
    let error = truncated_response_error("401 Unauthorized").await;
    assert!(!error.warrants_fallback());
    assert!(matches!(error, SttError::Status { status, .. } if status == StatusCode::UNAUTHORIZED));
}

#[tokio::test]
async fn truncated_5xx_body_keeps_status_and_warrants_fallback() {
    let error = truncated_response_error("503 Service Unavailable").await;
    assert!(error.warrants_fallback());
    assert!(
        matches!(error, SttError::Status { status, .. } if status == StatusCode::SERVICE_UNAVAILABLE)
    );
}

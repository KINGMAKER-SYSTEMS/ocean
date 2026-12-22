use super::*;
use axum::{body::Bytes, http::HeaderMap, routing::post, Router};
use tokio::{net::TcpListener, sync::oneshot};

const AUDIO: &[u8] = b"synthetic xai audio\x00\x01";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Post `form` to a local fixture and return the request headers and raw body.
async fn post_form(form: reqwest::multipart::Form, api_key: &str) -> (HeaderMap, Vec<u8>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/stt", listener.local_addr().unwrap());
    let (tx, rx) = oneshot::channel();
    let tx = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
    let app = Router::new().route(
        "/v1/stt",
        post(move |headers: HeaderMap, body: Bytes| async move {
            if let Some(tx) = tx.lock().unwrap().take() {
                let _ = tx.send((headers, body.to_vec()));
            }
            r#"{"text":"ok"}"#
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let reply = stt_post(&url, api_key, form, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(reply["text"], "ok");
    server.abort();
    rx.await.unwrap()
}

fn field(name: &str, value: &str) -> Vec<u8> {
    format!("name=\"{name}\"\r\n\r\n{value}\r\n").into_bytes()
}

async fn assert_form(format: SttAudioFormat, audio: &[u8]) {
    let form = build_stt_form(audio, format).expect("form builds");
    assert!(!form.boundary().is_empty());
    let (headers, body) = post_form(form, "").await;

    let content_type = headers["content-type"].to_str().unwrap();
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    assert!(
        headers.get("authorization").is_none(),
        "empty api_key must not send Authorization"
    );
    let file_head = format!(
        "name=\"file\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
        format.filename(),
        format.mime()
    );
    let mut file_part = file_head.into_bytes();
    file_part.extend_from_slice(audio);
    file_part.extend_from_slice(b"\r\n");
    assert!(contains(&body, &file_part), "file part missing or wrong");
    for (name, value) in [
        ("model", "grok-stt"),
        ("language", "en"),
        ("response_format", "json"),
    ] {
        assert!(contains(&body, &field(name, value)), "{name}={value}");
    }
    assert_eq!(body.windows(10).filter(|w| w == b"form-data;").count(), 4);
}

#[tokio::test]
async fn xai_form_wav_pins_file_and_text_fields() {
    assert_eq!(SttAudioFormat::Wav.filename(), "clip.wav");
    assert_eq!(SttAudioFormat::Wav.mime(), "audio/wav");
    assert_form(SttAudioFormat::Wav, AUDIO).await;
}

#[tokio::test]
async fn xai_form_webm_pins_file_and_text_fields() {
    assert_eq!(SttAudioFormat::WebM.filename(), "clip.webm");
    assert_eq!(SttAudioFormat::WebM.mime(), "application/octet-stream");
    assert_form(SttAudioFormat::WebM, AUDIO).await;
}

#[tokio::test]
async fn xai_form_empty_audio_still_sends_all_fields() {
    assert_form(SttAudioFormat::Wav, b"").await;
}

#[tokio::test]
async fn xai_form_nonempty_api_key_sends_bearer() {
    let form = build_stt_form(AUDIO, SttAudioFormat::Wav).unwrap();
    let (headers, _) = post_form(form, "xai-test-key").await;
    assert_eq!(headers["authorization"], "Bearer xai-test-key");
}

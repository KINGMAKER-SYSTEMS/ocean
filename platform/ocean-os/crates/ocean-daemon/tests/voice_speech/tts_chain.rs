use super::*;
use http_body_util::BodyExt as _;
use std::sync::Mutex;

/// Keeps every request body it was sent and always gives the same answer.
struct Upstream {
    base: String,
    seen: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Upstream {
    async fn spawn(status: StatusCode, kind: &'static str, body: &'static str) -> Self {
        let ln = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", ln.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = Router::new().route(
            "/v1/audio/speech",
            post(move |Json(req): Json<Value>| async move {
                log.lock().unwrap().push(req);
                (status, [(header::CONTENT_TYPE, kind)], body)
            }),
        );
        let task = tokio::spawn(async move { axum::serve(ln, app).await.unwrap() });
        Self { base, seen, task }
    }
    fn hits(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
    fn config(&self, extra: &str) -> ocean_agent::VoiceTtsConfig {
        toml::from_str(&format!("local_url='{}/'\n{extra}", self.base)).unwrap()
    }
}

async fn wav() -> Upstream {
    Upstream::spawn(StatusCode::OK, "audio/wav", "local sound").await
}
async fn xai() -> Upstream {
    Upstream::spawn(StatusCode::OK, "audio/mpeg", "xai sound").await
}

/// Status, content type, provider header and body text of one reply.
async fn say(
    cfg: &ocean_agent::VoiceTtsConfig,
    xai: &Upstream,
    key: Option<&str>,
    text: &str,
) -> (StatusCode, String, String, String) {
    let req = voice_speech::TtsRequest {
        text: text.into(),
        voice: None,
    };
    let url = format!("{}/v1/audio/speech", xai.base);
    let resp = voice_tts_inner(cfg, &url, key.map(str::to_owned), req).await;
    let head = |name: &str| {
        let value = resp.headers().get(name);
        value.map_or("", |v| v.to_str().unwrap()).to_string()
    };
    let (kind, provider) = (head("content-type"), head("x-ocean-tts-provider"));
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8(bytes.to_vec()).unwrap();
    (status, kind, provider, body)
}

#[tokio::test]
async fn voice_tts_local_server_speaks_and_xai_is_never_called() {
    let (local, xai) = (wav().await, xai().await);
    let cfg = local.config("local_voice='af_heart'\nlocal_model='kokoro'");
    let (status, kind, provider, body) = say(&cfg, &xai, Some("xk"), " hello ").await;
    assert_eq!((status, kind.as_str()), (StatusCode::OK, "audio/wav"));
    assert_eq!((provider.as_str(), body.as_str()), ("local", "local sound"));
    assert_eq!((local.hits(), xai.hits()), (1, 0));
    assert_eq!(
        local.seen.lock().unwrap()[0],
        json!({"model": "kokoro", "input": "hello", "voice": "af_heart", "response_format": "wav"})
    );
    // It needs no xAI key at all.
    assert_eq!(say(&cfg, &xai, None, "hi").await.0, StatusCode::OK);
}

#[tokio::test]
async fn voice_tts_falls_through_to_xai_when_the_local_server_is_down() {
    let xai = xai().await;
    let gone = {
        let ln = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("local_url='http://{}'", ln.local_addr().unwrap())
    };
    let broken = Upstream::spawn(StatusCode::SERVICE_UNAVAILABLE, "text/plain", "x").await;
    let web_page = Upstream::spawn(StatusCode::OK, "text/html", "<html>").await;
    for cfg in [
        toml::from_str(&gone).unwrap(),
        broken.config(""),
        web_page.config(""),
    ] {
        let (status, _, provider, body) = say(&cfg, &xai, Some("xk"), "hi").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((provider.as_str(), body.as_str()), ("xai", "xai sound"));
    }
    assert_eq!(xai.hits(), 3);
}

#[tokio::test]
async fn voice_tts_local_refusal_is_reported_and_not_sent_to_xai() {
    let xai = xai().await;
    let local = Upstream::spawn(StatusCode::BAD_REQUEST, "text/plain", "secret detail").await;
    let (status, _, _, body) = say(&local.config(""), &xai, Some("xk"), "hi").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.contains("local") && body.contains("400"), "{body}");
    assert!(!body.contains("secret detail"), "{body}");
    assert_eq!(xai.hits(), 0);
}

#[tokio::test]
async fn voice_tts_local_only_never_reaches_xai() {
    let xai = xai().await;
    let down = Upstream::spawn(StatusCode::BAD_GATEWAY, "text/plain", "x").await;
    let cfg = down.config("providers=['local']");
    let (status, _, _, _) = say(&cfg, &xai, Some("xk"), "hi").await;
    assert_eq!((status, xai.hits()), (StatusCode::BAD_GATEWAY, 0));
}

#[tokio::test]
async fn voice_tts_with_a_broken_table_sends_the_reply_to_nobody() {
    let xai = xai().await;
    let cfg = ocean_agent::VoiceTtsConfig::nobody();
    let (status, _, _, body) = say(&cfg, &xai, Some("xk"), "hi").await;
    assert_eq!((status, xai.hits()), (StatusCode::SERVICE_UNAVAILABLE, 0));
    assert!(body.contains("[voice.tts]"), "{body}");
}

#[tokio::test]
async fn voice_tts_without_a_table_behaves_as_before() {
    let cfg = ocean_agent::VoiceTtsConfig::default();
    let up = xai().await;
    let (status, kind, _, body) = say(&cfg, &up, Some("xk"), "hi").await;
    assert_eq!((status, kind.as_str()), (StatusCode::OK, "audio/mpeg"));
    assert_eq!(body, "xai sound");
    assert_eq!(
        up.seen.lock().unwrap()[0],
        json!({"model": "grok-tts", "text": "hi", "voice": "leo", "language": "en", "response_format": "mp3"})
    );

    let error = |body: &str| serde_json::from_str::<Value>(body).unwrap()["error"].clone();
    let (status, _, _, body) = say(&cfg, &up, None, "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        error(&body),
        "no xAI credential configured (XAI_API_KEY / auth.json xai block)"
    );
    let (status, _, _, body) = say(&cfg, &up, Some("xk"), "  ").await;
    assert_eq!(
        (status, error(&body)),
        (StatusCode::BAD_REQUEST, json!("text required"))
    );
    let down = Upstream::spawn(StatusCode::BAD_GATEWAY, "text/plain", "x").await;
    let (status, _, _, body) = say(&cfg, &down, Some("xk"), "hi").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(error(&body), "tts upstream failed (502 Bad Gateway)");
}

#[tokio::test]
async fn health_names_the_reply_voice() {
    let _g = crate::tests::process_env_guard_async().await;
    let _restore = crate::tests::TestEnvRestore::capture(&["XAI_API_KEY", "OCEAN_AUTH_FILE"]);
    std::env::remove_var("XAI_API_KEY");
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("OCEAN_AUTH_FILE", dir.path().join("none.json"));

    let local = toml::from_str("local_url='http://127.0.0.1:9'").unwrap();
    let health = tts_health(&local).await;
    assert_eq!((health.provider.as_str(), health.ready), ("local", true));
    assert_eq!(health.chain, ["local", "xai"]);

    let health = tts_health(&Default::default()).await;
    assert_eq!((health.provider.as_str(), health.ready), ("none", false));
    assert!(health.reason.unwrap().contains("XAI_API_KEY"));
    std::env::set_var("XAI_API_KEY", "synthetic");
    assert_eq!(tts_health(&Default::default()).await.provider, "xai");
}

#[tokio::test]
async fn voice_tts_refuses_a_text_that_is_too_long_before_any_provider() {
    let (local, xai) = (wav().await, xai().await);
    let limit = voice_speech::MAX_TTS_TEXT_CHARS;
    // Characters are counted, not bytes.
    let (status, ..) = say(&local.config(""), &xai, Some("xk"), &"é".repeat(limit)).await;
    assert_eq!((status, local.hits()), (StatusCode::OK, 1));
    let (status, _, _, body) =
        say(&local.config(""), &xai, Some("xk"), &"é".repeat(limit + 1)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(body.contains("too long"), "{body}");
    assert_eq!((local.hits(), xai.hits()), (1, 0));
}

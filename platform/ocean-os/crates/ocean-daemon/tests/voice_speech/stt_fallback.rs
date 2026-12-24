use super::*;
use http_body_util::BodyExt as _;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tower::ServiceExt as _;
use tracing::instrument::WithSubscriber as _;

struct MockStt {
    url: String,
    hits: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for MockStt {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl MockStt {
    async fn spawn(p: &'static str, delay: Duration, st: StatusCode, body: &'static str) -> Self {
        let ln = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}{p}", ln.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let app = Router::new().route(
            p,
            post(move |_: axum::body::Bytes| {
                let h = h.clone();
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    (st, body)
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(ln, app).await.unwrap() });
        Self { url, hits, task }
    }
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

async fn xai_srv(st: StatusCode, body: &'static str) -> MockStt {
    MockStt::spawn("/v1/stt", Duration::ZERO, st, body).await
}
async fn oai_srv(st: StatusCode, body: &'static str) -> MockStt {
    MockStt::spawn("/v1/audio/transcriptions", Duration::ZERO, st, body).await
}

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for LogBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

async fn run_route(app: Router, ct: &str) -> (StatusCode, Value, String) {
    let logs = LogBuf::default();
    let sub = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(logs.clone())
        .finish();
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/voice/stt")
        .header(axum::http::header::CONTENT_TYPE, ct)
        .body(axum::body::Body::from(&b"fake audio"[..]))
        .unwrap();
    let resp = app.oneshot(req).with_subscriber(sub).await.unwrap();
    let st = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let out = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    (st, serde_json::from_slice(&bytes).unwrap(), out)
}

const DEF_TO: (Duration, Duration) = (Duration::from_secs(5), Duration::from_secs(3));

async fn post_with<FX, FXF, FO, FOF>(
    urls: (&str, &str),
    ct: &str,
    timeouts: (Duration, Duration),
    get_xai: FX,
    get_oai: FO,
) -> (StatusCode, Value, String)
where
    FX: Fn() -> FXF + Clone + Send + Sync + 'static,
    FXF: std::future::Future<Output = Option<String>> + Send,
    FO: Fn() -> FOF + Clone + Send + Sync + 'static,
    FOF: std::future::Future<Output = Option<String>> + Send,
{
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let (xu, ou) = (urls.0.to_owned(), urls.1.to_owned());
    let handler = post(move |h: HeaderMap, b: axum::body::Bytes| {
        let (xu, ou, c2) = (xu.clone(), ou.clone(), client.clone());
        let (gx, go) = (get_xai.clone(), get_oai.clone());
        async move {
            voice_stt_inner(
                &h,
                &b,
                timeouts,
                gx,
                go,
                move |k, a, f, t| async move { voice_speech::transcribe(&k, a, f, &xu, t).await },
                move |k, a, f| async move {
                    voice_speech::transcribe_openai_at(&c2, &ou, &k, a, f).await
                },
            )
            .await
        }
    });
    let app = Router::new().route("/v1/voice/stt", with_stt_body_limit(handler));
    run_route(app, ct).await
}

async fn post_to(
    keys: (Option<&str>, Option<&str>),
    urls: (&str, &str),
    ct: &str,
    timeouts: (Duration, Duration),
) -> (StatusCode, Value, String) {
    let (xk, ok) = (keys.0.map(str::to_owned), keys.1.map(str::to_owned));
    post_with(
        urls,
        ct,
        timeouts,
        move || {
            let xk = xk.clone();
            async move { xk }
        },
        move || {
            let ok = ok.clone();
            async move { ok }
        },
    )
    .await
}

async fn post_wav(
    keys: (Option<&str>, Option<&str>),
    xai: &str,
    oai: &str,
) -> (StatusCode, Value, String) {
    post_to(keys, (xai, oai), "audio/wav", DEF_TO).await
}

#[tokio::test]
async fn voice_stt_prefers_xai_when_present_and_logs_provider() {
    let xai = xai_srv(StatusCode::OK, r#"{"text":"from xai"}"#).await;
    let oai = oai_srv(StatusCode::OK, r#"{"text":"from openai"}"#).await;
    let (st, j, logs) = post_wav((Some("xk"), Some("ok")), &xai.url, &oai.url).await;
    assert_eq!((st, j), (StatusCode::OK, json!({"text": "from xai"})));
    assert_eq!((xai.hits(), oai.hits()), (1, 0));
    assert!(logs.contains("provider=\"xai\""), "logs: {logs}");
}

#[tokio::test]
async fn voice_stt_uses_openai_when_xai_missing() {
    let xai = xai_srv(StatusCode::OK, r#"{"text":"from xai"}"#).await;
    let oai = oai_srv(StatusCode::OK, r#"{"text":"  from openai  "}"#).await;
    let (st, j, logs) = post_wav((None, Some("ok")), &xai.url, &oai.url).await;
    assert_eq!((st, j), (StatusCode::OK, json!({"text": "from openai"})));
    assert_eq!((xai.hits(), oai.hits()), (0, 1));
    assert!(logs.contains("provider=\"openai\""), "logs: {logs}");
}

#[tokio::test]
async fn voice_stt_falls_back_to_openai_on_xai_5xx_and_transport_error() {
    let keys = (Some("xk"), Some("ok"));
    let ct = "application/octet-stream";
    for code in [
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        let xai = xai_srv(code, "upstream down").await;
        let oai = oai_srv(StatusCode::OK, r#"{"text":"openai fallback"}"#).await;
        let (st, j, logs) = post_to(keys, (&xai.url, &oai.url), ct, DEF_TO).await;
        assert_eq!(
            (st, j),
            (StatusCode::OK, json!({"text": "openai fallback"}))
        );
        assert_eq!((xai.hits(), oai.hits()), (1, 1));
        assert!(logs.contains("provider=\"openai\""), "logs: {logs}");
    }
    // Bound but not listening: it refuses connections, and no other test can get its port.
    let refusing = tokio::net::TcpSocket::new_v4().unwrap();
    refusing.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let refusing_url = format!("http://{}/v1/stt", refusing.local_addr().unwrap());
    let oai = oai_srv(StatusCode::OK, r#"{"text":"after transport error"}"#).await;
    let (st, j, logs) = post_wav(keys, &refusing_url, &oai.url).await;
    assert_eq!(
        (st, j),
        (StatusCode::OK, json!({"text": "after transport error"}))
    );
    assert_eq!(oai.hits(), 1);
    assert!(logs.contains("provider=\"openai\""), "logs: {logs}");
}

#[tokio::test]
async fn voice_stt_does_not_fall_back_on_xai_4xx() {
    let xai = xai_srv(StatusCode::BAD_REQUEST, "bad audio").await;
    let oai = oai_srv(StatusCode::OK, r#"{"text":"unused"}"#).await;
    let (st, j, _) = post_wav((Some("xk"), Some("ok")), &xai.url, &oai.url).await;
    assert_eq!(
        (st, xai.hits(), oai.hits()),
        (StatusCode::BAD_GATEWAY, 1, 0)
    );
    assert!(j["error"].as_str().unwrap().contains("400"));
}

#[tokio::test]
async fn voice_stt_returns_502_when_xai_5xx_and_openai_missing_or_fails() {
    let xai = xai_srv(StatusCode::SERVICE_UNAVAILABLE, "xai down").await;
    let oai = oai_srv(StatusCode::BAD_GATEWAY, "oai down").await;
    let (s1, j1, _) = post_wav((Some("xk"), None), &xai.url, &oai.url).await;
    assert_eq!((s1, oai.hits()), (StatusCode::BAD_GATEWAY, 0));
    assert!(j1["error"].as_str().unwrap().contains("503"));

    let (s2, j2, _) = post_wav((Some("xk"), Some("ok")), &xai.url, &oai.url).await;
    assert_eq!((s2, oai.hits()), (StatusCode::BAD_GATEWAY, 1));
    let msg = j2["error"].as_str().unwrap();
    assert!(msg.contains("xAI") && msg.contains("OpenAI"), "err: {msg}");
}

#[tokio::test]
async fn voice_stt_returns_503_naming_both_credentials_when_no_keys_present() {
    let xai = xai_srv(StatusCode::OK, r#"{"text":"unused"}"#).await;
    let oai = oai_srv(StatusCode::OK, r#"{"text":"unused"}"#).await;
    let (st, j, _) = post_wav((None, None), &xai.url, &oai.url).await;
    assert_eq!(
        (st, xai.hits(), oai.hits()),
        (StatusCode::SERVICE_UNAVAILABLE, 0, 0)
    );
    let err = j["error"].as_str().unwrap();
    for needle in [
        "XAI_API_KEY",
        "OCEAN_OPENAI_REALTIME_API_KEY",
        "OPENAI_REALTIME_API_KEY",
        "openai-realtime",
    ] {
        assert!(err.contains(needle), "missing {needle} in {err}");
    }
}

#[tokio::test]
async fn voice_stt_does_not_fall_back_when_xai_4xx_body_disconnects() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let ln = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let xai_url = format!("http://{}/v1/stt", ln.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut s, _) = ln.accept().await.unwrap();
        let _ = s.read(&mut [0u8; 4096]).await;
        let _ = s
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 512\r\n\r\npart")
            .await;
        let _ = s.shutdown().await;
    });
    let oai = oai_srv(StatusCode::OK, r#"{"text":"no"}"#).await;
    let (st, j, _) = post_wav((Some("xk"), Some("ok")), &xai_url, &oai.url).await;
    task.await.unwrap();
    assert_eq!((st, oai.hits()), (StatusCode::BAD_GATEWAY, 0));
    assert!(j["error"].as_str().unwrap().contains("400"));
}

#[tokio::test]
async fn voice_stt_omits_raw_provider_error_bodies_from_responses_and_logs() {
    let xai = xai_srv(
        StatusCode::SERVICE_UNAVAILABLE,
        r#"xai raw body password="xai multi word secret""#,
    )
    .await;
    let oai = oai_srv(
        StatusCode::BAD_GATEWAY,
        r#"openai raw body password="openai multi word secret""#,
    )
    .await;
    let (st, j, logs) = post_wav((Some("xk"), Some("ok")), &xai.url, &oai.url).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    let err = j["error"].as_str().unwrap();
    for leaked in ["xai raw body", "openai raw body", "multi word secret"] {
        assert!(
            !err.contains(leaked) && !logs.contains(leaked),
            "leaked {leaked:?}"
        );
    }
    assert!(err.contains("503") && err.contains("502"), "err: {err}");
}

#[tokio::test]
async fn voice_stt_falls_back_to_openai_env_key_when_xai_auth_lookup_stalls() {
    static TEST_SEM: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let _g = crate::tests::process_env_guard_async().await;
    let vars = [
        "XAI_API_KEY",
        "OCEAN_OPENAI_REALTIME_API_KEY",
        "OPENAI_REALTIME_API_KEY",
    ];
    let _restore = crate::tests::TestEnvRestore::capture(&vars);
    std::env::remove_var("XAI_API_KEY");
    std::env::set_var("OCEAN_OPENAI_REALTIME_API_KEY", "synthetic-openai-env");

    // Held permit simulates stalled auth read: xAI times out, env OpenAI key still resolves inline.
    let held = startup::STT_READ_PERMIT.acquire().await.unwrap();
    assert_eq!(startup::resolve_xai_stt_key_bounded().await, None);
    let oai_env = startup::resolve_openai_stt_key_bounded().await;
    assert_eq!(oai_env.as_deref(), Some("synthetic-openai-env"));
    drop(held);

    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let rx = Arc::new(Mutex::new(Some(rx)));
    let xai = xai_srv(StatusCode::OK, r#"{"text":"from xai"}"#).await;
    let oai = oai_srv(StatusCode::OK, r#"{"text":"from openai env"}"#).await;
    let started = std::time::Instant::now();
    let (st, j, logs) = post_with(
        (&xai.url, &oai.url),
        "audio/wav",
        DEF_TO,
        move || {
            let rx = rx.lock().unwrap().take().unwrap();
            startup::resolve_stt_key_bounded_with(&TEST_SEM, Duration::from_millis(40), move || {
                let _ = rx.recv();
                Some("late-xai".into())
            })
        },
        startup::resolve_openai_stt_key_bounded,
    )
    .await;
    drop(tx);
    assert_eq!(
        (st, j),
        (StatusCode::OK, json!({"text": "from openai env"}))
    );
    assert_eq!((xai.hits(), oai.hits()), (0, 1));
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(logs.contains("provider=\"openai\""), "logs: {logs}");
}

#[tokio::test]
async fn voice_stt_shared_deadline_bounds_xai_and_openai_fallback() {
    let (total, attempt) = (
        voice_speech::STT_TOTAL_TIMEOUT,
        voice_speech::STT_ATTEMPT_TIMEOUT,
    );
    assert!(attempt < total && total < Duration::from_secs(120));
    assert!(total - attempt >= Duration::from_secs(30));
    let keys = (Some("xk"), Some("ok"));

    // Case 1: xAI stalls past attempt_timeout -> cancelled -> OpenAI succeeds in remaining budget.
    let d2s = Duration::from_secs(2);
    let slow_xai = MockStt::spawn("/v1/stt", d2s, StatusCode::OK, r#"{"text":"late"}"#).await;
    let d20 = Duration::from_millis(20);
    let fast_oai = MockStt::spawn(
        "/v1/audio/transcriptions",
        d20,
        StatusCode::OK,
        r#"{"text":"timely"}"#,
    )
    .await;
    let t1 = (Duration::from_millis(700), Duration::from_millis(150));
    let started = std::time::Instant::now();
    let (st, j, logs) = post_to(keys, (&slow_xai.url, &fast_oai.url), "audio/wav", t1).await;
    assert_eq!((st, j), (StatusCode::OK, json!({"text": "timely"})));
    assert_eq!(fast_oai.hits(), 1);
    assert!(started.elapsed() < Duration::from_millis(1500));
    assert!(logs.contains("provider=\"openai\""), "logs: {logs}");

    // Case 2: xAI uses 200ms before 503; OpenAI needs 300ms (< 350ms attempt, > 380ms total).
    let d200 = Duration::from_millis(200);
    let d503 = MockStt::spawn("/v1/stt", d200, StatusCode::SERVICE_UNAVAILABLE, "down").await;
    let d300 = Duration::from_millis(300);
    let slow_oai = MockStt::spawn(
        "/v1/audio/transcriptions",
        d300,
        StatusCode::OK,
        r#"{"text":"late"}"#,
    )
    .await;
    let t2 = (Duration::from_millis(380), Duration::from_millis(350));
    let (st, j, _) = post_to(keys, (&d503.url, &slow_oai.url), "audio/wav", t2).await;
    assert_eq!((st, slow_oai.hits()), (StatusCode::BAD_GATEWAY, 1));
    let err = j["error"].as_str().unwrap();
    assert!(err.contains("xAI") && err.contains("OpenAI"), "err: {err}");
}

#[tokio::test]
async fn health_surfaces_stt_readiness_from_openai_realtime_fallback_key() {
    let _g = crate::tests::process_env_guard_async().await;
    let vars = [
        "XAI_API_KEY",
        "OCEAN_OPENAI_REALTIME_API_KEY",
        "OPENAI_REALTIME_API_KEY",
        "OPENAI_API_KEY",
        "DEEPGRAM_API_KEY",
    ];
    let restore = [
        "XAI_API_KEY",
        "OCEAN_OPENAI_REALTIME_API_KEY",
        "OPENAI_REALTIME_API_KEY",
        "OPENAI_API_KEY",
        "DEEPGRAM_API_KEY",
        "OCEAN_AUTH_FILE",
        "OCEAN_MODEL",
    ];
    let _restore = crate::tests::TestEnvRestore::capture(&restore);
    for var in vars {
        std::env::remove_var(var);
    }
    let auth = tempfile::tempdir().unwrap();
    let auth_file = auth.path().join("auth.json");
    let raw = r#"{"providers":{"openai-realtime":{"api_key":"synthetic-openai-rt"}}}"#;
    std::fs::write(&auth_file, raw).unwrap();
    std::env::set_var("OCEAN_AUTH_FILE", &auth_file);

    let state = crate::tests::permission_test_state();
    let app = Router::new()
        .route("/health", get(health))
        .with_state(state);
    let req = axum::http::Request::builder()
        .method("GET")
        .uri("/health")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["stt"]["provider"], json!("openai"));
    assert_eq!(body["stt"]["ready"], json!(true));
    assert!(body["stt"]["reason"].is_null());
}

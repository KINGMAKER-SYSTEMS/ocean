use super::*;
use crate::local_model_discovery::tests::{stub_endpoint, StubEndpoint};
use std::sync::{atomic::Ordering, Arc, Mutex};

#[test]
fn valid_model_allows_tags_and_namespaces_but_rejects_malformed_names() {
    for model in ["qwen3:8b", "library/qwen3:8b"] {
        assert!(valid_model(model), "rejected {model:?}");
    }
    for model in [
        "", " qwen3", "qwen3 ", "qwen3 8b", "/qwen3", "qwen3/", "a//b", "qwen3?x", "qwen3#x",
    ] {
        assert!(!valid_model(model), "accepted {model:?}");
    }
}

#[test]
fn endpoint_requires_an_http_or_https_v1_base_and_returns_its_root() {
    let resolve = |base: &str| {
        let source = LocalModelSource {
            provider: ProviderId::Ollama,
            base_url: base.into(),
            bearer: None,
        };
        endpoint(source, "qwen3:8b", "ollama", false)
    };
    for (base, root) in [
        ("http://127.0.0.1:11434/v1", "http://127.0.0.1:11434"),
        ("https://host/v1/", "https://host"),
    ] {
        assert_eq!(resolve(base).unwrap().root, root);
    }
    for base in [
        "http://h",
        "ftp://h/v1",
        "http://u:p@h/v1",
        "http://u@h/v1",
        "http://:p@h/v1",
        "http://h/v1?x=1",
        "http://h/v1#f",
        // Exercise the parsed URL checks even when the raw suffix matches.
        "http://h?x=1/v1",
        "http://h#f/v1",
    ] {
        assert!(resolve(base).is_err(), "accepted {base:?}");
    }
}

fn env(base: &str) -> ProviderEnv {
    let mut env = ProviderEnv::default();
    env.vars.insert("OCEAN_OLLAMA_BASE_URL".into(), base.into());
    env
}
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}
async fn stub() -> StubEndpoint {
    let stub = stub_endpoint(&["test:8b"], None).await;
    *stub.running.lock().unwrap() = Some(json!({"models": [{"name": "already:8b"}]}));
    stub
}
async fn settled(stub: &StubEndpoint) {
    tokio::time::timeout(Duration::from_secs(2), stub.generate.completed.notified())
        .await
        .unwrap();
    // The stub signals before the background task consumes its response.
    let root = stub.base_url.trim_end_matches("/v1");
    let url = reqwest::Url::parse(&format!("{root}/api/generate")).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while loading().lock().unwrap().contains_key(&url) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn same_endpoint_conflicts_until_preload_finishes_even_on_failure() {
    for fail in [false, true] {
        let stub = stub_endpoint(&["first:8b", "second:8b"], None).await;
        *stub.running.lock().unwrap() = Some(json!({"models": []}));
        stub.generate.hold.store(true, Ordering::SeqCst);
        if fail {
            *stub.generate.response.lock().unwrap() =
                Some((StatusCode::BAD_GATEWAY, "out of memory".into()));
        }
        let configured = env(&stub.base_url);
        assert_eq!(
            start(client(), resolve(&configured, "ollama/first:8b").unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
        for model in ["first:8b", "second:8b"] {
            let endpoint = resolve(&configured, &format!("ollama/{model}")).unwrap();
            let (status, Json(body)) = start(client(), endpoint).await.err().unwrap();
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(
                body,
                json!({
                    "ok": false, "error": "the local endpoint is already loading `first:8b`",
                    "state": "loading", "endpoint": "local", "loading": "first:8b"
                })
            );
        }
        // Another Ollama root is independent even while the first is held.
        let other = stub_endpoint(&["test:8b"], None).await;
        *other.running.lock().unwrap() = Some(json!({"models": []}));
        assert_eq!(
            start(
                client(),
                resolve(&env(&other.base_url), "ollama/test:8b").unwrap()
            )
            .await
            .unwrap()
            .status(),
            StatusCode::ACCEPTED
        );
        settled(&other).await;
        other.stop();

        stub.generate.release.notify_one();
        settled(&stub).await;
        assert_eq!(stub.generate.requests.lock().unwrap().len(), 1);
        stub.generate.hold.store(false, Ordering::SeqCst);
        *stub.generate.response.lock().unwrap() = None;
        assert_eq!(
            start(client(), resolve(&configured, "ollama/second:8b").unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
        settled(&stub).await;
        stub.stop();
    }
}

#[tokio::test]
async fn immediate_202_while_held_then_eventually_loaded_with_exact_body_and_bearer() {
    let stub = stub().await;
    stub.generate.hold.store(true, Ordering::SeqCst);
    let mut endpoint = resolve(&env(&format!("{}///", stub.base_url)), "ollama/test:8b").unwrap();
    assert_eq!(endpoint.root, stub.base_url.trim_end_matches("/v1"));
    endpoint.source.bearer = ocean_providers::SecretString::new("test-bearer");
    let response = tokio::time::timeout(Duration::from_secs(2), start(client(), endpoint))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({
            "ok": true, "state": "loading", "endpoint": "local", "loaded_before": ["already:8b"]
        })
    );
    assert_eq!(
        stub.running.lock().unwrap().as_ref().unwrap()["models"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    stub.generate.release.notify_one();
    settled(&stub).await;
    assert_eq!(
        *stub.generate.requests.lock().unwrap(),
        vec![(
            json!({"model": "test:8b"}),
            Some("Bearer test-bearer".into())
        )]
    );
    assert_eq!(
        stub.running.lock().unwrap().as_ref().unwrap()["models"][1]["name"],
        "test:8b"
    );
    stub.stop();
}

#[tokio::test]
async fn routes_and_listing_failures_have_supported_statuses() {
    let malformed = StubEndpoint::listing_stub(json!({"data": "invalid"})).await;
    let endpoint = resolve(&env(&malformed.base_url), "ollama/test:8b").unwrap();
    assert_eq!(
        start(client(), endpoint).await.err().unwrap().0,
        StatusCode::BAD_GATEWAY
    );
    malformed.stop();
    let stub = stub().await;
    let configured = env(&stub.base_url);
    for route in ["openai/test", "llamacpp/test", "test"] {
        let (status, Json(body)) = resolve(&configured, route).err().unwrap();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, json!({"ok": false, "error": ONLY_OLLAMA}));
    }
    for route in [
        "ollama",
        "ollama/",
        "ollama/ test",
        "ollama/a//b",
        "ollama/a?x",
    ] {
        assert_eq!(
            resolve(&configured, route).err().unwrap().0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        resolve(&ProviderEnv::default(), "ollama/test")
            .err()
            .unwrap()
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        resolve(&env("http://localhost:1"), "ollama/test")
            .err()
            .unwrap()
            .0,
        StatusCode::BAD_REQUEST
    );
    let endpoint = resolve(&configured, "ollama/missing").unwrap();
    assert_eq!(
        start(client(), endpoint).await.err().unwrap().0,
        StatusCode::NOT_FOUND
    );
    *stub.running.lock().unwrap() = None;
    let endpoint = resolve(&configured, "ollama/test:8b").unwrap();
    assert_eq!(
        start(client(), endpoint).await.err().unwrap().0,
        StatusCode::BAD_GATEWAY
    );
    assert!(stub.generate.requests.lock().unwrap().is_empty());
    stub.stop();
    let endpoint = resolve(&configured, "ollama/test:8b").unwrap();
    assert_eq!(
        start(client(), endpoint).await.err().unwrap().0,
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn listing_requires_every_entry_to_have_a_nonempty_string_id() {
    for data in [
        json!([{}]),
        json!([null]),
        json!([{"id": null}]),
        json!([{"id": 7}]),
        json!([{"id": ""}]),
        json!([{"id": "  "}]),
        json!([{"id": "another:8b"}, {}]),
        json!([{"id": "test:8b"}, {}]),
        json!([{}, {"id": "test:8b"}]),
    ] {
        let stub = StubEndpoint::listing_stub(json!({"data": data})).await;
        let endpoint = resolve(&env(&stub.base_url), "ollama/test:8b").unwrap();
        let (status, Json(body)) = start(client(), endpoint).await.err().unwrap();
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(
            body,
            json!({"ok": false, "error": "Ollama listing unavailable"})
        );
        stub.stop();
    }
    // Absence from a valid listing, including an empty one, is still a 404.
    for data in [json!([]), json!([{"id": "another:8b"}])] {
        let stub = StubEndpoint::listing_stub(json!({"data": data})).await;
        let endpoint = resolve(&env(&stub.base_url), "ollama/test:8b").unwrap();
        assert_eq!(
            start(client(), endpoint).await.err().unwrap().0,
            StatusCode::NOT_FOUND
        );
        stub.stop();
    }
}

#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Self;
    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

#[tokio::test]
async fn failed_preload_warns_without_changing_running_models() {
    for (status, text) in [
        (StatusCode::BAD_GATEWAY, "out of memory"),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"error":"out of memory Bearer private-token"}"#,
        ),
        (
            StatusCode::OK,
            "{\"done\":false}\n{\"error\":\"out of memory\"}\n",
        ),
        (
            StatusCode::OK,
            "{\"done\":true}\n{\"error\":\"out of memory\"}\n",
        ),
    ] {
        let stub = stub().await;
        *stub.generate.response.lock().unwrap() = Some((status, text.into()));
        let before = stub.running.lock().unwrap().clone();
        let capture = Capture(Arc::new(Mutex::new(Vec::new())));
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(capture.clone())
            .finish();
        let endpoint = resolve(&env(&stub.base_url), "ollama/test:8b").unwrap();
        start(client(), endpoint)
            .with_subscriber(subscriber)
            .await
            .unwrap();
        settled(&stub).await;
        // The stub signals before its HTTP response is consumed by the task.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if String::from_utf8_lossy(&capture.0.lock().unwrap()).contains("preload failed") {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(
            log.contains("WARN") && log.contains("out of memory"),
            "{log}"
        );
        assert!(!log.contains("private-token") && !log.contains("preload completed"));
        assert_eq!(*stub.running.lock().unwrap(), before);
        stub.stop();
    }
}

#[test]
fn completion_parsing_and_credential_redaction() {
    for text in [r#"{"done":true}"#, "{\"done\":false}\n{\"done\":true}\n"] {
        assert!(completion(text).is_ok());
    }
    for text in [
        "",
        "{}",
        "invalid",
        r#"{"done":false}"#,
        "{\"done\":true}\ninvalid",
        r#"{"error":"failed","done":true}"#,
    ] {
        assert!(completion(text).is_err());
    }
    let input =
        concat!("out of memory https://user:pass@example.com/file?token=hidden#fragment ",
        "Bearer hidden-token\nBasic hidden-basic\ntoken=hidden\napi_key=hidden\nsecret=hidden\n",
        "password=hidden\nsignature=hidden\ncookie=hidden\nset-cookie=hidden\n",
        "abcdefghijklmnopqrstuvwxyz0123456789\n");
    let clean = safe_error(input);
    assert!(
        clean.contains("out of memory") && clean.contains("https://[redacted]example.com/file")
    );
    for secret in [
        "user:pass",
        "hidden",
        "fragment",
        "abcdefghijklmnopqrstuvwxyz0123456789",
    ] {
        assert!(!clean.contains(secret), "{clean}");
    }
    assert!(safe_error(&"é".repeat(1000)).chars().count() <= 512);
}

#[tokio::test]
async fn route_requires_operator_credential() {
    use axum::{body::Body, http::Request, routing::post, Router};
    use tower::ServiceExt;

    for (key, credential, status, error) in [
        (
            Some("operator-test-key"),
            None,
            StatusCode::SERVICE_UNAVAILABLE,
            "operator_credential_missing",
        ),
        (
            Some("operator-test-key"),
            Some("wrong-key"),
            StatusCode::FORBIDDEN,
            "operator_credential_invalid",
        ),
        (
            None,
            Some("operator-test-key"),
            StatusCode::SERVICE_UNAVAILABLE,
            "operator_identity_unavailable",
        ),
    ] {
        let app = Router::new()
            .route("/v1/models/load", post(model_load))
            .with_state(Arc::new(OperatorIdentity::for_test(key, Vec::new())));
        let mut request =
            Request::post("/v1/models/load").header("content-type", "application/json");
        if let Some(value) = credential {
            request = request.header(crate::room_operator::OPERATOR_HEADER, value);
        }
        // Even an unsupported route must be rejected before provider resolution.
        let response = app
            .oneshot(
                request
                    .body(Body::from(r#"{"route":"openai/test"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"ok": false, "error": error})
        );
    }
    let operator = Arc::new(OperatorIdentity::for_test(
        Some("operator-test-key"),
        Vec::new(),
    ));
    let mut headers = HeaderMap::new();
    headers.insert(
        crate::room_operator::OPERATOR_HEADER,
        "operator-test-key".parse().unwrap(),
    );
    let (status, Json(body)) = model_load(
        State(operator),
        headers,
        Json(LoadRequest {
            route: "openai/test".into(),
        }),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"ok": false, "error": ONLY_OLLAMA}));
}

#[tokio::test]
async fn running_snapshot_requires_every_entry_to_have_a_nonempty_name() {
    let stub = stub().await;
    for models in [
        json!([{}]),
        json!([null]),
        json!([{"name": 7, "model": false}]),
        json!([{"name": ""}]),
        json!([{"model": "  "}]),
        json!([{"name": "already:8b"}, {}]),
    ] {
        *stub.running.lock().unwrap() = Some(json!({"models": models}));
        let endpoint = resolve(&env(&stub.base_url), "ollama/test:8b").unwrap();
        assert_eq!(
            start(client(), endpoint).await.err().unwrap().0,
            StatusCode::BAD_GATEWAY
        );
        assert!(stub.generate.requests.lock().unwrap().is_empty());
    }
    for (models, expected) in [
        (json!([]), json!([])),
        (
            json!([{"model": "fallback:8b"}, {"name": "", "model": "another:8b"}]),
            json!(["fallback:8b", "another:8b"]),
        ),
    ] {
        *stub.running.lock().unwrap() = Some(json!({"models": models}));
        let endpoint = resolve(&env(&stub.base_url), "ollama/test:8b").unwrap();
        let response = start(client(), endpoint).await.unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["loaded_before"],
            expected
        );
        settled(&stub).await;
    }
    stub.stop();
}

#[tokio::test]
async fn preload_refreshes_fresh_discovery_on_success_and_failure_locally_and_on_mesh() {
    use crate::local_model_discovery::{shared, tests::stub_endpoint_on};

    // Check synchronously when the outcome is logged, not after the slot is
    // released: waiting for settlement would hide a log-before-refresh race.
    struct OutcomeWriter {
        capture: Capture,
        requests: Arc<std::sync::atomic::AtomicUsize>,
        expected: usize,
    }
    impl std::io::Write for OutcomeWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if String::from_utf8_lossy(bytes).contains("Ollama preload") {
                assert_eq!(self.requests.load(Ordering::SeqCst), self.expected);
            }
            self.capture.write(bytes)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    for mesh in [false, true] {
        for fail in [false, true] {
            let tags = [("test:8b", "digest")];
            let stub = stub_endpoint_on(
                "127.0.0.1:0",
                &["test:8b"],
                None,
                &[],
                &[],
                &[],
                Some(&tags),
            )
            .await;
            *stub.running.lock().unwrap() = Some(json!({"models": []}));
            if fail {
                *stub.generate.response.lock().unwrap() =
                    Some((StatusCode::OK, r#"{"error":"out of memory"}"#.into()));
            }
            let mut configured = env(&stub.base_url);
            configured.vars.insert(
                "OCEAN_MESH_PEERS".into(),
                format!(
                    "studio={0}/,duplicate={0}///",
                    stub.base_url.replace("/v1", "/unused/../v1")
                ),
            );
            let route = if mesh {
                "mesh/test:8b@studio"
            } else {
                "ollama/test:8b"
            };
            let endpoint = resolve(&configured, route).unwrap();
            let sources = [
                resolve(&configured, "ollama/test:8b").unwrap().source,
                resolve(&configured, "mesh/test:8b@studio").unwrap().source,
            ];
            let discovery = shared();
            for source in &sources {
                discovery.refresh_now(source).await;
            }
            let before = discovery.discovered(&sources).await;
            assert_eq!(before.len(), 2);
            assert!(before
                .iter()
                .all(|entry| entry.local["test:8b"].loaded == Some(false)));
            let primed_requests = stub.list_requests.load(Ordering::SeqCst);
            // A fresh discovery read must not perform I/O.
            discovery.discovered(&sources).await;
            assert_eq!(stub.list_requests.load(Ordering::SeqCst), primed_requests);

            let capture = Capture(Arc::new(Mutex::new(Vec::new())));
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_max_level(tracing::Level::INFO)
                .with_writer({
                    let capture = capture.clone();
                    let requests = stub.list_requests.clone();
                    move || OutcomeWriter {
                        capture: capture.clone(),
                        requests: requests.clone(),
                        expected: primed_requests + 3,
                    }
                })
                .finish();
            assert_eq!(
                start(client(), endpoint)
                    .with_subscriber(subscriber)
                    .await
                    .unwrap()
                    .status(),
                StatusCode::ACCEPTED
            );
            settled(&stub).await;
            // Admission lists once; completion refreshes both fresh cache entries.
            assert_eq!(
                stub.list_requests.load(Ordering::SeqCst),
                primed_requests + 3
            );
            let after = discovery.discovered(&sources).await;
            assert_eq!(after.len(), 2);
            assert!(after
                .iter()
                .all(|entry| entry.local["test:8b"].loaded == Some(!fail)));
            assert_eq!(
                stub.list_requests.load(Ordering::SeqCst),
                primed_requests + 3
            );
            let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            assert!(log.contains(if fail {
                "preload failed"
            } else {
                "preload completed"
            }));
            stub.stop();
        }
    }
}

#[tokio::test]
async fn refreshes_distinct_cache_entries_concurrently_with_a_bound() {
    let stub = stub().await;
    stub.listing_delay_ms.store(1_000, Ordering::SeqCst);
    let sources: Vec<_> = (0..6)
        .map(|index| LocalModelSource {
            provider: ProviderId::Mesh,
            // Different discovery keys, all resolving to this stub's /v1.
            base_url: stub
                .base_url
                .replace("/v1", &format!("/alias{index}/../v1")),
            bearer: None,
        })
        .collect();
    let refresh = tokio::spawn(refresh_sources(sources));
    // Serial refreshes cannot start four listings before the first responds.
    tokio::time::timeout(Duration::from_millis(750), async {
        while stub.list_requests.load(Ordering::SeqCst) < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(stub.list_requests.load(Ordering::SeqCst), 4);
    assert!(!refresh.is_finished());
    tokio::time::timeout(Duration::from_secs(4), refresh)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stub.list_requests.load(Ordering::SeqCst), 6);
    stub.stop();
}

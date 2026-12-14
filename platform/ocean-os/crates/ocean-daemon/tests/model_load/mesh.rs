use super::*;
use crate::local_model_discovery::tests::{stub_endpoint_on, StubEndpoint};
use axum::{routing::get, Router};
use std::sync::atomic::Ordering;

fn peers_env(peers: &str) -> ProviderEnv {
    let mut env = ProviderEnv::default();
    env.vars.insert("OCEAN_MESH_PEERS".into(), peers.into());
    env
}
fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}
async fn peer() -> StubEndpoint {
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
    *stub.running.lock().unwrap() = Some(json!({"models": [{"name": "already:8b"}]}));
    stub
}
async fn status(env: &ProviderEnv, route: &str) -> StatusCode {
    match resolve(env, route) {
        Err(error) => error.0,
        Ok(endpoint) => start(client(), endpoint)
            .await
            .err()
            .map_or(StatusCode::OK, |e| e.0),
    }
}

#[tokio::test]
async fn loads_a_peer_model_with_the_wire_id_and_prior_running_names() {
    let stub = peer().await;
    stub.generate.hold.store(true, Ordering::SeqCst);
    let env = peers_env(&format!("studio={}/", stub.base_url));
    let endpoint = resolve(&env, "mesh/test:8b@studio").unwrap();
    assert_eq!(endpoint.name, "studio");
    assert!(endpoint.source.bearer.is_none());
    let response = start(client(), endpoint).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({
            "ok": true, "state": "loading", "endpoint": "studio", "loaded_before": ["already:8b"]
        })
    );
    let endpoint = resolve(&env, "mesh/test:8b@studio").unwrap();
    let (status, Json(body)) = start(client(), endpoint).await.err().unwrap();
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body,
        json!({
            "ok": false, "error": "the studio endpoint is already loading `test:8b`",
            "state": "loading", "endpoint": "studio", "loading": "test:8b"
        })
    );
    // Equivalent URL spellings share admission after reqwest normalizes dot segments.
    let mut local = ProviderEnv::default();
    local.vars.insert(
        "OCEAN_OLLAMA_BASE_URL".into(),
        stub.base_url.replace("/v1", "/unused/../v1"),
    );
    let endpoint = resolve(&local, "ollama/test:8b").unwrap();
    assert_eq!(
        start(client(), endpoint).await.err().unwrap().0,
        StatusCode::CONFLICT
    );
    stub.generate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), stub.generate.completed.notified())
        .await
        .unwrap();
    assert_eq!(
        *stub.generate.requests.lock().unwrap(),
        vec![(json!({"model": "test:8b"}), None)]
    );
    stub.stop();
}

#[tokio::test]
async fn loads_an_alias_listed_only_by_native_tags() {
    let tags = [("test:8b", "digest"), ("test:latest", "digest")];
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
    let env = peers_env(&format!("studio={}", stub.base_url));
    let endpoint = resolve(&env, "mesh/test:latest@studio").unwrap();
    let response = start(client(), endpoint).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    tokio::time::timeout(Duration::from_secs(2), stub.generate.completed.notified())
        .await
        .unwrap();
    assert_eq!(
        *stub.generate.requests.lock().unwrap(),
        vec![(json!({"model": "test:latest"}), None)]
    );
    stub.stop();
}

#[tokio::test]
async fn unknown_or_malformed_peer_routes_are_404() {
    let stub = peer().await;
    let env = peers_env(&format!("studio={}", stub.base_url));
    for route in [
        "mesh/test:8b@other",
        "mesh/test:8b",
        "mesh/@studio",
        "mesh/ x@studio",
        "mesh/a//b@studio",
        "mesh/a?x@studio",
        "mesh/test:8b@http://127.0.0.1:1/v1",
        "mesh/",
    ] {
        assert_eq!(status(&env, route).await, StatusCode::NOT_FOUND, "{route}");
    }
    assert_eq!(
        status(&ProviderEnv::default(), "mesh/test:8b@studio").await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(stub.list_requests.load(Ordering::SeqCst), 0);
    stub.stop();
}

#[tokio::test]
async fn a_peer_base_without_v1_is_ollama_only() {
    let env = peers_env("studio=http://127.0.0.1:1");
    let (code, Json(body)) = resolve(&env, "mesh/test:8b@studio").err().unwrap();
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"ok": false, "error": ONLY_OLLAMA}));
}

async fn tags_stub(
    tags: Option<(StatusCode, &'static str)>,
) -> (String, tokio::task::JoinHandle<()>) {
    let mut app = Router::new();
    if let Some((code, text)) = tags {
        app = app.route("/api/tags", get(move || async move { (code, text) }));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    (
        base,
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        }),
    )
}

#[tokio::test]
async fn a_failed_tags_probe_is_ollama_only_and_never_generates() {
    let ok = (StatusCode::OK, r#"{"models":"x"}"#);
    for tags in [
        None,
        Some((StatusCode::INTERNAL_SERVER_ERROR, r#"{"models":[]}"#)),
        Some((StatusCode::OK, "not json")),
        Some(ok),
        Some((StatusCode::OK, r#"{"data":[]}"#)),
    ] {
        let (base, server) = tags_stub(tags).await;
        let env = peers_env(&format!("studio={base}"));
        let (code, Json(body)) = start(client(), resolve(&env, "mesh/test:8b@studio").unwrap())
            .await
            .err()
            .unwrap();
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(body, json!({"ok": false, "error": ONLY_OLLAMA}));
        server.abort();
    }
    // An unreachable peer is the same 400, not a listing 502.
    assert_eq!(
        status(
            &peers_env("studio=http://127.0.0.1:1/v1"),
            "mesh/test:8b@studio"
        )
        .await,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn after_the_probe_unlisted_and_unavailable_state_keep_their_statuses() {
    let stub = peer().await;
    let env = peers_env(&format!("studio={}", stub.base_url));
    assert_eq!(
        status(&env, "mesh/missing@studio").await,
        StatusCode::NOT_FOUND
    );
    *stub.running.lock().unwrap() = None;
    assert_eq!(
        status(&env, "mesh/test:8b@studio").await,
        StatusCode::BAD_GATEWAY
    );
    assert!(stub.generate.requests.lock().unwrap().is_empty());
    // The probe passes, but the peer's model listing is unavailable.
    let (base, server) = tags_stub(Some((StatusCode::OK, r#"{"models":[]}"#))).await;
    let env = peers_env(&format!("studio={base}"));
    assert_eq!(
        status(&env, "mesh/test:8b@studio").await,
        StatusCode::BAD_GATEWAY
    );
    server.abort();
    stub.stop();
}

#[tokio::test]
async fn malformed_native_tag_entries_are_a_listing_502_and_never_generate() {
    for tags in [r#"{"models":[{}]}"#, r#"{"models":[{"name":"  "}]}"#] {
        let app = Router::new()
            .route(
                "/api/tags",
                get(move || async move { (StatusCode::OK, tags) }),
            )
            .route(
                "/v1/models",
                get(|| async { r#"{"data":[{"id":"test:8b"}]}"# }),
            )
            .route("/api/ps", get(|| async { r#"{"models":[]}"# }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let env = peers_env(&format!("studio={base}"));
        assert_eq!(
            status(&env, "mesh/test:8b@studio").await,
            StatusCode::BAD_GATEWAY
        );
        server.abort();
    }
}

#[test]
fn normalized_generate_urls_share_a_slot() {
    for (explicit, implicit) in [
        ("http://ollama.example:80", "http://ollama.example"),
        (
            "https://ollama.example:443/prefix",
            "https://ollama.example/prefix",
        ),
    ] {
        let slot = Slot::claim(explicit, "first:8b").unwrap();
        assert_eq!(
            Slot::claim(implicit, "second:8b").err().unwrap(),
            "first:8b"
        );
        drop(slot);
        let _next = Slot::claim(implicit, "second:8b").unwrap();
    }
}

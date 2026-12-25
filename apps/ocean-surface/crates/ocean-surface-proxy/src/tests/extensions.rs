//! The list of installed extensions: signed in, reduced, and nothing but a read.
use super::*;
use serde_json::{json, Value};

pub(super) type Seen = Arc<Mutex<Vec<(String, HeaderMap)>>>;

/// The proxy, signed in with an operator key at hand, before a daemon that gives
/// one answer to everything.
pub(super) async fn proxy(status: StatusCode, answer: String) -> (Router, Seen, tempfile::TempDir) {
    let seen = Seen::default();
    let log = seen.clone();
    let daemon = Router::new().fallback(move |request: Request<Body>| {
        let line = format!("{} {}", request.method(), request.uri());
        log.lock().unwrap().push((line, request.headers().clone()));
        async move { (status, answer) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, daemon).await });

    let dist = tempfile::tempdir().unwrap();
    let key = dist.path().join("operator.key");
    write_private_fixture(&key, "proxy-owned-authority\n");
    let mut state = auth_test_state();
    let inner = Arc::get_mut(&mut state).unwrap();
    inner.daemon_url = format!("http://{address}");
    inner.operator_key_path = key;
    (build_app(state, &dist.path().join("web")), seen, dist)
}

pub(super) async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    signed_in: bool,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if signed_in {
        request = request.header(header::COOKIE, "ocean_session=test-session");
    }
    let request = request.body(Body::empty()).unwrap();
    let answer = app.clone().oneshot(request).await.unwrap();
    let status = answer.status();
    let body = to_bytes(answer.into_body(), 64 * 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

#[tokio::test]
async fn only_a_signed_in_browser_gets_the_list_and_only_what_the_panel_shows() {
    let shown = json!({"extensions": [{
        "extension": {
            "id": "example.a", "name": "Example", "version": "1.2.0",
            "digest": "sha256:ab", "installed": true, "artifact_verified": true,
            "manifest_valid": true, "compatible": true, "trusted": true,
            "global_enabled": false,
            "projects": [{"id": "p-1", "name": "Notes", "enabled": true}],
            "resources": {"services": [{"id": "main"}]},
        },
        "runtime": [{"service_id": "main", "state": "backoff", "reason": "ping_timeout"}],
    }]});
    let mut full = shown.clone();
    full["ok"] = json!(true);
    full["state_revision"] = json!(7);
    let row = &mut full["extensions"][0];
    row["extension"]["source"] = json!({"kind": "local-path", "path": "/srv/private"});
    row["extension"]["granted_capabilities"] = json!({"env": ["PRIVATE_NAME"]});
    row["extension"]["resources"]["services"][0]["entry"] = json!("bin/main");
    row["runtime"][0]["pid"] = json!(4242);
    let (app, seen, _dist) = proxy(StatusCode::OK, full.to_string()).await;

    let (status, _) = send(&app, "GET", "/v1/extensions", false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(seen.lock().unwrap().is_empty());

    let answer = send(&app, "GET", "/v1/extensions", true).await;
    assert_eq!(answer, (StatusCode::OK, shown));
    let seen = seen.lock().unwrap();
    let (line, headers) = &seen[0];
    assert_eq!(line, "GET /v1/extensions");
    for name in ["x-ocean-operator", "cookie"] {
        assert!(!headers.contains_key(name), "{name}");
    }
}

#[tokio::test]
async fn no_change_of_an_extension_is_handed_on() {
    let (app, seen, _dist) = proxy(StatusCode::OK, "{}".into()).await;
    for (method, path) in [
        ("POST", ""),
        ("POST", "/install"),
        ("POST", "/example.a/trust"),
        ("POST", "/example.a/enable"),
        ("POST", "/example.a/disable"),
        ("POST", "/example.a/update"),
        ("DELETE", "/example.a"),
        ("GET", "/example.a/inspect"),
    ] {
        let (status, _) = send(&app, method, &format!("/v1/extensions{path}"), true).await;
        assert!(status.is_client_error(), "{method} {path}: {status}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_answer_without_a_list_keeps_its_meaning() {
    let unsupported = json!({"ok": false, "error": "extension_listing_unsupported"});
    let busy = json!({"ok": false, "error": "extension_state_busy", "retryable": true});
    // The first daemons with a list did not name the projects.
    let older = json!({"ok": true, "extensions": [{"extension": {"id": "a"}, "runtime": []}]});
    for (status, answer, expected) in [
        (
            StatusCode::SERVICE_UNAVAILABLE,
            busy.to_string(),
            (StatusCode::SERVICE_UNAVAILABLE, busy),
        ),
        (
            StatusCode::NOT_FOUND,
            String::new(),
            (StatusCode::NOT_FOUND, Value::Null),
        ),
        (
            StatusCode::OK,
            older.to_string(),
            (StatusCode::NOT_FOUND, unsupported),
        ),
    ] {
        let (app, _, _dist) = proxy(status, answer).await;
        assert_eq!(send(&app, "GET", "/v1/extensions", true).await, expected);
    }
}

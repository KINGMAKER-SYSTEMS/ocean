//! Buffered daemon replies must arrive in full before their status is forwarded.
use super::*;

// Raw HTTP lets the fixture advertise more bytes than it actually sends, or
// stall after headers: both failures occur after send() has already succeeded.
async fn raw_daemon(reply: &'static [u8], stall: bool) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        socket.write_all(reply).await.unwrap();
        socket.flush().await.unwrap();
        if stall {
            std::future::pending::<()>().await;
        }
    });
    (format!("http://{addr}"), task)
}

async fn forward(method: &str, path: &str, reply: &'static [u8]) -> axum::response::Response {
    let (url, task) = raw_daemon(reply, false).await;
    let mut state = auth_test_state();
    let inner = Arc::get_mut(&mut state).unwrap();
    inner.daemon_url = url;
    // No operator credentials or live services are needed by this fixture.
    inner.basic_auth = None;
    let dist = tempfile::tempdir().unwrap();
    let response = build_app(state, dist.path())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    task.await.unwrap();
    response
}

async fn assert_unreachable(response: axum::response::Response) {
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(!response.headers().contains_key(header::CONTENT_DISPOSITION));
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        to_bytes(response.into_body(), 1024).await.unwrap(),
        "daemon unreachable"
    );
}

#[tokio::test]
async fn truncated_replies_fail_on_every_buffered_forwarding_lane() {
    for (method, path) in [
        ("POST", "/v1/agent/turns"),
        ("POST", "/v1/agent/sessions"),
        ("GET", "/v1/agent/sessions"),
        ("GET", "/v1/models"),
        ("POST", "/v1/model"),
        ("GET", "/v1/fs/dirs"),
        ("PATCH", "/v1/projects/project"),
        ("GET", "/v1/longhouse/demo"),
        ("GET", "/v1/rooms/persistent"),
        ("GET", "/v1/rooms/persistent/room/attachments/file"),
        ("GET", "/v1/auth/providers"),
        ("GET", "/v1/extensions"),
    ] {
        let response = forward(method, path, b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nContent-Type: application/json\r\nContent-Disposition: attachment; filename=partial\r\nConnection: close\r\n\r\n{\"partial\":").await;
        assert_unreachable(response).await;
    }
}

#[tokio::test]
async fn complete_error_and_empty_replies_are_preserved() {
    for path in [
        "/v1/models",
        "/v1/rooms/persistent/room/attachments/file",
        "/v1/auth/providers",
    ] {
        let response = forward("GET", path, b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(to_bytes(response.into_body(), 1024).await.unwrap(), "{}");
        let response = forward(
            "GET",
            path,
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(to_bytes(response.into_body(), 1024)
            .await
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
async fn timeout_after_headers_is_a_bad_gateway() {
    let (url, task) = raw_daemon(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{", true).await;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(200))
        .build()
        .unwrap();
    let response = client
        .get(url)
        .send()
        .await
        .expect("headers arrive before timeout");
    let failure = super::super::read_daemon_body(response)
        .await
        .expect_err("body must time out");
    task.abort();
    assert_unreachable(failure).await;
}

const OBSERVATORY_ROUTES: [&str; 2] = [
    "/v1/observatory/snapshot",
    "/v1/observatory/replay?after=fixture-cursor",
];

async fn forward_observatory(
    path: &str,
    reply: &'static [u8],
    stall: bool,
) -> (axum::response::Response, tokio::task::JoinHandle<()>) {
    let (url, task) = raw_daemon(reply, stall).await;
    let credential_dir = tempfile::tempdir().unwrap();
    let token_path = credential_dir.path().join("observer-token");
    write_private_fixture(&token_path, "synthetic-observer-token\n");
    let mut state = auth_test_state();
    let inner = Arc::get_mut(&mut state).unwrap();
    inner.daemon_url = url;
    inner.observer_token_path = token_path;
    inner.http_json = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(200))
        .build()
        .unwrap();
    let dist = tempfile::tempdir().unwrap();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        build_app(state, dist.path()).oneshot(
            Request::builder()
                .uri(path)
                .header(header::COOKIE, "ocean_session=test-session")
                .body(Body::empty())
                .unwrap(),
        ),
    )
    .await
    .expect("proxy response must not wait forever")
    .unwrap();
    (response, task)
}

const OBSERVATORY_PARTIAL: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nContent-Type: application/json\r\nCache-Control: private\r\nPragma: upstream-pragma\r\nExpires: upstream-expiry\r\nX-Observatory-Cursor: incomplete-cursor\r\nX-Observatory-Instance: fixture-instance\r\nConnection: close\r\n\r\n{";

async fn assert_observatory_unreachable(response: axum::response::Response) {
    for name in [
        "cache-control",
        "pragma",
        "expires",
        "x-observatory-cursor",
        "x-observatory-instance",
    ] {
        assert!(!response.headers().contains_key(name), "{name}");
    }
    assert_unreachable(response).await;
}

#[tokio::test]
async fn observatory_truncated_bodies_fail_without_upstream_headers() {
    for path in OBSERVATORY_ROUTES {
        let (response, task) = forward_observatory(path, OBSERVATORY_PARTIAL, false).await;
        task.await.unwrap();
        assert_observatory_unreachable(response).await;
    }
}

#[tokio::test]
async fn observatory_body_timeouts_fail_without_upstream_headers() {
    for path in OBSERVATORY_ROUTES {
        let (response, task) = forward_observatory(path, OBSERVATORY_PARTIAL, true).await;
        task.abort();
        assert_observatory_unreachable(response).await;
    }
}

#[tokio::test]
async fn observatory_complete_replies_keep_status_body_and_headers() {
    for path in OBSERVATORY_ROUTES {
        let (response, task) = forward_observatory(path, b"HTTP/1.1 409 Conflict\r\nContent-Length: 2\r\nContent-Type: application/json\r\nCache-Control: private\r\nPragma: no-cache\r\nExpires: 0\r\nX-Observatory-Cursor: fixture-cursor\r\nX-Observatory-Instance: fixture-instance\r\nConnection: close\r\n\r\n{}", false).await;
        task.await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        for (name, value) in [
            ("content-type", "application/json"),
            ("cache-control", "private"),
            ("pragma", "no-cache"),
            ("expires", "0"),
            ("x-observatory-cursor", "fixture-cursor"),
            ("x-observatory-instance", "fixture-instance"),
        ] {
            assert_eq!(response.headers()[name], value, "{name}");
        }
        assert_eq!(to_bytes(response.into_body(), 1024).await.unwrap(), "{}");
    }
}

#[tokio::test]
async fn observatory_events_returns_before_the_stream_finishes() {
    let (response, task) = forward_observatory(
        "/v1/observatory/events",
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nid: 1\ndata: {}\n\n",
        true,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert!(!task.is_finished(), "upstream stream is still open");
    task.abort();
}

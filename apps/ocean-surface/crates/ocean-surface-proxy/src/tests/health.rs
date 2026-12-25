//! The browser asks this proxy whether the daemon starts a repeated message once.
use super::session_list::{daemon, Page};
use super::*;
use serde_json::Value;

#[tokio::test]
async fn health_passes_on_what_the_daemon_says_about_messages() {
    let page: Page = Arc::new(Mutex::new((StatusCode::OK, r#"{"session_messages":3}"#)));
    let mut state = auth_test_state();
    Arc::get_mut(&mut state).unwrap().daemon_url = daemon(page.clone()).await;
    let dist = tempfile::tempdir().unwrap();
    let app = build_app(state, dist.path());
    let health = || {
        let request = Request::builder().uri("/health").body(Body::empty());
        let answer = app.clone().oneshot(request.unwrap());
        async {
            let answer = answer.await.unwrap();
            assert_eq!(answer.status(), StatusCode::OK);
            let body = to_bytes(answer.into_body(), 4096).await.unwrap();
            serde_json::from_slice::<Value>(&body).unwrap()
        }
    };
    assert_eq!(health().await["session_messages"], 3);

    // An older daemon, and one that does not answer. The proxy itself is well.
    for answer in [
        (StatusCode::OK, r#"{"ok":true}"#),
        (StatusCode::BAD_GATEWAY, "down"),
    ] {
        *page.lock().unwrap() = answer;
        let health = health().await;
        assert_eq!(health["session_messages"], Value::Null);
        assert_eq!(health["ok"], true);
    }
}

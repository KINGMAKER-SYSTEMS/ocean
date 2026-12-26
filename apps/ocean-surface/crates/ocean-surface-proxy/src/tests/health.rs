//! The browser asks this proxy whether the daemon takes a repeated message once.
use super::session_list::{daemon, Page};
use super::*;
use serde_json::{json, Value};

#[tokio::test]
async fn health_passes_on_what_the_daemon_says_about_messages() {
    let page: Page = Arc::new(Mutex::new((
        StatusCode::OK,
        r#"{"session_messages":3,"room_messages":1}"#,
    )));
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
    let known = health().await;
    assert_eq!(
        (&known["session_messages"], &known["room_messages"]),
        (&json!(3), &json!(1))
    );

    // An older daemon, and one that does not answer. The proxy itself is well.
    for (status, answer, known) in [
        (StatusCode::OK, r#"{"ok":true}"#, json!(0)),
        (StatusCode::OK, "<html>", Value::Null),
        (StatusCode::BAD_GATEWAY, r#"{"ok":false}"#, Value::Null),
    ] {
        *page.lock().unwrap() = (status, answer);
        let health = health().await;
        for of in ["session_messages", "room_messages"] {
            assert_eq!(health[of], known, "{of}: {status} {answer}");
        }
        assert_eq!(health["ok"], true);
    }
}

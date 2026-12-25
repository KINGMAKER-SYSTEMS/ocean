//! Routes that the app needs and that carry nothing of the browser's to the daemon.
use super::extensions::{proxy, send};
use super::*;
use serde_json::json;

#[tokio::test]
async fn a_signed_in_browser_reaches_these_routes_without_the_operator_key() {
    let (app, seen, _dist) = proxy(StatusCode::OK, r#"{"ok":true}"#.into()).await;
    for (method, uri) in [
        ("GET", "/v1/status"),
        ("GET", "/v1/jobs?running=true"),
        ("POST", "/v1/jobs/12/stop"),
        ("GET", "/v1/sessions/c1/changes"),
        ("POST", "/v1/sessions/c1/undo"),
    ] {
        let (status, _) = send(&app, method, uri, false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        assert!(seen.lock().unwrap().is_empty(), "{uri}");

        let answer = send(&app, method, uri, true).await;
        assert_eq!(answer, (StatusCode::OK, json!({ "ok": true })), "{uri}");
        let (line, headers) = seen.lock().unwrap().remove(0);
        assert_eq!(line, format!("{method} {uri}"));
        for name in ["x-ocean-operator", "cookie"] {
            assert!(!headers.contains_key(name), "{uri}: {name}");
        }
    }
}

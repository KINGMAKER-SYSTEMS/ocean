mod fixture;

use std::process::Output;

use fixture::{stdout_json, Reply};
use serde_json::json;

const BUSY: &str = r#"{"ok":false,"error":"extension_state_busy","retryable":true}"#;

/// The lines of the requests that `ocean-rs extension ARGS` sends for `replies`.
fn run(args: &[&str], replies: &[(u16, &str)]) -> (Vec<String>, Output) {
    let replies = replies
        .iter()
        .map(|(status, body)| Reply::Http(*status, (*body).to_owned()))
        .collect();
    let (requests, output) = fixture::run(args, replies, |_| ());
    let lines = requests.into_iter().map(|request| request.line).collect();
    (lines, output)
}

#[test]
fn list_and_status_print_the_daemon_json_unchanged() {
    let list = json!({
        "ok": true,
        "state_revision": 7,
        "extensions": [{
            "extension": {"id": "example.a", "digest": "sha256:00", "project_id": null},
            "runtime": [{"service_id": "bridge", "state": "healthy", "pid": 42}]
        }]
    });
    let (requests, output) = run(&["list"], &[(200, &list.to_string())]);
    assert_eq!(requests, ["GET /v1/extensions HTTP/1.1"]);
    assert_eq!(stdout_json(&output), list);
    assert!(output.status.success());

    let project = "11111111-2222-4333-8444-555555555555";
    let (requests, output) = run(
        &["list", "--project-id", project],
        &[(200, &list.to_string())],
    );
    assert_eq!(
        requests,
        [format!("GET /v1/extensions?project_id={project} HTTP/1.1")]
    );
    assert!(output.status.success());

    let status = json!({"ok": true, "id": "example.a", "probe_run": false, "services": []});
    let (requests, output) = run(&["status", "example.a"], &[(200, &status.to_string())]);
    assert_eq!(requests, ["GET /v1/extensions/example.a/status HTTP/1.1"]);
    assert_eq!(stdout_json(&output), status);
    assert!(output.status.success());
}

#[test]
fn a_busy_list_is_retried_and_then_reported() {
    let ready = json!({"ok": true, "state_revision": 8, "extensions": []});
    let (requests, output) = run(
        &["list"],
        &[(503, BUSY), (503, BUSY), (200, &ready.to_string())],
    );
    assert_eq!(requests.len(), 3);
    assert_eq!(stdout_json(&output), ready);
    assert!(output.status.success());

    let (requests, output) = run(&["list"], &[(503, BUSY); 5]);
    assert_eq!(requests.len(), 5);
    assert_eq!(stdout_json(&output)["error"], "extension_state_busy");
    assert!(!output.status.success());
}

#[test]
fn other_failures_are_not_retried() {
    let body = r#"{"ok":false,"error":"extension_state_unavailable"}"#;
    let (requests, output) = run(&["list"], &[(500, body)]);
    assert_eq!(requests.len(), 1);
    assert_eq!(stdout_json(&output)["error"], "extension_state_unavailable");
    assert!(!output.status.success());
}

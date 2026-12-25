//! Every command reaches the daemon, however its URL is written.

mod stub;

use std::thread;

use serde_json::{json, Value};
use stub::Stub;

/// Run a command whose requests have to begin like these.
fn check_url(suffix: &str, via_env: bool, args: &[&str], expected: &[&str], answer: Value) {
    let daemon = Stub::start();
    let url = format!("http://{}{suffix}", daemon.address);
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ocean-rs"));
    // Do not inherit an operator's daemon URL or proxy for these local fixtures.
    command
        .env_remove("OCEAN_DAEMON_URL")
        .env_remove("OCEAN_CLI_PERMISSION")
        .env("NO_PROXY", "*");
    if via_env {
        command.env("OCEAN_DAEMON_URL", url);
    } else {
        command.args(["--url", &url]);
    }
    let output = thread::scope(|scope| {
        scope.spawn(|| {
            for line in expected {
                daemon.expect(line).reply(answer.clone());
            }
        });
        command.args(args).output().unwrap()
    });
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn daemon_url_normalized_for_flags_and_environment() {
    const ID: &str = "00000000-0000-0000-0000-000000000001";
    let turn = json!({"message_id": ID, "session_id": ID});
    // One answer that suits every request of the prompt.
    let mut prompt = stub::message(&turn, "r", stub::done("hello\n", false));
    prompt["session_messages"] = json!(4);
    prompt["status"] = json!("running");
    prompt["event_id_prefix"] = json!("");
    for suffix in ["", "/", "///"] {
        for via_env in [false, true] {
            check_url(
                suffix,
                via_env,
                &["health"],
                &["GET /health"],
                json!({"ok": true, "service": "ocean", "version": "test", "backend": "test"}),
            );
            check_url(
                suffix,
                via_env,
                &["prompt", "hello"],
                &[
                    "GET /health",
                    "POST /v1/agent/turns",
                    "GET /v1/messages/",
                    "GET /v1/sessions/",
                ],
                prompt.clone(),
            );
            check_url(
                suffix,
                via_env,
                &["session", ID],
                &[&format!("GET /v1/sessions/{ID}")],
                json!({"ok": true}),
            );
        }
    }
}

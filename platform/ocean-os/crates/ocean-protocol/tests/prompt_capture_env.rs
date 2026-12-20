//! `capture_request_body` must stay strictly opt-in behind
//! `OCEAN_PROMPT_CAPTURE_DIR`: unset or empty writes nothing, and a real
//! directory receives exactly one envelope describing the request it was
//! given. This file is its own test target (and process) because the single
//! test mutates process environment state sequentially.
use std::fs;

use ocean_protocol::prompt_capture::capture_request_body;
use serde_json::{json, Value};
use tempfile::TempDir;

fn file_count(dir: &TempDir) -> usize {
    fs::read_dir(dir.path())
        .expect("list capture dir")
        .filter_map(|entry| entry.ok())
        .count()
}

#[test]
fn capture_request_body_is_gated_by_the_capture_dir_env_var() {
    let api = "anthropic-messages";
    let provider = "anthropic";
    let model = "claude-test-model";
    let body = json!({
        "system": "exact system instruction",
        "messages": [{"role": "user", "content": "hello"}],
    });

    // (1) Unset: capture stays disabled and nothing is written.
    std::env::remove_var("OCEAN_PROMPT_CAPTURE_DIR");
    let unset_dir = TempDir::new().expect("temp dir");
    capture_request_body(api, provider, model, &body);
    assert_eq!(file_count(&unset_dir), 0, "unset gate must not write");

    // (2) Empty string: still disabled.
    std::env::set_var("OCEAN_PROMPT_CAPTURE_DIR", "");
    let empty_dir = TempDir::new().expect("temp dir");
    capture_request_body(api, provider, model, &body);
    assert_eq!(file_count(&empty_dir), 0, "empty gate must not write");

    // (3) A real directory: exactly one capture file with the given fields.
    let capture_dir = TempDir::new().expect("temp dir");
    std::env::set_var("OCEAN_PROMPT_CAPTURE_DIR", capture_dir.path());
    capture_request_body(api, provider, model, &body);
    let mut entries: Vec<_> = fs::read_dir(capture_dir.path())
        .expect("list capture dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert_eq!(entries.len(), 1, "exactly one capture file");
    let captured: Value =
        serde_json::from_slice(&fs::read(&entries.remove(0)).expect("read capture"))
            .expect("valid json");
    assert_eq!(captured["capture_format"], "ocean-provider-request-v1");
    assert_eq!(captured["api"], api);
    assert_eq!(captured["provider"], provider);
    assert_eq!(captured["model"], model);
    assert_eq!(captured["request_body"], body);

    // Leave the environment clean for anything else in this process.
    std::env::remove_var("OCEAN_PROMPT_CAPTURE_DIR");
}

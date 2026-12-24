//! `gate_queue_ahead`, which decides whether a turn shows "waiting for local
//! model".
//!
//! This test reads no environment variables and touches no gate directory:
//! every case here is a route without a line on this machine, which returns
//! before the gate directory is consulted.

use ocean_protocol::providers::openai::gate_queue_ahead;

#[test]
fn gate_queue_ahead_is_none_without_a_line_on_this_machine() {
    let cases = [
        ("openai", "https://api.openai.com/v1", "gpt-4o"),
        ("openai", "http://127.0.0.1:8080/v1", "gpt-4o"),
        ("anthropic", "http://localhost:8080", "claude"),
        (
            "openai-compatible",
            "https://api.example.com/v1",
            "some-model",
        ),
        (
            "openai-compatible",
            "http://203.0.113.7:8000/v1",
            "some-model",
        ),
        (
            "openai-compatible",
            "http://192.168.1.20:8000/v1",
            "some-model",
        ),
    ];
    for (provider, url, model) in cases {
        assert_eq!(
            gate_queue_ahead(provider, url, model),
            None,
            "{provider} on {url}"
        );
    }
}

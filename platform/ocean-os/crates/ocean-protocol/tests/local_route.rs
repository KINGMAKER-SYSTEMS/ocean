//! The public route checks that decide whether a turn shows "waiting for local
//! model": `is_local_route` and `gate_queue_ahead`.
//!
//! These tests read no environment variables and touch no gate directory:
//! every `gate_queue_ahead` case here is a cloud route, which returns before
//! the gate directory is consulted.

use ocean_protocol::providers::openai::{gate_queue_ahead, is_local_route};

#[test]
fn named_local_providers_are_local_on_any_url() {
    for provider in ["ollama", "mesh", "llama-cpp"] {
        for url in [
            "http://127.0.0.1:11434",
            "http://localhost:8080/v1",
            "http://192.168.1.20:1234/v1",
            "https://models.example.com/v1",
        ] {
            assert!(is_local_route(provider, url), "{provider} on {url}");
        }
    }
}

#[test]
fn openai_compatible_is_local_only_on_loopback() {
    for url in [
        "http://127.0.0.1:1234/v1",
        "http://localhost:1234/v1",
        "http://[::1]:1234/v1",
    ] {
        assert!(is_local_route("openai-compatible", url), "{url}");
    }
    for url in [
        "https://api.example.com/v1",
        "http://203.0.113.7:8000/v1",
        "not a url",
    ] {
        assert!(!is_local_route("openai-compatible", url), "{url}");
    }
}

#[test]
fn cloud_providers_are_not_local_even_on_loopback() {
    for provider in ["openai", "anthropic"] {
        for url in ["http://127.0.0.1:8080/v1", "http://localhost:8080/v1"] {
            assert!(!is_local_route(provider, url), "{provider} on {url}");
        }
    }
    assert!(!is_local_route("openai", "https://api.openai.com/v1"));
}

#[test]
fn gate_queue_ahead_is_none_for_cloud_routes() {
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
    ];
    for (provider, url, model) in cases {
        assert_eq!(
            gate_queue_ahead(provider, url, model),
            None,
            "{provider} on {url}"
        );
    }
}

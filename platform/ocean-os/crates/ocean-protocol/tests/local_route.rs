//! The public route checks that decide whether a turn shows "waiting for local
//! model": `is_local_route` and `gate_queue_ahead`.
//!
//! These tests read no environment variables and touch no gate directory:
//! every `gate_queue_ahead` case here is a route without a line on this
//! machine, which returns before the gate directory is consulted.

use ocean_protocol::providers::openai::{gate_queue_ahead, is_local_route};
use ocean_providers::{is_local_selection, ModelSelection, ProviderId};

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

/// The wire layer waits for a server on the operator's own network and reads
/// the calls it prints; the fallback rules never send its chat to a hosted
/// model. Both must mean the same servers.
#[test]
fn a_compatible_server_is_local_on_the_operators_own_network() {
    for (url, local) in [
        ("http://127.0.0.1:1234/v1", true),
        ("http://127.1/v1", true),
        ("http://2130706433/v1", true),
        ("http://0x7f.0.0.1:11434/v1", true),
        ("http://0.0.0.0:8000/v1", true),
        ("http://[::1]:1234/v1", true),
        ("http://[::ffff:192.168.1.20]:8000/v1", true),
        ("http://[fd00::20]:8000/v1", true),
        ("http://[fe80::1]:8000/v1", true),
        ("http://LocalHost:1234/v1", true),
        ("http://localhost./v1", true),
        ("http://10.0.0.5:8000/v1", true),
        ("http://172.31.0.5:8000/v1", true),
        ("http://192.168.1.20:8000/v1", true),
        ("http://169.254.10.1/v1", true),
        ("http://100.64.0.7:8000/v1", true),
        ("http://100.127.255.254:8000/v1", true),
        ("http://studio:8000/v1", true),
        ("http://studio.local/v1", true),
        ("http://gpu.lan/v1", true),
        ("https://gpu.example.ts.net/v1", true),
        ("https://api.example.com/v1", false),
        ("http://203.0.113.7:8000/v1", false),
        ("http://100.63.0.1/v1", false),
        ("http://100.128.0.1/v1", false),
        ("http://172.32.0.1/v1", false),
        ("http://[2001:db8::1]/v1", false),
        ("http://[::ffff:203.0.113.7]/v1", false),
        ("http://127.0.0.1.nip.io/v1", false),
        ("https://local.example.com/v1", false),
        ("not a url", false),
        ("", false),
    ] {
        assert_eq!(is_local_route("openai-compatible", url), local, "{url}");
        let selection = ModelSelection {
            provider: ProviderId::OpenAiCompatible,
            model: "m".into(),
            base_url: url.into(),
            context_window: 1,
            max_output_tokens: 1,
        };
        assert_eq!(is_local_selection(&selection), local, "{url}");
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

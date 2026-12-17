# ocean-daemon cors.rs origin_of / is_loopback_origin unit tests (#1323)

- worktree: factory/1323-ocean-daemon-cors-rs-unit-test-o-1761de
- date: 2026-12-16
- time: 23:18 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1323-1761de)
- type: tests
- area: platform/ocean-os/crates/ocean-daemon/src/cors.rs

Added direct unit tests for the pure CORS helpers origin_of (whitespace trim,
scheme/host lowercasing, path/query/fragment dropping, userinfo removal so
`http://localhost@evil.example/` normalizes to `http://evil.example`, and a
value with no "://" just trimmed and lowercased) and is_loopback_origin (exact
http(s) localhost / 127.0.0.1 / [::1] hosts with any or no port; rejects
non-http schemes, lookalike suffixes, 127.0.0.2, `[::1]evil` and empty input).
No production code changed.

Validation: `cargo test -p ocean-daemon cors::`.

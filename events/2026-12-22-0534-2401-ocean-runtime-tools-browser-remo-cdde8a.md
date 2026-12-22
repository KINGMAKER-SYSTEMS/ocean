# Test is_address directly in browser remote pool redaction

- worktree: factory/2401-ocean-runtime-tools-browser-remo-cdde8a
- date: 2026-12-22
- time: 05:34 UTC
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: test
- area: ocean-os ocean-runtime browser pool remote (#2401)
- validation: `cargo test --locked -p ocean-runtime --lib is_address`; `cargo fmt --check -p ocean-runtime`.

`tools/browser/remote.rs` gated private-address redaction behind indirect `pool_message` coverage only. Added a direct unit test for `is_address` covering bare IPv4, host:port, bracketed IPv6 with port, named host without port, a 3-part dotted number, a non-numeric port, a plain word and the empty string. Test-only change; no behavior disagrees with the code as written.

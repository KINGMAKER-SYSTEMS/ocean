# Ocean daemon call helper tests (#1299)

- worktree: factory/1299-ocean-daemon-calls-rs-unit-test-d5f157
- date: 2026-12-16
- time: 20:40 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: tests
- area: platform/ocean-os/crates/ocean-daemon/src/calls.rs

Added direct tests for all three webhook actions and for token admission with
an unregistered non-call room and a missing, open, and closed call room.
No production code changed.

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon calls::tests::`
passed all five tests. The calls.rs rustfmt check passed. Strict Clippy was
blocked by four diagnostics in the unchanged ocean-providers dependency.

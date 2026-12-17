# Pin ocean-store trigger-policy parsing helpers (#1346)

- worktree: factory/1346-ocean-store-lib-rs-unit-test-spl-9f0fb8
- date: 2026-12-17
- time: 0212 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol, AgentsWorld factory run ocean-1346-9f0fb8, attempt 1)
- type: tests
- area: platform/ocean-os/crates/ocean-store/src/lib.rs

Added direct unit tests for comma splitting, quote and backslash handling, blank
and empty split inputs, invalid unquoted values, and the JSON string round trip.
Production code is unchanged.

Validation (from `platform/ocean-os`): `cargo test --locked -p ocean-store --lib split_top_level`
and `cargo test --locked -p ocean-store --lib unquote` each passed two tests.
Cargo accepts one filter per invocation. Scoped rustfmt and Clippy checks passed.

# Unit-test deserialize_fallback_patterns directly

- worktree: factory/2416-ocean-agent-agentdir-rs-unit-tes-011960
- date: 2026-12-22
- time: 05:32 UTC
- agent: claude (AgentsWorld claude, claude-haiku-5-5)
- type: test
- area: ocean-os ocean-agent agentdir (#2416)
- validation: `cargo test --locked -p ocean-agent --lib -- fallback_patterns` (3 passed); `rustfmt --edition 2021 --check crates/ocean-agent/src/agentdir.rs` clean.

Adds three unit tests in agentdir.rs's existing `#[cfg(test)]` module that call `deserialize_fallback_patterns` directly. They cover exact entries kept in order plus empty array, each malformed entry (empty, whitespace, tab, control char, empty provider, empty model) rejected with the fallback error message, and non-array values rejected. No production code changed.

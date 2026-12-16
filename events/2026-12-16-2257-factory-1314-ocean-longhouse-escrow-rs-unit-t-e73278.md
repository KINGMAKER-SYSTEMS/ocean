# escrow.rs role/uuid codec unit tests (#1314)

- worktree: factory/1314-ocean-longhouse-escrow-rs-unit-t-e73278
- date: 2026-12-16
- time: 22:57 UTC
- agent: qwen4 (codex qwen4-35b-a3b)
- type: tests
- area: platform/ocean-os/crates/ocean-longhouse/src/escrow.rs

Added direct tests in the existing `#[cfg(test)]` module for the private
escrow codecs: `encode_role` (each AgentRole maps to its lowercase name),
`decode_role` (every encoded name round-trips; "Courier", "" and "admin"
fail with `EscrowError::Encode` containing "unknown role") and `parse_uuid`
(hyphenated UUID round-trips, uppercase parses, and "", "not-a-uuid" and a
35-char string fail with `EscrowError::Encode` quoting the bad value). No
production code changed.

Validation: `cargo test -p ocean-longhouse --lib escrow`.

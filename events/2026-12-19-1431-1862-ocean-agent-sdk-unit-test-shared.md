# Shared session authority host method tests (#1862)

- worktree: factory/1862-ocean-agent-sdk-unit-test-shared-15a36a
- date: 2026-12-19
- time: 14:31 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-agent-sdk

Added a `#[cfg(test)]` module to `shared_session.rs` covering `Authority::grant_of` (admitted participant's grant, `None` for an unadmitted id) and `Authority::set_live_turn` (a turn-bound steer frame's `evaluate` answer moves refused → accepted → refused as the live turn is set then cleared).

Validation: `cargo test -p ocean-agent-sdk shared_session::` passed (2 new tests). Targeted rustfmt and Clippy checks on the crate passed.

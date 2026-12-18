# Unit-test small-pool pure helpers in hooks, core, heartbeat, sdk, and store (#1585)

- worktree: factory/1585-unit-test-small-pool-pure-helper-810ad5
- date: 2026-12-18
- time: 02:01 EST
- agent: ocean-antigravity-claude (factory run ocean-1585-810ad5, attempt 1)
- type: test
- area: platform/ocean-os/crates/{ocean-hooks,ocean-core,ocean-heartbeat,ocean-agent-sdk,ocean-store}
- validation: from platform/ocean-os, `cargo test -p ocean-hooks --lib`,
  `cargo test -p ocean-core --lib`, `cargo test -p ocean-heartbeat --bin ocean-heartbeat`,
  `cargo test -p ocean-agent-sdk --lib`, `cargo test -p ocean-store --lib`, and
  `rustfmt --check --edition 2021` on every modified file.

Continues the #1553 pure-helper sweep (part of #1559). Adds direct unit tests for
`default_hook_timeout_secs`, `default_true`, `default_prompt_stop_reason`,
`is_zero_u64`, `mint_decision_token`, `default_client_type`, `routine_state`,
`deserialize_uuid_v4`, `metadata_matches_kind`, `check_origin`,
`photo_attached_result`, `phone_unavailable_error`, `decode_agent_run`,
`attachment_marker`, and `grant_from_row`. Test-only; no production code changed.

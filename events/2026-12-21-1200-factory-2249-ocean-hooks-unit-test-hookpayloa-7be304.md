# Unit-test HookPayload::new and its JSON shape

- worktree: factory/2249-ocean-hooks-unit-test-hookpayloa-7be304
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-hooks tests (#2249)
- validation: `cargo test --locked -p ocean-hooks --test hook_payload`; `cargo fmt -p ocean-hooks --check`.

Adds tests/hook_payload.rs pinning HookPayload::new field copying for every HookEvent and the skip_serializing_if behavior of `metadata`, plus JSON round-trip. No src changes.

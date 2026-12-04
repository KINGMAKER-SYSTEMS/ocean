worktree: factory/588-validate-device-action-registrie-a20118
date: 2026-12-04
time: 00:06
agent: ocean-codex
type: repair
area: ocean-daemon device registry and Room grant validation

## Change

Repair registry compilation: propagate bounded-pattern errors, use compatible
length and enum comparisons, borrow enum declarations during validation, and
expose the loader/lookup and their result types to the daemon's Room authority.
Repair test string types and the valid fixture's TOML table, explicit pattern,
write bounds and expected file-order grants. Add a cross-module regression test
requiring both an exact registered action and a matching package request;
missing registries and ambient payments/account/publishing grants stay denied.
Execution remains dormant and the existing Room grant mechanism is unchanged.

## Validation

All commands run from `platform/ocean-os/` unless noted:

- `cargo build --locked -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp` — passed.
- `cargo test --locked -p ocean-daemon device_actions::registry::tests -- --nocapture` — 10 passed.
- `cargo test --locked -p ocean-daemon device_grants_require_registry_and_exact_package_request -- --nocapture` — 1 passed.
- `rustfmt --check --edition 2021 crates/ocean-daemon/src/device_actions/registry.rs crates/ocean-daemon/src/room_agent_authority.rs` — passed.
- `git diff --check` from repository root — passed.

Root CI has no formatter/lint lane; no workflows or dependencies changed.
Build/test output retains existing unused-code and manifest warnings.

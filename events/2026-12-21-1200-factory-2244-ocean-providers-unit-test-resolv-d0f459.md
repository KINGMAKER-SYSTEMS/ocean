# Unit-test credential resolvers in ocean-providers

- worktree: factory/2244-ocean-providers-unit-test-resolv-d0f459
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-providers tests (#2244)
- validation: `cargo test --locked -p ocean-providers --test resolve_credential_env` (from platform/ocean-os).

Adds tests/resolve_credential_env.rs covering resolve_credential_for_env, resolve_credential_from_env and resolve_xai_api_key. No production code changes.

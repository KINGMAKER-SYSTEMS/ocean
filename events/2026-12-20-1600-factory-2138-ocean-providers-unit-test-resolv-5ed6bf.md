# Unit-test resolve_provider_config_from_env

- worktree: factory/2138-ocean-providers-unit-test-resolv-5ed6bf
- date: 2026-12-20
- time: 16:00 EST
- agent: ocean-claude
- type: test
- area: ocean-providers (#2138)
- validation: `rustfmt --check` and `cargo test --locked -p ocean-providers --test resolve_from_env` (see summary).

New integration test `tests/resolve_from_env.rs` (own process, tempdir HOME/XDG/OCEAN_AUTH_FILE, fake `test-key`) calls `resolve_provider_config_from_env` for an env key, an auth-file key, and an unknown model (Err), and compares each with `resolve_provider_config(&ProviderEnv::from_process())`.

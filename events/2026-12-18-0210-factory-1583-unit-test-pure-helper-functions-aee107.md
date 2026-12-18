# Unit-test pure helper functions in ocean-providers (#1583)

- worktree: factory/1583-unit-test-pure-helper-functions-aee107
- date: 2026-12-18
- time: 02:10 EST
- agent: ocean-antigravity-claude (factory run ocean-1583-aee107, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-providers
- validation: `cargo test -p ocean-providers --lib` (filtered to the new tests) and
  `rustfmt --check --edition 2021` on `src/lib.rs` and `src/native_cli.rs`, from
  platform/ocean-os (see run summary for result).

Continues the #1553 pure-helper coverage sweep. Test-only; no production code
changes. `src/lib.rs` gains direct tests for `is_local_model_name`, `mesh_peers`,
`resolves_to`, `openai_env_key_belongs_to_compatible_endpoint`, `account_block`,
`provider_uses_oauth_blocks` and `resolve_codex_account_id`, using constructed
`ProviderEnv` values (temp auth files for the Codex account id, no process env
mutation). `src/native_cli.rs` gains a `command_name` test covering every
`ProviderId` variant.

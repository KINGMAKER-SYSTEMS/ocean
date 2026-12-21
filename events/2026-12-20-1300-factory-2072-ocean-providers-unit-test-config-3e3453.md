# Test configured_local_context_window branches

- worktree: factory/2072-ocean-providers-unit-test-config-3e3453
- date: 2026-12-20
- time: 13:00 EST
- agent: ocean-claude
- type: test
- area: ocean-providers (#2072)
- validation: `rustfmt --check` on the new file and `cargo test -p ocean-providers --test local_context_window`.

New tests/local_context_window.rs calls configured_local_context_window directly: local match, all local providers, hosted provider, missing var, invalid JSON, missing key, non-integer values, > u32::MAX, and window at or below max_output_tokens.

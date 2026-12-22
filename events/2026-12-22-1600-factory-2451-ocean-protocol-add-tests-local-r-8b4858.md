# Add direct tests for is_local_route and gate_queue_ahead

- worktree: factory/2451-ocean-protocol-add-tests-local-r-8b4858
- date: 2026-12-22
- time: 16:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-protocol local route (#2451)
- validation: `cargo test --locked -p ocean-protocol --test local_route` (4 passed); `cargo fmt -p ocean-protocol`.

New `tests/local_route.rs` calls the public `is_local_route` and `gate_queue_ahead` in `providers/openai.rs` for local and cloud routes. It sets no env vars and does not touch the gate directory. `openai.rs` is unchanged.

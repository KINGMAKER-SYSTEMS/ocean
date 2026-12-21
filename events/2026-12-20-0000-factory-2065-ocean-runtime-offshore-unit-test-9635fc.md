# Test offshore tool suite order and with_cwd

- worktree: factory/2065-ocean-runtime-offshore-unit-test-9635fc
- date: 2026-12-20
- time: 00:00 EST
- agent: ocean-claude
- type: test
- area: ocean-runtime (#2065)
- validation: `cargo test -p ocean-runtime --test offshore_tool_suite`

New `tests/offshore_tool_suite.rs` pins the offshore suite size, lifecycle order, unique names, and `OffshoreToolCtx::with_cwd` binding.

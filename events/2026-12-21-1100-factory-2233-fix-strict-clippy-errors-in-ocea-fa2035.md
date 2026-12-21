# Fix strict clippy errors in ocean-runtime integration test files

- worktree: factory/2233-fix-strict-clippy-errors-in-ocea-fa2035
- date: 2026-12-21
- time: 11:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: platform/ocean-os/crates/ocean-runtime tests (#2233, part of #2205)
- validation: `cargo clippy --locked -p ocean-runtime --test hashline_wiring --test cwd_binding --test m2b_command_minimization -- -D warnings`; the same three test targets via `cargo test --locked`.

Replaces `set_readonly(false)` with `set_mode(0o644)` in hashline_wiring, drops needless `&ctx` in cwd_binding, and adds a `Case` type alias in m2b_command_minimization.

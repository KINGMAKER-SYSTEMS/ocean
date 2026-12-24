# No turn goes untold when Ocean restarts or its settings break

- worktree: feat/hooks-that-tell-you
- date: 2026-12-24
- time: 19:07 UTC
- agent: claude (opus 5.6)
- type: review
- area: ocean-os ocean-agent ocean-hooks ocean-daemon ocean-tui docs
- validation: `cargo test --locked -p ocean-hooks -p ocean-agent -p ocean-cli -p ocean-tui -p ocean-daemon`; `cargo clippy --locked --all-targets` for the same crates (no warning in a changed line; 17 older ones remain); `cargo xtask docs-check` (Linux). Each new test fails without its fix

Corrections after a review of the hooks work. A daemon that is told to stop now lets the hooks of its last turns finish, for at most five seconds, so a turn that ends during a restart is told. While `ocean.toml` is not TOML, the hooks last read from it stay in effect, not those of the start, so a hook that was taken out does not come back. A new mistake in a hook is logged when the next turn ends or waits. A `Stop` hook keeps a `timeout_secs` above 600; the other events refuse one and say so. The time of a turn that a crash cut off no longer includes the downtime, and a room turn that somebody stops is told as `cancelled`. The terminal uses the shared rule for the config folder in place of its own copy.

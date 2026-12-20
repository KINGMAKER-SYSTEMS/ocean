worktree: factory/1971-ocean-plugin-subprocess-rs-unit-8b92b8
date: 2026-12-19
time: 20:00 UTC
agent: ocean-claude
type: test
area: ocean-plugin

#1971 adds unit tests for `LaunchOptions::new`, `with_env`, `env`, and `current_dir` in `subprocess.rs`, including proof that `with_env` replaces earlier entries.

Validation: `cargo test -p ocean-plugin subprocess::` (see run result).

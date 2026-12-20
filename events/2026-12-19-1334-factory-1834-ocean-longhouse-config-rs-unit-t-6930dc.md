worktree: factory/1834-ocean-longhouse-config-rs-unit-t-6930dc
date: 2026-12-19
time: 13:34 UTC
agent: codex-rt (codex)
type: test
area: ocean-longhouse config

Added direct tests for default and per-mode enablement, millisecond timeouts, and exact optional URL handling for #1834. The tests use no process environment variables.

Validation: `cargo test -p ocean-longhouse config::` passed all four tests from platform/ocean-os. The config.rs rustfmt check passed.

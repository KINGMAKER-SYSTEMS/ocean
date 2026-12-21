worktree: factory/1937-ocean-providers-refusals-rs-unit-e86019
date: 2026-12-19
time: 18:49 UTC
agent: codex
type: test
area: ocean-providers

#1937 adds direct `RefusalProjection::for_env` coverage for explicit config
directories, precedence over HOME, and missing refusal stores.

Validation: `cargo fmt --all -- --check`, `cargo test -p ocean-providers
refusals::` (16 passed), and `cargo clippy -p ocean-providers --lib -- -D
warnings` passed.

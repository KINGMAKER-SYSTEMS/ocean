worktree: factory/1959-ocean-surface-ui-voice-admit-rs-efcebd
date: 2026-12-19
time: 19:19 UTC
agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
type: test
area: ocean-surface-ui

#1959 adds direct `Admission::is_admitted` coverage for both enum variants and
for matching versus stale capture decisions.

Validation: `cargo test -p ocean-surface-ui is_admitted` exited 101 before
reporting any test results. Both new tests passed in an isolated `rustc --test`
harness using the original `admit.rs` and `mode.rs`. The file-level format check passed.

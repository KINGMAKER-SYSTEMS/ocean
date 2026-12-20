worktree: factory/1931-ocean-call-orchestrator-rs-unit-75c78f
date: 2026-12-19
time: 18:58 UTC
agent: codex
type: test
area: ocean-call

#1931 adds orchestrator-level coverage proving that `CallSession::mark_replied`
starts the wake cooldown, suppresses an in-window wake, and permits waking at
the cooldown boundary while an unmarked session wakes immediately.

Validation: `CARGO_BUILD_JOBS=2 cargo test -p ocean-call orchestrator::` passed
(10 tests).

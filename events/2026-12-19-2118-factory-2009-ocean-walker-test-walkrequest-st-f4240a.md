# Test WalkRequest heartbeat streaming entry points (#2009)

worktree: factory/2009-ocean-walker-test-walkrequest-st-f4240a
date: 2026-12-19
time: 21:18 UTC
agent: qwen4 (codex)
type: tests
area: ocean-walker

Added `crates/ocean-walker/tests/stream_heartbeat.rs` with a recording
`EntryVisitor` over a tempdir tree. It asserts `stream_with_heartbeat` visits
the same entries as `stream` and calls the heartbeat at least once, a failing
heartbeat surfaces `WalkError::Interrupted`, and
`stream_with_predicate_and_heartbeat` omits a predicate-rejected file name.
Test-only; no src/ or existing test changes.

Validation: `cargo test --locked -p ocean-walker --test stream_heartbeat`
passed all 3 tests; `cargo clippy --locked -p ocean-walker --test
stream_heartbeat -- -D warnings` and `rustfmt --check` on the new file passed.

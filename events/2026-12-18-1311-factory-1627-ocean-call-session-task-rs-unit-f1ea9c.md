# Unit-test summary_prompt in ocean-call session_task.rs (#1627)

- worktree: factory/1627-ocean-call-session-task-rs-unit-f1ea9c
- date: 2026-12-18
- time: 13:11 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1627-f1ea9c, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-call
- validation: `cargo test -p ocean-call --lib session_task` (44 passed, 0 failed) from
  platform/ocean-os; `cargo fmt -p ocean-call --check` and `cargo clippy -p ocean-call --lib` clean.

Added three direct unit tests (test-only, no production code edits) for
`summary_prompt` in `src/session_task.rs`'s test module, pinning the summary-turn
prompt shape: the output leads with `SUMMARY_INSTRUCTION` followed by
`"\n\nTranscript:\n"` and the transcript verbatim; surrounding whitespace and
newlines around the transcript are trimmed; and a whitespace-only/empty
transcript still yields the instruction and header with nothing after it.

date: 2026-12-19
time: 21:02 UTC
worktree: factory/1984-ocean-surface-ui-observatory-dom-a77eeb
agent: qwen4 (codex qwen4-35b-a3b)
type: test
area: ocean-surface-ui

Added unit tests for ExecutionState::label and ExecutionState::is_active in observatory/domain.rs (#1984): label returns the first non-blank label and falls back to the 10-char short id when labels are empty or the first label is blank/whitespace; is_active is true only for Admitted and Running, false for Finished, Error, Canceled and TimedOut.

validation: `cargo test --locked -p ocean-surface-ui observatory::domain::` run (12 passed, 0 failed, including both new tests); rustfmt check on the file.

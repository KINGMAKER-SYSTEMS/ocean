time: 2026-12-14 22:57 UTC
agent: codex-rt (codex)
worktree: factory/1070-unit-test-hashline-stale-edit-re-c2c024
type: test
area: Ocean OS hashline stale-edit recovery

Added nine direct unit tests for exact-match ambiguity, anchor shifts and
lower bounds, line mapping across edits, and replay offset refusal.

Validation: cargo test -p ocean-hashline recovery:: (9 passed),
file-scoped rustfmt, and cargo clippy --offline -p ocean-hashline --lib -- --test.

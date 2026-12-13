date: 2026-12-13
time: 15:02 EST
agent: codex (codex)
worktree: factory/962-unit-test-ocean-memory-fact-vali-3ec549
type: test
area: Ocean memory fact lifecycle validation

Add focused coverage for empty and NUL fact rejection, character-counted
multi-byte length boundaries, stored-text trimming, and credential-error
redaction.

Validation: `cargo test -p ocean-memory --locked` passed all 37 tests;
`cargo clippy -p ocean-memory --all-targets --locked -- -D warnings` passed.

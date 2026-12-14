time: 2026-12-14 02:51 UTC
agent: codex-rt
worktree: factory/1005-models-shows-whether-each-local-7a3895
type: feature
area: Ocean OS TUI model picker

Show the daemon's local serving state, cold model size, and compact context
capacity in /models. Rank Local entries by load state and label, with contexts
under 32K at the end. The picker accepts older payloads without local metadata.

Validation: `cargo fmt --all -- --check` passed. With
`GIT_CEILING_DIRECTORIES="$TMPDIR"`, `cargo test --locked -p ocean-tui -j 4`
passed (602 passed, 4 ignored), including all models_picker tests.
`cargo clippy --locked -p ocean-tui --all-targets -j 4 -- -A clippy::unused_io_amount`
passed with existing warnings. The allowance is for a pre-existing unchecked
read in the daemon boot test.

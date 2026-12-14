time: 2026-12-14 22:51 UTC
agent: codex-rt (codex)
worktree: factory/1013-follow-up-for-pr-844-fix-existin-d7ad23
type: fix
area: Ocean OS hashline documentation

Rewrote the snapshot recency note as a Rustdoc paragraph to fix the
documentation indentation lint reported in issue #1013.

Validation: `cargo fmt --check -p ocean-hashline`,
`cargo clippy --locked -p ocean-hashline --lib -- -D warnings`,
and `cargo test --locked -p ocean-hashline --lib snapshot::tests` (6 passed).

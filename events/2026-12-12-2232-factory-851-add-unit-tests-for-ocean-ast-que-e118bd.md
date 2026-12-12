# Structural query unit tests (#851)

- worktree: factory/851-add-unit-tests-for-ocean-ast-que-e118bd
- date: 2026-12-12
- time: 22:32 UTC
- agent: codex-rt (codex)
- type: test
- area: Ocean OS / ocean-ast structural selection and syntax validation

Added 11 Rust and Python fixtures for query diagnostics, predicate filtering,
range deduplication and source order, the target limit, cancellation, and
syntax validation.

Validation from `platform/ocean-os`:

- `cargo test -p ocean-ast query::` — 11 passed.
- `cargo test --locked -p ocean-runtime --lib tools::ast_edit::tests` — 4 passed.
- `cargo fmt -p ocean-ast -- --check` — passed.
- `cargo clippy --locked -p ocean-ast --tests -- -D warnings` — passed.

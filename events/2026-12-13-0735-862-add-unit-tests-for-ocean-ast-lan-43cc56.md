# Lang unit tests for ocean-ast (#862)

- worktree: factory/862-add-unit-tests-for-ocean-ast-lan-43cc56
- date: 2026-12-13
- time: 07:35 UTC
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: test
- area: Ocean OS / ocean-ast language tables

Added a `#[cfg(test)]` module to `ocean-ast/src/lang.rs` pinning `Lang`
behavior with three unit tests: extension-to-language mapping for every
bundled extension plus uppercase and dotted inputs and unknown extensions,
distinct canonical names for all nine variants, and per-language pinned
elidable/comment/groupable node kinds including false checks on unrelated
kinds. Production code is unchanged.

Validation from `platform/ocean-os` on rt-server-2 (Linux):

- `cargo test --locked -p ocean-ast lang::tests` — 3 passed (0 failed).
- `cargo test --locked -p ocean-ast` — 41 passed (0 failed).
- `cargo fmt -p ocean-ast -- --check` — passed.
- `cargo clippy --locked -p ocean-ast --lib --tests --no-deps` — passed.

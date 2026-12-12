# Address independent glob contract review (#358)

- date: 2026-12-12
- time: 21:20 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/358-define-glob-output-spelling-for-57fdba
- type: review repair
- area: platform/ocean-os/crates/ocean-runtime glob contract and fixtures

Independent read-only source review of `31c87f4d` identified a missing leading-dot
exception in the contract and non-native test expectations, plus fixture gaps.
Clarification to the 21:14 event: interior literal-prefix dots are preserved,
but leading `./` is omitted in unbound relative wildcard results, as before.
The owning devlog, tool description and index now state that exception.

Build expected strings by pushing components with native separators, retaining
lexical dots and final string comparisons. Add the unbound `./*/./*.rs` case,
a deeper recursive match, a matching-shaped wrong-parent decoy and `TempDir`
cleanup for both new fixtures. No traversal logic or dependencies changed.
The first review found no introduced parent, symlink or cancellation runtime
regression; source review is not maintainer approval.

Validation from `platform/ocean-os`:
- `cargo fmt -p ocean-runtime -- --check`: PASS.
- `cargo test --locked -p ocean-runtime --lib tools::glob_tool::tests`: PASS,
  6 tests.

Final focused checks and independent read-only re-review target the committed
head containing this correction. The earlier dependency-inclusive Clippy blocker
remains outside this issue; the selected-crate `--no-deps` check passed.

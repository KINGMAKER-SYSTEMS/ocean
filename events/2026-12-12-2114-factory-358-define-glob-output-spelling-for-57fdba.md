# Define glob output spelling after wildcards (#358)

- date: 2026-12-12
- time: 21:14 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/358-define-glob-output-spelling-for-57fdba
- type: contract, regression tests
- area: platform/ocean-os/crates/ocean-runtime glob tool

## Decision and scope

Keep the #356 spelling behavior as the intended lexical contract: interior dot
components after the first wildcard are omitted from returned paths. With
`src/lib.rs` present, `*/./*.rs` returns `<cwd>/src/lib.rs` when bound, rather
than legacy `<cwd>/src/./lib.rs`. Exact legacy after-wildcard spelling is not
required. Literal-prefix dots remain preserved; full legacy glob compatibility
is not claimed. Document this in the tool description, owning devlog and crate
index. The traversal algorithm, parent-component and symlink lookup, cooperative
cancellation, quotas and dependencies are unchanged.

Add exact-string regressions for bound, absolute and process-cwd-relative calls,
multiple dots, repeated separators, recursive wildcards, literal-prefix dots,
parent prefixes and Unix symlink traversal. Process cwd changes remain isolated
in the existing child-process fixture.

## Validation

Run from `platform/ocean-os` with factory-owned scratch/cache/target paths:

- `cargo test --locked -p ocean-runtime --lib tools::glob_tool::tests`: PASS,
  6 tests, including existing budget and cancellation assertions.
- `cargo fmt -p ocean-runtime -- --check`: PASS.
- `cargo xtask docs-check`: PASS (32 packages, 182 active Markdown files,
  260 local links).
- `cargo clippy --locked -p ocean-runtime --lib --no-deps -- -D warnings`: PASS.
- Dependency-inclusive `cargo clippy --locked -p ocean-runtime --lib -- -D warnings`
  is blocked by existing `clippy::doc_lazy_continuation` errors in unchanged
  `ocean-hashline/src/snapshot.rs:9-10`; no unrelated lint repair included.

Independent read-only review and final focused checks will target the committed
head containing this entry. No push, PR, merge, deployment or maintainer approval
is claimed.

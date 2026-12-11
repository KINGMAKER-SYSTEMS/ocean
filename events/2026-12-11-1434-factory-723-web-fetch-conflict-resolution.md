# Issue #723 / PR #730 — web-fetch conflict resolution

- date: 2026-12-11
- time: 14:34 UTC
- worktree: factory/723-factor-bounded-web-transport-and-920147
- agent: codex (codex) on studio
- type: conflict resolution
- area: ocean-runtime web transport

Resolved the web-fetch transport conflict using the PR's shared bounded fetch,
public destination resolver and five-hop public redirect limit. Preserved main's
public Referer suppression and adapted its cross-origin Referer regression to
the shared client builder. Legacy transport and exact-body artifact recovery
remain covered by the existing targeted tests. Updated the owning runtime devlog.

Validation from `platform/ocean-os/`, using the factory scratch directories,
`CARGO_BUILD_JOBS=2` and `ulimit -n 4096`:

- `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests`: 17 passed.
- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring web_fetch_ -- --test-threads=1`: 2 passed.
- `rustfmt --edition 2021 --check crates/ocean-runtime/src/tools/web_fetch.rs`: passed.
- `cargo clippy --locked -p ocean-runtime --lib --no-deps -- -D warnings`: passed.
- `cargo clippy --locked -p ocean-runtime --lib -- -D warnings`: blocked by
  `clippy::doc_lazy_continuation` in unchanged
  `crates/ocean-hashline/src/snapshot.rs:9-10`.
- `git diff --check`: passed; tracked working-copy scan found no conflict markers.

The initial test build hit the process open-file limit; the constrained rerun
above passed. No full test suite, Git index changes, commits or external writes
were performed.

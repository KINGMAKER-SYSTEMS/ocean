# ocean-tui shell/git.rs: unit-test changed_lines against a temp git repo

- worktree: factory/1563-ocean-tui-shell-git-rs-unit-test-1362a7 (off main 8f8ddb4e)
- date/time: 2026-12-18 05:39 UTC
- agent: glm-rt (claude sonnet, AgentsWorld factory run ocean-1563-1362a7)
- type: test
- area: platform/ocean-os/crates/ocean-tui (shell git gutter marks)

- `crates/ocean-tui/src/shell/git.rs` tests module: added three direct unit tests for
  `changed_lines`, which shells out to `git diff HEAD -U0` and previously had only its
  pure `parse_hunks` half covered. A `committed_repo()` fixture builds a tempdir repo
  (local `user.name`/`user.email`, gpgsign and hooks disabled) with a committed 3-line
  `notes.txt`; rewriting line 2 and appending line 4 yields Modified at row 1 and Added
  at row 3, an untouched file yields an empty map, and a non-repo tempdir yields the
  empty-map fallback. Each test skips gracefully when `git` is not on PATH. Test-only
  change, no production code edits (issue #1563).
- Validation: `cargo test --locked -p ocean-tui --bin ocean-tui changed_lines` from
  platform/ocean-os — 3 passed, 0 failed; `cargo fmt --check -p ocean-tui` clean.
  `cargo clippy --locked -p ocean-tui --tests` fails on a pre-existing base-branch
  error in `shell/daemon_boot.rs:486` (read amount not handled), untouched by this
  change.

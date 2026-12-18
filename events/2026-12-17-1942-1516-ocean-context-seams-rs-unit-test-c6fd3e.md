# Unit-test the repo-relative path guard (#1516)

- worktree: factory/1516-ocean-context-seams-rs-unit-test-c6fd3e (off main 57e4cf7f)
- date/time: 2026-12-17 19:42 UTC
- agent: ocean-ec
- type: test
- area: platform/ocean-os/crates/ocean-context

Added direct coverage for all seven requested path cases in `seams.rs`, without changing the guard.
From `platform/ocean-os`, `cargo test --locked -p ocean-context is_repo_relative` passed (1 test). File-scoped rustfmt and `cargo clippy --locked -p ocean-context --tests` also passed.

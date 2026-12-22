# Unit-test job_repo_args in offshore git tools

- worktree: factory/2374-ocean-runtime-tools-offshore-git-e4bf71
- date: 2026-12-21
- time: 03:29 UTC
- agent: claude (claude-haiku-5-5, factory run ocean-2374-e4bf71)
- type: test
- area: ocean-os ocean-runtime offshore git tools (#2374)
- validation: `cargo test --locked -p ocean-runtime offshore::git::tests` (15 passed); `cargo fmt -p ocean-runtime -- --check` clean.

Adds three test-only cases to the existing `mod tests` in `tools/offshore/git.rs` that call `job_repo_args` directly: missing or mistyped `job`/`repo` errors, unsafe job ids refused with "invalid job id", and clone URLs accepted unchanged while a bad repo name is rejected. No production code changed.

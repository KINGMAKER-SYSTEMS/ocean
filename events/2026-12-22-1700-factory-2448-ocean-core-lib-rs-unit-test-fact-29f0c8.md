# Unit-test factory_owner_repo() and path_under_factory_worktrees() directly

- worktree: factory/2448-ocean-core-lib-rs-unit-test-fact-29f0c8
- date: 2026-12-22
- time: 17:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-core lib.rs (#2448)
- validation: `cargo test -p ocean-core factory_`; `cargo fmt -p ocean-core --check`.

Added tests in `ocean-core/src/lib.rs` calling both path parsers directly: owner/repo extraction, too few components, `factory` without `worktrees`, no `factory`, relative paths, trailing slash and nested matches. No production code changes.

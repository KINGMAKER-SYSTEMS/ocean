# Unit-test names_candidate and name_without_aliases (#1412)

- worktree: factory/1412-ocean-longhouse-prepare-rs-unit-732419
- date: 2026-12-17
- time: 11:35 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-longhouse
- validation: `cargo test --locked -p ocean-longhouse names_candidate`

Added test-only coverage in `prepare.rs` for `name_without_aliases` (alias
removal, nested and unbalanced parens) and `names_candidate` (strict majority,
exactly-half false, case-insensitivity, stop-word-only and 1-char-only names).
No production lines changed.

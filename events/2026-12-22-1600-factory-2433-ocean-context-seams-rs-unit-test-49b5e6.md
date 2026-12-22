# Unit-test FileExistsResolver::basename_match directly

- worktree: factory/2433-ocean-context-seams-rs-unit-test-49b5e6
- date: 2026-12-22
- time: 16:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-context seams (#2433)
- validation: `cargo test --locked -p ocean-context basename_match`; `cargo fmt -p ocean-context --check`.

Added direct tests of `basename_match` in `seams.rs`: exact top-level line, nested suffix, partial-name non-match, empty listing and trailing-text lines. Test-only.

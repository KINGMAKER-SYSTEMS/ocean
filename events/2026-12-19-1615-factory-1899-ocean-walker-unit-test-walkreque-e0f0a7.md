# Test WalkRequest collectors on a mixed tree

- worktree: factory/1899-ocean-walker-unit-test-walkreque-e0f0a7
- date: 2026-12-19
- time: 16:15 UTC
- agent: codex-rt (codex) on rt-server-2
- type: test
- area: ocean-walker (#1899)
- validation: Both tests passed with `cargo test -p ocean-walker --test collect_kinds`. Targeted rustfmt and Clippy checks passed.

The tests compare sorted relative paths from collect_files() and collect_dirs() against exact lists, including an empty directory.

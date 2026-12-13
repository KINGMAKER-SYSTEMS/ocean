# Work record

- worktree: `factory/864-unit-test-the-tui-file-tree-sele-7d9644`
- date: 2026-12-12
- time: 18:09 UTC
- agent: ocean-luna
- type: test
- area: Ocean TUI file tree
- validation: `cargo test --locked -p ocean-tui shell::tree::tests` (4 passed); `cargo check -p ocean-tui` (passed).

Recorded the focused tree-test command in the owning TUI devlog. The tree
regression tests exercise ordering, selection clamping, directory expansion
and collapse, file activation, and selection preservation across rescan.
Production tree behavior remains unchanged.

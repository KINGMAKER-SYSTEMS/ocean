# Unit-test FileTreeComponent::set_root and rescan (#2026)

worktree: factory/2026-ocean-tui-components-file-tree-r-dbda26
date: 2026-12-19
time: 22:00 UTC
agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
type: test
area: ocean-tui

Added tempdir-rooted tests for set_root (same root keeps tree and scroll; new root replaces tree and resets scroll) and rescan (false when unchanged, true after a new file).

Validation: `cargo test --locked -p ocean-tui file_tree::`.

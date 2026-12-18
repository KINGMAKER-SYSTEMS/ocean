# Unit-test display_worktree in ocean-tui session_rail.rs (#1466)

- worktree: factory/1466-ocean-tui-session-rail-rs-unit-t-3610f1
- date: 2026-12-17
- time: 15:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui display_worktree`, run from
  platform/ocean-os; `rustfmt --check` on the changed file.

Added `display_worktree_returns_last_path_segment` to the existing test
module of `shell/components/session_rail.rs`, covering absolute path, bare
name, `a/b`, trailing slash (empty leaf, current behaviour) and empty input.
No production lines changed.

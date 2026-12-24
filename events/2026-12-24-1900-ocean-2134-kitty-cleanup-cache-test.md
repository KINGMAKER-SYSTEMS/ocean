# Test cleanup_cache in the kitty image shell

- worktree: factory/2134-ocean-tui-shell-kitty-rs-unit-te-3a652f
- date: 2026-12-24
- time: 19:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-tui (shell/kitty.rs)
- validation: `cargo test -p ocean-tui cleanup_cache`

Added `cleanup_cache_removes_snapshots_and_clears_the_memo`. It checks that `cleanup_cache` deletes the read-only snapshot, resets the work counter and clears the memo, and that calling it twice is safe. The test recreates the process-wide cache directory afterwards, because production teardown removes it. No production code changed.

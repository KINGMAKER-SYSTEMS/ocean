# Handle read byte count in daemon_boot test

- worktree: factory/2181-follow-up-for-pr-1927-handle-the-fc9d4f
- date: 2026-12-21
- time: 13:25 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: platform/ocean-os/crates/ocean-tui/src/shell/daemon_boot.rs
- validation: `cargo clippy -p ocean-tui --tests` no longer reports the unused read result at daemon_boot.rs; `cargo test -p ocean-tui daemon_boot` run.

The fake health server in the autostart probe test now checks the byte count returned by `stream.read` instead of discarding it.

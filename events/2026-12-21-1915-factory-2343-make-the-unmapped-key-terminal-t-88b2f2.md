# Make unmapped-key PTY test wait for a quiet shell

- worktree: factory/2343-make-the-unmapped-key-terminal-t-88b2f2
- date: 2026-12-21
- time: 19:15 local
- agent: claude (claude-haiku-5-5), AgentsWorld run ocean-2343-88b2f2
- type: fix
- area: platform/ocean-os/crates/ocean-tui/src/shell/pty.rs (pty_io_tests)
- validation: `cargo test -p ocean-tui --bin ocean-tui pty_io_tests` run 20 times in a row, 20/20 passed (2 tests each).

Brings back the `settle_shell` change from closed PR #2333 (commit 3b5c66a1). The unmapped-key test now waits for 500 ms with no shell output (bounded at 10 s) before pressing F1, instead of one quiet 100 ms poll. The assertion is unchanged. No product code changed.

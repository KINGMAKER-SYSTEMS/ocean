# Fix flaky unmapped-key PTY test that broke Build Ocean on main

- worktree: factory/2331-fix-red-checks-on-main-build-bui-f25313
- date: 2026-12-21
- time: 17:38 UTC
- agent: claude (claude-haiku-5-5), AgentsWorld run ocean-2331-f25313
- type: fix
- area: platform/ocean-os/crates/ocean-tui/src/shell/pty.rs (pty_io_tests)
- validation: `cargo test -p ocean-tui --bin ocean-tui pty_io_tests` (2 passed). rustfmt could not run: the local `rustfmt` wrapper has no toolchain binary.

The `unmapped_key_sends_nothing_and_does_not_panic` test settled the shell with one 100 ms quiet poll before pressing F1. Shell startup output that arrived after that gap was counted as the reaction to F1, which failed the Build Ocean check on main at db6d6d6f. F1 produces no bytes (`key_to_bytes` has no mapping), so the product code is unchanged. The test now waits for 500 ms with no output (`settle_shell`, bounded at 10 s) before the keypress.

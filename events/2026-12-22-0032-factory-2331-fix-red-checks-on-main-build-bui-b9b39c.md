# Fix unmapped-key PTY test race on main

- worktree: factory/2331-fix-red-checks-on-main-build-bui-b9b39c
- date: 2026-12-22
- time: 00:32 UTC
- agent: glimmer-codex
- type: bug fix
- area: platform/ocean-os/crates/ocean-tui shell/pty.rs (#2331)
- validation: `cargo test --locked -p ocean-tui --bin ocean-tui shell::pty::pty_io_tests` and `cargo fmt --check -p ocean-tui` (run from platform/ocean-os)

The `unmapped_key_sends_nothing_and_does_not_panic` drain loop treated the first empty `pump()` as settled, so a shell startup chunk still in flight on a busy CI runner was blamed on the F(1) keypress. Both PTY tests now drain until no output arrives for 500ms, so only output after the keypress counts.

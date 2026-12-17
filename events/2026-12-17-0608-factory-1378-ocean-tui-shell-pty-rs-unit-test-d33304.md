# Unit-test key_to_bytes (#1378)

- worktree: factory/1378-ocean-tui-shell-pty-rs-unit-test-d33304
- date: 2026-12-17
- time: 06:08 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui shell::pty`

Added tests to `shell/pty.rs` covering `key_to_bytes`: plain, multibyte UTF-8,
Ctrl+letter/`[`, Alt+char, Enter/Backspace/Tab/Esc, every named escape-sequence
key, and an unmapped key (F1). No production lines changed.

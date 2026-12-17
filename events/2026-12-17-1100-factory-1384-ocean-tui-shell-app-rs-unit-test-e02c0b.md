# Unit-test applescript_string and permission_mode_label (#1384)

- worktree: factory/1384-ocean-tui-shell-app-rs-unit-test-e02c0b
- date: 2026-12-17
- time: 11:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui applescript_string permission_mode_label`

Added tests to `shell/app.rs` covering `applescript_string` quoting and
escaping (plain path, `"`, `\`, and backslash-before-quote ordering) and
`permission_mode_label` for Manual, Automatic and SkipAll against
`PERMISSION_OPTIONS`. No production lines changed.

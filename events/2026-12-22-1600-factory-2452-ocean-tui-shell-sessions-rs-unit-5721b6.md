# Unit-test session_grouping and session_row_tag directly

- worktree: factory/2452-ocean-tui-shell-sessions-rs-unit-5721b6
- date: 2026-12-22
- time: 16:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-tui shell/sessions.rs (#2452)
- validation: `cargo test --locked -p ocean-tui session_grouping`; `cargo fmt -p ocean-tui --check`.

Added test-only cases in `shell/sessions.rs` that build `Session` values and assert `session_grouping()` and `session_row_tag()` directly for chat, foreman, factory (with and without `owner/repo`) and headless sessions. No production code changed.

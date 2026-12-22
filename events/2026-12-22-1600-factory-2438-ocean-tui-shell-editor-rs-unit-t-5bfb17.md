# Unit-test EditorTab::ext() and language() directly

- worktree: factory/2438-ocean-tui-shell-editor-rs-unit-t-5bfb17
- date: 2026-12-22
- time: 16:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-tui shell/editor.rs (#2438)
- validation: `cargo test -p ocean-tui editor`; `cargo fmt -p ocean-tui --check`.

Added tests in `shell/editor.rs` calling `EditorTab::ext()` and `language()` for known extensions (rs, tsx, mjs, yml), a file with no extension (Makefile), and an unknown extension; the last two fall back to "Text".

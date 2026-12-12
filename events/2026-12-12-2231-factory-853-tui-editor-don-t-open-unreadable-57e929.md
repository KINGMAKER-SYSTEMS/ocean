# TUI editor file open errors (#853)

- worktree: factory/853-tui-editor-don-t-open-unreadable-57e929
- date: 2026-12-12
- time: 22:31 UTC
- agent: codex-rt (codex)
- type: fix
- area: Ocean OS TUI editor
- validation: Editor buffer and component unit tests, rustfmt, and TUI binary Clippy.

Open missing paths as new buffers and propagate other file read errors.
Cover missing paths, invalid UTF-8, directories, multibyte editing, and trailing
newline preservation in editor buffer tests.

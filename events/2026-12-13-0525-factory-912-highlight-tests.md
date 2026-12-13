# Pin TUI syntax-highlighting input preservation

- date: 2026-12-13
- time: 05:25 UTC
- worktree: factory/912-ocean-tui-shell-highlight-rs-uni-5cdfa5
- agent: codex
- type: test
- area: platform/ocean-os (ocean-tui syntax highlighting)

Unit tests now pin Rust syntax-highlighting line preservation, plain-text
fallback for unknown extensions, tabs and Unicode, and the existing single
empty styled line returned for empty input.

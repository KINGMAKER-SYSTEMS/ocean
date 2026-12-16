# ocean-tui shell/diff.rs helper unit tests (#1306)

- worktree: factory/1306-ocean-tui-shell-diff-rs-unit-tes-f2d449
- date: 2026-12-16
- time: 22:08 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1306-f2d449)
- type: tests
- area: platform/ocean-os/crates/ocean-tui/src/shell/diff.rs

Added direct unit tests for the private pure helpers push_seg (empty text
dropped; same-flag coalescing; plain/changed stay separate), is_hashline_header
(file-section lines and SWAP/DEL/INS verb-boundary rule, rejecting SWAPPED /
DELETE / INSERT / lowercase) and trim_eol (single \n or \r\n strip only). No
production code changed.

Validation: `cargo test -p ocean-tui diff`.

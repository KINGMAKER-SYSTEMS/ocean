# ocean-tui: direct unit tests for EditorTab::byte_idx

- worktree: factory/1528-ocean-tui-shell-editor-rs-unit-t-ecfd51 (off main 6c6678be)
- date/time: 2026-12-17 23:32 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1528-ecfd51)
- type: test
- area: platform/ocean-os/crates/ocean-tui (shell editor)

- `crates/ocean-tui/src/shell/editor.rs` tests module: three new tests call the private
  `EditorTab::byte_idx` directly, which every insert/newline edit depends on but had no direct
  coverage (issue #1528): ASCII columns map one-to-one to bytes; "héllo" and an emoji line give
  correct byte boundaries for multi-byte chars; the end-of-line column and any column past it clamp
  to `line.len()`; an empty line returns 0. Test-only, +32 lines.
- Validation (studio, macOS): from platform/ocean-os, `cargo test -p ocean-tui byte_idx` runs the
  three new tests, all pass (737 filtered out). `cargo fmt -p ocean-tui -- --check` clean.

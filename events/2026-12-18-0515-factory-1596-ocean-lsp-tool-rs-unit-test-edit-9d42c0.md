# Unit-test edited_text in ocean-lsp tool.rs (#1596)

- worktree: factory/1596-ocean-lsp-tool-rs-unit-test-edit-9d42c0
- date: 2026-12-18
- time: 05:15 EST
- agent: glm-studio (factory run ocean-1596-9d42c0, attempt 1)
- type: tests
- area: platform/ocean-os/crates/ocean-lsp
- validation: `cargo test -p ocean-lsp --lib tool` (20 passed, 6 new) from
  platform/ocean-os; `cargo fmt -p ocean-lsp -- --check` and
  `cargo clippy -p ocean-lsp --lib --tests -- -D warnings` clean.

Six new tests in the existing `#[cfg(test)]` module of `ocean-lsp/src/tool.rs`
call the rename-edit applier `edited_text` directly, with no disk I/O: two
non-overlapping edits on different lines, two edits on one line, a UTF-16
column mapped past the multibyte characters 'é' and an emoji, an out-of-range
line (Err), a reversed range (Err), and overlapping edits (Err). Production
code is unchanged.

# Unit-test ocean-tui shell/mentions scan (#2031)

worktree: factory/2031-ocean-tui-shell-mentions-rs-unit-6e415c
date: 2026-12-19
time: 21:31 UTC
agent: qwen4 (codex)
type: test
area: ocean-tui

Added `scan_excludes_hidden_ignored_and_directories` to the shell/mentions test module. It builds a tempdir root with `.git/`, visible files (`b.rs`, `src/a.rs`), a hidden file, an ignored `target/out.bin` under a `.gitignore` containing `target/`, and an empty directory, then asserts `scan(root)` returns exactly the sorted project-relative forward-slash paths of the visible files (the walker skips `.gitignore` itself via its hidden-file rule).

Validation: `cargo test --locked -p ocean-tui mentions::` — 4 passed, 0 failed. Rust 2021 formatting check passed.

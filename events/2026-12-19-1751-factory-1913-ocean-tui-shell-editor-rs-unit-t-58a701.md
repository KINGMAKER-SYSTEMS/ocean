# Test editor tab file metadata

- worktree: factory/1913-ocean-tui-shell-editor-rs-unit-t-58a701
- date: 2026-12-19
- time: 17:51 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol) on erics-machine
- type: test
- area: ocean-tui (#1913)
- validation: `cargo test -p ocean-tui shell::editor::` passed (16 tests); targeted rustfmt passed. Strict package Clippy reported three findings outside the changed file.

The new shell editor tests cover size formatting at the B, KiB, and MiB boundaries, the age of a freshly written file, and metadata becoming unavailable after deletion.

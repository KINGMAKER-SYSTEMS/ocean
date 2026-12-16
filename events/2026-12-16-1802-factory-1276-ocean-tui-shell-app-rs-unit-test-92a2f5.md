# Ocean TUI pane geometry helper tests (#1276)

- worktree: factory/1276-ocean-tui-shell-app-rs-unit-test-92a2f5
- date: 2026-12-16
- time: 18:02 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: tests
- area: platform/ocean-os/crates/ocean-tui/src/shell/app.rs

Added six unit tests for pane hit-testing, inclusive drag clamping, selection
span order and clipping, and the terminal dock height floor. No runtime code
changed.

Validation: `cargo test -p ocean-tui shell::app::` passed all 169 tests with
an isolated scratch home and Git discovery capped at the scratch directory.
`cargo check -p ocean-tui` and the app.rs rustfmt check also passed.

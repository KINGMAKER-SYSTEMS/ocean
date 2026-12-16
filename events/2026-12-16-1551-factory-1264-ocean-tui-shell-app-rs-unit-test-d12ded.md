# ocean-tui shell app helper tests (#1264)

- worktree: factory/1264-ocean-tui-shell-app-rs-unit-test-d12ded
- date: 2026-12-16
- time: 15:51 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: tests
- area: platform/ocean-os/crates/ocean-tui/src/shell/app.rs

Added branch coverage for Unicode truncation, memory kind abbreviations, image
MIME detection, local model ranking, and model preload name normalization.
No production code changed.

Validation: `cargo test --locked -p ocean-tui app_helpers_` passed all six new
tests. The full package run finished with 662 passed, four ignored, and one
failure in the unchanged Git-status fixture, which expected a non-repository
scratch directory. `cargo check --locked -p ocean-tui` and rustfmt passed.
Clippy flagged an unhandled read amount in existing code.

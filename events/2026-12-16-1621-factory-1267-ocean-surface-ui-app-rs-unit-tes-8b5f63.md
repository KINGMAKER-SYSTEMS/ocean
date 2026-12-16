# Ocean Surface app helper tests (#1267)

- worktree: factory/1267-ocean-surface-ui-app-rs-unit-tes-8b5f63
- date: 2026-12-16
- time: 16:21 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: tests
- area: apps/ocean-surface/crates/ocean-surface-ui/src/app.rs

Added direct boundary tests for deep-link tokens, room keys, query parameters,
UTF-16 offsets, and token count formatting. No production code changed.

Validation: `cargo test --offline --locked -p ocean-surface-ui --bin ocean-surface-ui app::tests::`
passed all 52 module tests. The issue's `--lib` command cannot run because
Ocean Surface UI has no library target. The file-level rustfmt check passed.

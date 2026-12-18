# Daemon model picker: test provider grouping

- worktree: factory/1517-ocean-daemon-model-picker-rs-uni-bc3c4c (off main 57e4cf7f)
- date/time: 2026-12-17 19:48 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: test
- area: platform/ocean-os/crates/ocean-daemon

Issue #1517: Test local classification and first-group placement, known provider group order and display names, and last-group fallback for unknown providers. No production behavior changed.

Validation from `platform/ocean-os`: `cargo test --locked -p ocean-daemon model_picker` passed (8 tests); `rustfmt --edition 2021 --check crates/ocean-daemon/src/model_picker.rs` passed.

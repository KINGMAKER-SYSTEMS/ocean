# Native consent dialog helper tests (#1226)

- worktree: factory/1226-ocean-tauri-room-consent-rs-unit-d5f343
- date: 2026-12-16
- time: 08:11 UTC
- agent: ocean-ec (openai-codex/gpt-6.2-sol)
- type: tests and bug fix
- area: apps/ocean-surface/crates/ocean-tauri/src/room_consent.rs

Added direct tests for unsafe Unicode characters, label cleanup and truncation,
SHA-256 digest validation, and binding policy defaults and byte limits. Fixed
zero-length labels returning an ellipsis instead of an empty string.

Validation: `cargo test -p ocean-tauri room_consent` from
`apps/ocean-surface/crates/ocean-tauri` passed (39 tests); rustfmt passed.

`cargo clippy -p ocean-tauri --lib` completed with an existing warning in `ocean-providers`.

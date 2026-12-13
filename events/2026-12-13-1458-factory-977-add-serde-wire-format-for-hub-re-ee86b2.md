# Issue #977 — hub relay serde wire format

- worktree: `factory/977-add-serde-wire-format-for-hub-re-ee86b2`
- date: 2026-12-13
- time: 14:58 EST
- agent: codex
- type: code
- area: `platform/ocean-os/crates/ocean-protocol`
- validation: `cargo test -p ocean-protocol hub`; `cargo clippy -p ocean-protocol`

Added credential-free hub relay request DTOs, serde support for dynamic tool declarations and streamed assistant events, and exact Kimi K3 hub capability detection. Focused tests cover every event variant's tagged JSON round trip and ensure hub requests exclude local credentials and transport controls.

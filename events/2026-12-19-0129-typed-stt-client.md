# Issue #1783 — typed STT upstream client

- worktree: `factory/1783-add-typed-stt-upstream-client-co-c3d2a1` (`ocean-codex`)
- date: 2026-12-19
- time: 01:29 local
- agent: ocean-codex
- type: code
- area: `platform/ocean-os/crates/ocean-daemon`
- validation: `cargo test -p ocean-daemon voice_speech::tests -- --nocapture` (5 passed)

Added typed STT provider/error/config foundations, timeout helpers, dedicated upstream client and injectable URL for the existing xAI transcription path. Added multipart builders and mock-server coverage.

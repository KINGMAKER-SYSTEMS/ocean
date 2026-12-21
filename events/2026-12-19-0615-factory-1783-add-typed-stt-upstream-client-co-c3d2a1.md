# Typed STT upstream client core (#1783)

- worktree: factory/1783-add-typed-stt-upstream-client-co-c3d2a1
- date: 2026-12-19
- time: 06:15 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol) on local (factory run ocean-1783-c3d2a1, attempt 1)
- type: feature
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo fmt -p ocean-daemon -- --check` passed; `cargo test --locked -p ocean-daemon --bin ocean-daemon voice_speech` passed (6 tests).

Added typed STT errors/provider identifiers and local backend kinds, bounded shared STT HTTP posting, timeout scaling, injectable transcription URL, and focused unit tests. The production route retains xAI behavior. Updated the daemon devlog index.

# Rebase OpenAI STT fallback onto main (#1783 typed STT client)

- worktree: factory/1718-fall-back-to-openai-transcriptio-ecb989
- date: 2026-12-20
- time: 20:08 EST
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
- type: fix
- area: ocean-daemon (#1718)
- validation: `cargo test --locked -j 4 -p ocean-daemon voice -- --test-threads=1` (56 passed, 0 failed); `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon stt_readiness -- --test-threads=1` (6 passed, 0 failed); `cargo clippy --locked -j 4 -p ocean-daemon -- -D warnings` clean; `cargo fmt -p ocean-daemon -- --check` clean.

Rebased branch onto `origin/main` after #1783 landed (`Add typed STT upstream client core and parameterize transcribe()`). Resolved conflicts in `platform/ocean-os/crates/ocean-daemon/src/voice_speech.rs`, `src/main.rs`, `AGENTS.md`, and `tests/voice_speech/` by routing xAI transcription in `voice_stt` through #1783's `voice_speech::transcribe` (`SttUpstreamError::warrants_fallback()` + `stt_timeout_for_clip_len` capped at `STT_ATTEMPT_TIMEOUT` inside `STT_TOTAL_TIMEOUT`) while preserving OpenAI fallback (`transcribe_openai` via `resolve_openai_realtime_api_key`), bounded credential lookups, error sanitization, and `/health` readiness.

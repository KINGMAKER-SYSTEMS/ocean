# Address Codex review findings for OpenAI STT fallback

- worktree: factory/1718-fall-back-to-openai-transcriptio-ecb989
- date: 2026-12-20
- time: 03:08 EST
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
- type: fix
- area: ocean-daemon (#1718)
- validation: `cargo test --locked -j 4 -p ocean-daemon voice -- --test-threads=1` (50 passed, 0 failed); `cargo test --locked -j 4 -p ocean-daemon stt -- --test-threads=1` (23 passed, 0 failed); `cargo clippy --locked -j 4 -p ocean-daemon -- -D warnings` clean; `cargo fmt -p ocean-daemon -- --check` clean.

Fixed all three Codex review findings: (1) updated `startup::stt_readiness`, `stt_wire_provider`, and `stt_readiness_bounded` so OpenAI Realtime-only configurations report ready (`openai-batch` / `/health` wire `openai`) while Deepgram-only and ordinary `OPENAI_API_KEY` remain not dictation-ready; (2) classified non-success HTTP status codes in `voice_speech::post_stt_form` directly from the status line so a truncated/stalled 4xx error body preserves `SttError::Status` and never triggers OpenAI fallback; (3) stopped reading/forwarding raw provider error bodies on HTTP status errors (reporting locally generated provider+status messages) and extended `sanitize_upstream_error` to redact quoted multi-word secrets. Added regression tests across `startup.rs`, `tests/voice_speech/openai_client.rs`, and `tests/voice_speech/stt_fallback.rs`, and updated `platform/ocean-os/crates/ocean-daemon/AGENTS.md`.

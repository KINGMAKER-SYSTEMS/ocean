# Resolve rebase conflicts with #1855 OpenAI STT fallback on main

- worktree: factory/1718-fall-back-to-openai-transcriptio-ecb989
- date: 2026-12-20
- time: 20:47 EST
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
- type: fix
- area: ocean-daemon (#1718)
- validation: `cargo fmt -p ocean-daemon -- --check` clean; `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon voice -- --test-threads=1` (69 passed, 0 failed); `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon stt_readiness -- --test-threads=1` (7 passed, 0 failed); `cargo clippy --locked -j 4 -p ocean-daemon --bin ocean-daemon -- -D warnings` clean.

Resolved merge conflicts in `platform/ocean-os/crates/ocean-daemon/{AGENTS.md,src/main.rs,src/startup.rs,src/voice_speech.rs,tests/voice_speech/openai_client.rs}` after #1855 (`80530407`) landed on `main`. Unified `voice_stt_inner` onto `voice_speech::transcribe_with_fallback` and `voice_speech::stt_response` while keeping bounded auth-file lookups (`startup::resolve_*_stt_key_bounded`), shared `STT_TOTAL_TIMEOUT`/`STT_ATTEMPT_TIMEOUT` deadlines, status-only HTTP error classification without reading raw provider bodies, `sanitize_upstream_error`, non-blocking `stt_readiness_bounded` degradation, and both test suites (`fallback.rs`, `stt_fallback.rs`, and `openai_client.rs`).

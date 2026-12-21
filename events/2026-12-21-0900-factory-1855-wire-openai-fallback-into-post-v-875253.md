# Wire OpenAI fallback into POST /v1/voice/stt

- worktree: factory/1855-wire-openai-fallback-into-post-v-875253
- date: 2026-12-21
- time: 09:00 EST
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: feature
- area: ocean-daemon voice STT (#1855, completes #1718)
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon voice` and `rustfmt --check` (see summary).

`voice_speech.rs` gains `transcribe_with_fallback` (xAI first; OpenAI `whisper-1` on missing xAI key or xAI transport/5xx failure), `SttOutcome`, `SttProvider`, `stt_response` and `NO_STT_CREDENTIAL_ERROR`. `voice_stt` resolves xAI and dedicated realtime OpenAI keys and returns 503 only when both are absent. Fallback-order tests use injected closures. Daemon AGENTS.md and operator guide updated.

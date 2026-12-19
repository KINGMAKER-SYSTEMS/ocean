# Startup STT readiness uses the xAI key resolver (#1716)

- worktree: factory/1716-make-startup-stt-readiness-use-t-65a961
- date: 2026-12-19
- time: 00:42 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5) on local (factory run ocean-1716-65a961, attempt 1)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon/src/startup.rs
- validation: `cargo test --locked -p ocean-daemon startup` from `platform/ocean-os` (46 passed, 0 failed); `cargo clippy --locked -p ocean-daemon -- -D warnings` exited 0; rustfmt clean on startup.rs.

The readiness summary `stt` field now comes from `stt_readiness()`, which mirrors the runtime lane order: Deepgram streaming when the `deepgram-stt` feature is built and `DEEPGRAM_API_KEY` is set, otherwise `xai-batch` when `ocean_providers::resolve_xai_api_key()` resolves a key from env or the Ocean auth file. An xAI key held only in auth.json now reports ready. The summary also logs `stt_ready` and `stt_reason`. The `tts` field and other fields are unchanged.

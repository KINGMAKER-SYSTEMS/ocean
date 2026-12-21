# Fix voice_speech STT timeout scaling and HTTP status test (#1783)

- worktree: factory/1783-add-typed-stt-upstream-client-co-c3d2a1
- date: 2026-12-19
- time: 12:46 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on studio (factory run ocean-1783-c3d2a1, attempt 2)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo fmt -p ocean-daemon -- --check` passed; `cargo check --locked -j 4 -p ocean-daemon --bin ocean-daemon` passed cleanly (0 warnings); `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon voice_speech` passed (7 passed); `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon voice_stt` passed (1 passed).

Fixed `stt_timeout_for_clip_len` to scale smoothly from the 30 s `stt_timeout()` base by estimated clip duration at 32 kB/s (capped at 300 s) and aligned `timeout_scales_by_wav_clip_size` with it. Fixed escaped `\\r\\n` CRLF headers and full request draining in `stt_http_statuses_have_retry_policy_classification`, mapped HTTP 429 to retryable `Unavailable`, guarded empty bearer keys in `stt_post`, and silenced the non-test dead_code warning on `impl LocalSttKind`.

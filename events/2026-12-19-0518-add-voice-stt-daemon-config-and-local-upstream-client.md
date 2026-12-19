# 2026-12-19 05:18 UTC — factory/1768-add-voice-stt-daemon-config-and-943ef6

- worktree: /Users/risingtidesdev/factory/worktrees/KINGMAKER-SYSTEMS/ocean/1768-943ef6 (branch `factory/1768-add-voice-stt-daemon-config-and-943ef6`, base aaf19559)
- time: 2026-12-19 05:18 UTC
- date: 2026-12-19
- agent: ocean-glm (AgentsWorld factory run ocean-1768-943ef6, attempt 1)
- type: feature
- area: platform/ocean-os (ocean-agent config, ocean-daemon voice)
- issue: KINGMAKER-SYSTEMS/ocean#1768

## What changed

- `ocean-agent/src/config.rs`: optional `[voice]` / `[voice.stt]` tables on
  `DaemonConfig` (`VoiceSection`, `VoiceSttConfig` with `providers`,
  `local_url`, `local_kind`, `local_model`, `openai_url`, `openai_model`),
  `deny_unknown_fields`, validated at load (`providers` non-empty, known ids
  local|xai|openai, `local_url` required for `local`, `openai_url` required
  for `openai`, `local_kind` ∈ openai|whispercpp). Absent section → unchanged
  pure-xAI behavior.
- `ocean-daemon/src/voice_speech.rs`: `SttProviderId` (Local/Xai/Openai),
  `LocalSttKind` (openai default | whispercpp), `transcribe_local()` speaking
  `POST {local_url}/v1/audio/transcriptions` or the whisper.cpp
  `POST {local_url}/inference` variant, `transcribe_openai()` against a
  configured base URL, per-request timeout `stt_timeout()` = 30 s base + 1 s
  per 32 kB of clip (16 kHz mono 16-bit WAV = 32 kB/s). `transcribe()` now
  takes the xAI STT URL as a parameter (default `XAI_STT_URL` const kept) so
  tests can inject mock URLs.
- `ocean-daemon/src/main.rs` `voice_stt` handler: routes the clip through the
  configured `[voice.stt]` upstreams in priority order, first success wins,
  otherwise today's pure-xAI path.
- Tests: parse/validate tests in ocean-agent config.rs; provider-id parsing,
  kind selection, timeout scaling, and new form builders in voice_speech.rs.

## Validation

- `cargo test -p ocean-agent` (voice/config filters: 6 + 30 pass; the 3
  unrelated `every_catalog_model`/failover failures reproduce on a clean
  stash of this branch — pre-existing on main, not from this change).
- `cargo test -p ocean-daemon voice` → 31 passed; `stt` filter → 9 passed;
  `cargo clippy -p ocean-agent -p ocean-daemon` clean; `cargo fmt` applied.
- Size: 341 non-test lines changed (limit 600).

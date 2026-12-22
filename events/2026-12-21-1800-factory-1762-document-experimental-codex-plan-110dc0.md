# Document experimental codex-plan voice provider and account routing

- worktree: factory/1762-document-experimental-codex-plan-110dc0
- date: 2026-12-21
- time: 18:00 EST
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: docs
- area: docs/VOICE_REALTIME_CODEX.md, docs/AGENTS.md (#1762, part of #1754)
- validation: markdown link targets checked with a script; docs-only change, no code touched, so no cargo test was run.

Added `docs/VOICE_REALTIME_CODEX.md` (experimental status and codex >= 0.169 gate, WebRTC-only constraint, `OCEAN_VOICE_REALTIME_PROVIDERS` and `OCEAN_VOICE_REALTIME_CODEX_ACCOUNT`, the `provider` response field, manual Surface acceptance check, and excluding the voice account label from AgentsWorld worker routing) and indexed it in `docs/AGENTS.md`.

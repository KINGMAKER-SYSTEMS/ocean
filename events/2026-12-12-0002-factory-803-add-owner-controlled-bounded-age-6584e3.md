# Bounded shared-room agent mention convening (#803)

- worktree: `factory/803-add-owner-controlled-bounded-age-6584e3`
- date: 2026-12-12
- time: 00:02 EST
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: feature
- area: ocean-store / ocean-daemon room profile and federation
- change: default-off owner/operator profile opt-in; explicit local non-self agent mention claims; transactional durable six-turn streak, with the sixth turn terminal and confirmed Human reset. Authorized federated replies use the same ingest guard; no HTTP author or admission expansion.
- validation: focused `agent_mention`, store `ingest_`/`room_profile::tests`, daemon profile/human/fallback filters; affected-file rustfmt and package Clippy. Fixtures use isolated SQLite and mock dispatch, no live providers.

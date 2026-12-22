# Fail over a busy local model to OCEAN_LOCAL_FALLBACK, never cloud

- worktree: factory/2290-fail-over-a-busy-local-model-to-e8e0bd
- date: 2026-12-22
- time: 13:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: ocean-os ocean-protocol openai gate, ocean-providers fallback (#2290, part of #2263)
- validation: `cargo test --locked -p ocean-providers`; `cargo test --locked -p ocean-protocol providers::openai`; `cargo fmt --check` on both crates.

`OCEAN_LOCAL_GATE_WAIT_SECS` limits a turn's wait in the local model gate; past it the turn fails with `LOCAL_UNAVAILABLE` so provider fallback can act, while a cancelled wait stays `Cancelled`. `ocean-providers` gains `loopback_url` (same rule as the gate) and `is_local_selection`: a loopback `openai-compatible` route now falls back only to `OCEAN_LOCAL_FALLBACK` entries, never to a hosted model or login hub, and can itself be a fallback target. Documented in `platform/ocean-os/docs/OPERATIONS.md`.

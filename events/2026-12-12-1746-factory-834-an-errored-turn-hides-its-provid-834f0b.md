# Surface terminal provider errors and retry blank GLM streams (#834)

- date: 2026-12-12
- time: 17:46 UTC
- worktree: factory/834-an-errored-turn-hides-its-provid-834f0b
- agent: codex-rt (codex)
- type: fix
- area: platform/ocean-os

The runtime captures the provider failure separately from prompt stderr. The
daemon uses the cause in request status and terminal events. A stream that
fails after emitting only whitespace can use the ordinary round retry budget.

Validation from `platform/ocean-os`:

- `cargo test --locked -p ocean-daemon --test terminal_provider_error` exercises
  loopback GLM 5.4 body-decode and missing-terminal failures after bash. Each
  failed round gets two retries with the existing tool result. The terminal
  request carries the provider cause in `error` and `last_event.error` without
  tool or thinking output. The fixture also covers rate limiting and timeout.
  One integration test passed across all four cases.
- `cargo test --locked -p ocean-runtime --test round_retry` covers the retry
  budget and protects against replaying substantive partial output. Six tests
  passed.
- Formatting passed for the affected crates. Targeted Clippy passed with
  existing warnings. Workspace formatting reported existing differences in
  ocean-hashline and ocean-oauth.

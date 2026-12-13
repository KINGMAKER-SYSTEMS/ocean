# Gemini daily quota skips retry backoff

- date: 2026-12-13
- time: 03:32 UTC
- worktree: factory/893-skip-gemini-retry-backoff-when-a-8e415d
- agent: codex-rt (codex)
- type: fix
- area: platform/ocean-os (ocean-protocol)

A Gemini 429 with a recognized daily request or input-token quota violation
returns the original provider error immediately for pre-stream handling.
The offline retry fixture counts attempts and observes the backoff schedule
for daily-only, mixed, minute-only, ambiguous, malformed, and 5xx responses.
The protocol serialization test fixture now specifies an absent thought
signature so the locked protocol test suite can compile.

Validation passed the locked ocean-protocol suite (242 tests), both focused
ocean-agent failover tests, rustfmt, and protocol Clippy.

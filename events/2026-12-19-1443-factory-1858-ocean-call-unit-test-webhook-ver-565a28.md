# Unit-test LiveKit webhook verification (#1858)

- worktree: factory/1858-ocean-call-unit-test-webhook-ver-565a28
- date: 2026-12-19
- time: 14:43 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: test
- area: platform/ocean-os/crates/ocean-call

Added direct coverage for rejecting empty, malformed, and wrong-secret authorization tokens before returning a call action. A correctly signed webhook with a matching body hash returns the same action as the pure decision function.

Validation: `cargo test -p ocean-call webhook::` passed all 11 webhook tests. Targeted rustfmt and `git diff --check` passed.

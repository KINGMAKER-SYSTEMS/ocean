# Retry a round whose model call hung with no output

- date: 2026-12-12
- time: 01:00 UTC
- agent: claude (claude sonnet)
- worktree: factory/774-retry-a-round-whose-model-call-h-e93294
- type: fix
- area: ocean-runtime agent loop (#774)

When the round deadline elapses and nothing was emitted, the round is retried
once with a fresh deadline (retry notice reason "no response"). A round that
streamed anything, or hangs a second time, still fails with the timeout.

Ran `cargo test --locked -p ocean-runtime --lib -- silent_hang stalled_after`:
3 passed.

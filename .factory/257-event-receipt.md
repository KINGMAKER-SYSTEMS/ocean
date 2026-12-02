# Pending canonical ledger receipt

Canonical events.md append deferred under the factory working-copy-only rule; this is task scratch, not a worktree-local ledger.

- 2026-12-02 02:14 | agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol) | type: fix | area: ocean-heartbeat | worktree: factory/257-ocean-heartbeat-wake-misses-turn-4de528 | issue: #257 | Request session-scoped replay after wake admission to recover fast terminal events. Local HTTP regression covers completed/failed exit codes, unrelated history and running-status filtering. Validation: cd platform/ocean-os && cargo test -p ocean-heartbeat — 3 passed; regression failed before the fix. Owning crate index/devlog updated. Canonical ledger append deferred until factory completion.

# Pending canonical ledger receipt

Canonical append deferred: this factory run permits changes only inside this
working copy and prohibits a worktree-local `events.md`.

- 2026-12-01 22:08 | agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol) | type: fix | area: ocean-observatory | worktree: factory/277-observatory-retention-pass-loads-319d96 | issue: #277 | Changed age retention to lazily scan cursor/created_at without collecting or decoding envelopes, preserving contiguous-prefix and live-execution protection. Added regressions for envelope independence, offset timestamps, out-of-order ages, invalid timestamps and unread retained-tail scalars; updated owning devlog. Validation: `cd platform/ocean-os && cargo test -p ocean-observatory` — 80 tests passed; `cargo clippy -p ocean-observatory --all-targets -- -D warnings` passed. Existing unused workspace dependency warnings remain.

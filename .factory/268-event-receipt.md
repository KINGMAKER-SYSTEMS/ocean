# Pending canonical ledger receipt

Canonical `events.md` append deferred: this factory run permits writes only in
this working copy and forbids a worktree-local ledger. Append this receipt to
the canonical ledger during factory completion.

- 2026-12-01 23:40 | agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol) | type: fix | area: ocean-agent/compaction | worktree: factory/268-compact-session-sends-the-whole-005536 | issue: #268 | Resolve operator compaction through SessionModelConfig for pinned model/credentials and trim summary requests with system/output reserves. Regression tests cover oversized tool arguments, pinned context/protected-window limits and credentials, and unresolved-pin storage preservation. Updated owning devlog; no child index changes needed. Validation: `cd platform/ocean-os && cargo test -p ocean-agent --locked` — 307 passed, 2 ignored; `git diff --check` passed.

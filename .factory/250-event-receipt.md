# Pending canonical ledger receipt — issue #250

Canonical `events.md` append deferred: this factory run permits writes only in
this working copy and forbids a worktree-local ledger. Append this receipt to
the canonical ledger during factory completion.

- 2026-12-02 03:42 | agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol) | type: fix | area: ocean-hooks | worktree: factory/250-ocean-hooks-a-timed-out-stop-hoo-e18bf0 | issue: #250 | Retain the child handle across the shared stdin/output deadline, explicitly kill and reap on timeout, and concurrently drain stdout/stderr while sending stdin. Preserve kill-on-drop cancellation protection and fail-open warnings. Added sleeping-child PID disappearance coverage and strengthened the blocked-stdin regression with a 2 MiB payload and PID check; refreshed the owning crate index. Validation: `cd platform/ocean-os && cargo test -p ocean-hooks` — 5 tests passed; `cargo clippy -p ocean-hooks --all-targets -- -D warnings` and `cargo xtask docs-check` passed (pre-existing unused-dependency warnings); `git diff --check` passed.

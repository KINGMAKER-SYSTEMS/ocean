# Issue #725 — trusted project command catalog

- date: 2026-12-11
- time: 08:08 UTC
- worktree: factory/725-expose-a-bounded-trusted-project-498cdb
- agent: codex-rt (codex)
- type: feature
- area: Ocean OS agent SDK, agent and daemon

Ported read-only catalog discovery from #651; no invocation or TUI changes.
Exact-root grants, bounded confined reads, diagnostics and router parity retained.
Validation: focused project_compat_command tests (4 passed), router_contract (9 passed), docs-check, targeted fmt, Clippy (existing warnings), and diff-check passed. Issue #54 current-head independent maintainer approval remains required; no installation or deployment.

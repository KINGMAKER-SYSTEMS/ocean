# Issue #725 — reconcile trusted project command catalog with main

- date: 2026-12-11
- time: 08:17 UTC
- worktree: factory/725-expose-a-bounded-trusted-project-498cdb
- agent: codex-rt (codex)
- type: conflict resolution
- area: Ocean OS agent

Retained main's `ProjectSource::OpenCode` enum and explicit `opencode` wire name,
shared by skill discovery and the PR's command catalog. Preserved the shared
confined instruction reader and crate-visible root/source fields. Added a
configuration round-trip regression test.

Validation: locked agent config tests (13 passed), agent project_instruction
(8 passed with a scratch fixture Git boundary to avoid inherited checkout
instructions), daemon project_compat_ (5 passed), targeted rustfmt check,
agent library Clippy (existing warnings), and diff-check passed. No staging,
commit, or upstream actions performed in this resolution run.

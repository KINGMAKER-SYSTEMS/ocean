# Project-command documentation conflict resolution (#726)

- date: 2026-12-11
- time: 04:13 America/New_York
- agent: codex (codex), studio, factory run ocean-726-aa100c, attempt 2
- worktree: factory/726-expand-explicit-project-command-aa100c
- type: conflict resolution
- area: Ocean OS crate index and ocean-agent contract

Resolve both documentation conflicts, preserving main's grant-only skill
snapshots and `ProjectSource::Opencode` naming with its `OpenCode` alias,
alongside explicit invocation intent and bounded trusted command expansion.
No runtime code or existing event entries changed in this resolution.

Validation (passed) from `platform/ocean-os`:
- `cargo xtask docs-check`
- `cargo test --locked -p xtask docs_check` — 6 passed
- Conflict-marker scan and resolved-file whitespace check.

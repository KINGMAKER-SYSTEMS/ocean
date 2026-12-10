# PR #667 instruction-delivery contract documentation

worktree: fix/folder-agent-rules-once-per-session
date: 2026-12-10
time: 18:24 UTC
agent: codex (codex)
type: docs
area: ocean-agent and ocean-daemon prompt contract

Confirmed the review finding: both owning devlogs omitted the new cross-crate
instruction-delivery contract. Documented per-turn PromptControl system delivery,
transcript exclusion, first-turn/rollover/compaction behavior, replacement after
file edits, and the intentionally unchanged persistent-room user-prompt path
with package skills and room settings. Refreshed both entries in the parent
crate devlog index and linked the existing focused delivery regression command.
No runtime behavior or dependencies changed.

validation:
- From `platform/ocean-os`, `cargo test --locked -p xtask docs_check`: 6 passed.
- From `platform/ocean-os`, `cargo xtask docs-check`: passed (32 packages,
  178 active Markdown files, 257 local links).
- `PYTHONDONTWRITEBYTECODE=1 python3 .github/test-build-scope.py`: 7 passed.
- `git diff --check`: passed.
- Reviewed documentation against Agent's system-prompt append and daemon turn
  control wiring, plus persistent-room package/skills/settings composition.
  The changed paths select neither CI build; no formatter or lint step applies
  to this documentation-only repair in the active CI workflow.

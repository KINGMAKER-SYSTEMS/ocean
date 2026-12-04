# Phase 3 audit/replay caps and recovery proposal (#618)
worktree: factory/618-complete-phase-3-audit-replay-ca-5f30e3
date: 2026-12-04
time: 19:15 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
type: docs
area: ocean-os Rooms Phase 3 authority and assurance proposals

Added UNRULED numeric audit/replay/protected-state and snapshot/page caps, reserved
capacity, compaction/acceptance floors, stream epochs, gap recovery and atomic
crash/backup recovery recommendations in manifest §4.1. Added bounded alternatives
and an explicit fixture-sizing acceptance gate rather than claiming throughput.
Linked the unchecked assurance gate and updated the owning docs devlog; existing
index entries remain accurate. Both proposals still await operator acceptance.
No runtime authority, capability, config, workflow, credential or rollout changed;
frozen event history is untouched.

validation: `cd platform/ocean-os && cargo xtask docs-check` passed (32 packages,
177 active Markdown files, 253 local links); `python3
.factory-scratch/tmp/check_phase3_links.py` passed (17 local targets/fragments);
`git diff --check` passed. Read-only review prompted explicit full deadline-plus-skew
floor coverage, complete-snapshot growth reservation and stateful compaction wording.
Changes remain docs-only and under 400 changed lines; no runtime tests apply.

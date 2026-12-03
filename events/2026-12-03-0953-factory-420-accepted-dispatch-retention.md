# WK03 accepted dispatch retention repair

- date: 2026-12-03
- time: 09:53 local
- agent: ocean-codex
- worktree: factory/420-omp-wk03-implement-single-owner-c305ac
- type: review-repair
- area: platform/ocean-os/plugins/ocean-subagents

Confirmed the review finding: repeated follow-ups retained every accepted dispatch
while run retention never fired. Publication now compacts superseded accepted
records independently of finished-run retention, keeping the current request's
record and preserving prepared, attempting and unresolved evidence. Added a
ten-follow-up regression including restart and all unresolved phases. Updated
the owning devlog and custody/operator documentation; no rollout claims changed.

Validation:
- `cd platform/ocean-os && PYTHONDONTWRITEBYTECODE=1 python3 -m unittest plugins/ocean-subagents/test_ocean_subagents.py` — 55 tests passed.
- `cd platform/ocean-os && PYTHONDONTWRITEBYTECODE=1 python3 plugins/ocean-subagents/test_wire.py` — PASS.
- `cd platform/ocean-os && python3 -m py_compile plugins/ocean-subagents/ocean-subagents.py` — passed.
- `cd platform/ocean-os && cargo xtask docs-check` — PASS (pre-existing unused-workspace-dependency warnings only).

Independent review caught an interaction with refusal retention: unconditional
journal cleanup could remove unrelated refusal records. Corrected compaction to
leave independently budgeted refusals intact and extended the regression to
verify their preservation across follow-ups and restart. Re-ran the same 55
plugin tests, wire test and Python syntax check successfully after this repair.

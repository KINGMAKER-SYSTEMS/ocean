# Reconcile held PR647 skill fixtures with current main

- date: 2026-12-11
- time: 06:51 UTC (01:51 America/New_York)
- agent: Codex, independent implementation worker
- worktree: codex/pr647-fixture-reconcile-dec11
- type: refactor
- area: ocean-daemon skill query/fetch/workflow fixtures

Merge canonical main 39a366f07d47bc026781d0958db6e38873aaa2ee into
held PR647 head 9f70552230f6fe9490d6775f44bda32ca1a10dbc in an isolated
factory worktree, retaining both histories. Resolve only the three conflicting
fixture regions in main.rs to main's strict-majority explanation, shared cap
query, and complete fetch query. Preserve main's child-process isolation helper,
all three child-entry guards, uncapped-three/capped-two assertions, exact fetched
body, and registered workflow POST.

The existing PR647 project-only compatibility resolver, query/fetch integration,
native precedence, trust grants, scoring, confinement and Markdown bounds remain.
No process, service, workflow, permission or installed runtime changes were made.
Original worktrees and existing event entries remain untouched.

## Verification

- git diff --check and git diff --cached --check: passed.
- Scoped rustfmt --check --edition 2021 --config skip_children=true for
  crates/ocean-daemon/src/main.rs: passed.
- Source comparison: the isolation helper and all three affected fixture
  functions match canonical main byte-for-byte.
- Narrow final-head verification is pending the coordinator's exclusive build
  cache handoff: each of the three named fixtures, project_compat_skill, and
  cargo xtask docs-check. Results belong in the external verification receipt;
  this immutable entry does not claim those checks already passed.
- Devlog pass: existing daemon contracts already cover these fixture isolation
  and compatibility rules, so no new durable rule or child index is needed.

This remains a draft, approval-held candidate. Fresh independent final-head
review and required builds remain necessary; no merge, deployment or live
acceptance is claimed.

# Reconcile held PR647 with current Longhouse ordering fixtures

- date: 2026-12-11
- time: 07:30 UTC (02:30 America/New_York)
- agent: Codex, implementation worker
- worktree: codex/pr647-ordering-reconcile-dec11
- type: refactor
- area: ocean-daemon Longhouse ordering and model-pin fixtures

Merge canonical main 93f01c9ae37d598853f3742bbbd36115e9b87a2f into
held PR647 head 5f43dfefe0e8e979ede5e25f58025dc014b6042a in a new isolated
factory worktree. Preserve both parents, all existing event bytes, and the
previous frozen worktree.

The sole conflict is in the Longhouse call-order test. Retain main's literal
call marker and bound-cwd ordering assertion. The complete ordering test,
model-pin fixture, child-process isolation helper, and three query/fetch/workflow
fixtures match main byte-for-byte. Existing PR647 production compatibility,
trust, confinement, precedence, scoring, and eight feature tests remain intact.
There is no production semantic conflict or new workflow/service change.

## Verification

- Scoped edition-2021 rustfmt check for main.rs and staged diff check: passed.
- Source preservation checks completed before this entry.
- Narrow final-head checks follow this event-bearing commit: exact Longhouse
  ordering and model-pin tests, three query/fetch/workflow fixtures, eight
  project_compat_skill cases, and docs-check. Their results are recorded in the
  external verification receipt, not retroactively added to this immutable file.
- Devlog pass: merged main already documents the ordering and model-pin
  contracts; existing compatibility and isolation contracts stay sufficient.

Fresh independent final-head review, required builds and maintainer approval
remain mandatory. This held draft is not merged, deployed or live-verified.

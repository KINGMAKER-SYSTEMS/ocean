time: 2026-12-11T09:14:32.342401+00:00
agent: Codex
worktree: codex/issue737-complete-snapshots-dec11
type: bug report
area: backend, testing

Issue #737 repairs incomplete combined enumeration in the independently callable,
currently unwired project_skill_files API introduced by PR #734. If any granted
source overflows, yields an entry/read error, fails canonicalization for a reason
other than absence, or redirects outside its expected path, no successful
snapshot from any source remains in the result. Existing bounded, fixed errors
remain available. Truly absent optional directories still contribute an empty set.

Two deterministic regressions cover an omitted cross-source duplicate and real
NotADirectory failures at both canonicalization and read_dir. Each covers the
failing source before and after the valid source; absent and complete listings
are checked first. Errors never include fixture body contents.

Baseline b478d90 with only the regression fixtures added: initial two tests
failed; the expanded two-test version recorded both overflow orders and all four
listing/canonicalization scenarios retaining a successful partial snapshot.
After the scoped repair, the focused project_instruction filter passed all
13 tests, including existing grants, no-follow links, Markdown bounds and prompt
instruction contracts. Final event-bearing-head checks and independent review
follow this entry; red/green receipts remain separate from release acceptance.

Only project_skill_files, its two new tests, and its owning devlog contract change.
The pre-existing project_skill_markdown implementation and all other APIs,
daemon wiring, Longhouse, source grants and execution authority are unchanged.
No provider, service, network integration, deployment or live exposure is claimed.
Existing history/events are unchanged. Parent devlogs and indexes remain valid
because this repair introduces no new ownership or source boundary.

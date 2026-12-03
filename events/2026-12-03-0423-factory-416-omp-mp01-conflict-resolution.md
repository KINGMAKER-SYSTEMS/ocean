time: [04:23 EST] [03-12-26] America/New_York (09:23 UTC)
agent: [ocean-glm] [Ocean glm/glm-5.4] [factory run ocean-416-1fccb1, attempt 2]
worktree: [factory/416-omp-mp01-define-executable-share-1fccb1]
type: [documentation] [merge resolution]
area: [crates/AGENTS.md] [docs/specs] [OMP MP01]

PR #509 (issue #416, OMP MP01) conflicted with main after #506 (issue #417,
OMP MP07) landed: both work items insert one bullet at the same position in
`platform/ocean-os/crates/AGENTS.md` (after the session/workspace-scoped
turn contract) and in the "Corrections to the 2026-07-05 snapshot" list of
`platform/ocean-os/docs/specs/2026-07-03-omp-port-map.md` (after the W7 core
destination correction).

Resolution keeps both bullets in each file, with main's MP07 operator
steering entry first and this PR's MP01 shared-session entry second. The
`ocean-agent-sdk` index row, the spec, the crate source and tests are the
unchanged PR head content auto-merged onto main `f72f3589`. Verified that the
resolved files differ from main only by the MP01 additions and from the PR
head only by the MP07 additions. No conflict marker remains in any tracked
file. No dependency changed and no test changed, so no lockfile or test
update was needed.

Validation from `platform/ocean-os`:

- `cargo run --locked --offline -p xtask -- docs-check` passed (31 packages,
  174 active Markdown files, 199 local links), so the workspace-index parity
  and every local Markdown target, including the MP01 spec link, hold on the
  combined tree.
- `git diff --check HEAD` and `git diff --check --cached` passed.
- `cargo test --locked -p ocean-agent-sdk` was not re-run for this
  documentation-only resolution; its MP01 sources and tests are byte-identical
  to the attempt 1 head that passed them. CI runs the full suite.

No push, PR edit or merge. The attempt 1 ledger entry
`events/2026-12-03-0356-factory-416-omp-mp01-shared-session-authority.md`
is unchanged.

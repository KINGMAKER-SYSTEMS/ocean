time: [01:36 am EST] [12-11-26]
agent: [Codex] [pr405 store builder]
worktree: [codex/pr405-board-reconcile-dec11]
type: [bug report] [refactor]
area: [backend] [testing]

Issue #711 in held PR #405: a successful worker result with a merge lease
persisted merge_pending while moving its board card to done. The board now
projects the resulting job state: merge_pending and failed stay in review,
queued returns to backlog, and plain done stays done. The existing gate
settlement still moves the card to done only after a successful merge result.

Reconciled selectively onto multiplayer-phase1
ddfaffa8b733a382cfc518ea6759e28b89648d8a while retaining prior PR head
c912031625858421d2634dc07e31db0b22198763 as the other merge parent.
Only the existing store lease/schema slice, its export/migration call, and a
test-only FactoryJob initializer are carried forward. The upstream factory,
daemon, networking and identity source remains byte-identical. All 101 upstream
dated events and frozen events.md blob
522ba6f285af5adeb8a3c8c57156f9aa209cd0b4 are unchanged; the unique prior
PR405 recovery event is retained byte-for-byte.

Native Surface locked/offline metadata reproduced the missing ocean-providers
to libc lock dependency. Applied the identical one-edge repair from 061e09eb;
all 583 package records are otherwise unchanged. No lock regeneration.

Validation on the isolated Mac mini worktree, jobs=1, disposable absolute auth,
config and XDG paths, with HOME preserved:
- Added the immediate review-column assertion to old c912 production source:
  exact regression failed with actual done, expected review.
- cargo test --locked -p ocean-store factory_jobs::tests -- --test-threads=1:
  13 passed, including immediate review, final done and no-lease done coverage.
- cargo test --locked -p ocean-store -p ocean-factory -- --test-threads=1:
  391 store and 38 factory tests passed; both doc-test groups passed.
- cargo xtask docs-check: passed (33 packages, 178 active Markdown files,
  210 local links).
- Native cargo metadata --offline --locked --format-version 1: failed before
  the single dependency edge and passed after it.
- git diff --check and byte-preservation checks passed.

This is a store repair and latest-base reconciliation, not completion of #396.
DO NOT MERGE remains. Current-head independent approval, required builds,
protected hosted canary and non-bypass credential provenance remain separate
holds. Dispatch integration is still unwired. No real GitHub gate or hosted
canary was run; no live database, runtime, service, workflow or permissions
changed. Release custody stays with the root coordinator; this builder does
not push.

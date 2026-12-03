time: [03:49 am EST] [12-02-26] (2026-12-02T08:49Z)
agent: [Codex] [implementation]
worktree: [codex/pr381-recovery]
type: [bug report] [handoff]
area: [backend] [testing]

Recovered existing public PR381 / issue254 after the external owner's explicit release (issue comment7339700413) and root ownership claim7339744564. Started an isolated factory worktree at unchanged PR head bbff099955bdbcfde425d955dc8a6efe81ecefa8; no main merge or edits to the external owner's checkout. Source HOLD6147180773 identified detached enrichment tasks when a project listing is dropped.

The existing bounded batch now uses tokio-util AbortOnDropHandle for each spawned enrichment. Dropping the request aborts both running and semaphore-waiting tasks, allowing the existing kill_on_drop git child ownership to take effect. Extracted the unchanged batch into a private helper so tests exercise the actual request path. Retained max-four concurrency, page order, additive fields, bare-project fallback, 1.5-second git deadlines and existing stdout caps. No new dependency or public API.

Validation on the Mac mini with one Cargo job and a released shared target:
- Before the abort-on-drop fix, the new cancellation fixture failed: `dropping listing left running git enrichment alive` (0 passed, 1 failed). This was after behavior-neutral helper extraction; an earlier extraction typo was corrected and is not defect evidence.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon project_registry::enrichment_tests:: -- --test-threads=1`: 4 passed. Real disposable subprocess fixtures cover running-child cancellation, queued work staying unstarted, max-four admission, ordered additive results, timeouts for status/worktree/common-directory lookups, output overflow rejection and exact-limit acceptance.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon projects_list -- --test-threads=1`: 2 passed, preserving existing pagination and enrichment/failure fallback coverage.
- File rustfmt check and git diff check passed. Existing oauth visibility and unused git-stderr-cap warnings remain.
- Logs: `/tmp/ocean381-recovery/baseline-repro.log`, `final-enrichment.log`, and `final-projects-list.log` on the Mini. Synthetic absolute auth/config paths were used, HOME was preserved, and PATH fixtures use the shared process-environment lock with restoration.

Devlog pass: the daemon guide owns task cancellation and targeted verification. Parent contracts and child indexes need no structural changes. Existing events and legacy ledger were left untouched under the user's immutable-event instruction.

This is a local implementation handoff for independent exact-head review and root release custody. No push, maintainer approval, merge, deployment or live verification is claimed; explicit approval and required-build holds remain.

time: [02:58 EST] [2026-12-03]
agent: [codex] [factory run ocean-322-25adb1, attempt 2]
worktree: [codex/issue321-browser-altgr]
type: [review follow-up]
area: [docs] [frontend] [testing]

# PR #322 review follow-up and browser keyboard receipt

Restored the frozen `events.md` to its pre-PR contents and moved the PR's
receipt here, as required by the root `AGENTS.md`. The Surface devlog already
records the keyboard routing contract.

Issue #321 repairs the printable modifier regression from PR #319
(`6ed04e702978cc57ab07db1b22157f2fcce041e2`). The prior independent review
reported the defect on `9bdcd4d` (review 6140432664, inline 4761217915).
The repair preserves browser-reported AltGraph and macOS Option text, host
shortcuts, and Escape release. Modified named keys and dead keys stay with
the host. The follow-up for Firefox keeps macOS Control in the host shortcut
path even when Option reports AltGraph. On Windows Firefox, Ctrl+Alt can
also report AltGraph, and routing follows that browser state.

The December 1 receipt recorded 17 passing routing, coordinate, and source
guard tests extracted from `workspace_browser.rs` and run with `rustc --test`,
including the daemon named-key table check. The original routing failed the
new AltGraph and Option cases (15 passed, 2 failed). The receipt also recorded
passing `rustfmt` and `git diff --check` and a passing Build Surface run
(46756974817). Those results are historical. Physical keyboard-layout
acceptance and current-head maintainer approval remain pending.

The original receipt recorded that the Studio ran out of disk space and the
repair continued in an isolated Mac mini worktree. The shared load and free
space there limited local validation to the narrow harness.

Validation for this follow-up: compare `events.md` byte-for-byte with the PR
parent, verify that only this new dated event differs under `events/`, and
check the build-scope classifier for the receipt alone and the full PR diff.

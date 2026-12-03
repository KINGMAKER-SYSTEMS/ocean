time: [02:42 EST] [2026-12-03]
agent: [ocean-glm (Ocean glm/glm-5.4) on local, factory run ocean-344-d26273 attempt 3]
worktree: [codex/issue343-finish-preflight @ b7f8c48f]
type: [review follow-up] [ledger repair]
area: [surface] [testing] [docs]

# Restore the frozen legacy events.md on Codex review of PR #344

Codex review of PR #344 (attempt 3) flagged P1 `events.md:3165`: this branch
appended 58 lines to the legacy `events.md` ledger, while root `AGENTS.md`
freezes that file and requires new dated `events/` files instead. The append
came from the attempt 1 review correction, which moved the PR receipt out of
its dated file into the legacy ledger under the rule that was in force when
that earlier review was written. Canonical main inverted that rule in #334
(f9a50b41), which is this branch's merge base, so the dated-event contract is
the one that applies.

Resolution: `events.md` is restored byte-for-byte to the merge-base and
origin/main blob `cecbbf5494a5c757e3646e05c6d0939249bd90c7` (3162 lines, 338206
bytes, trailing newline intact). No pre-existing byte was edited or removed;
only this PR's own appended block is gone, so the PR no longer touches the
legacy ledger at all.

The validation receipt that block carried is preserved unchanged below, moved
back into the permitted dated record. It keeps the original builder's time,
agent and worktree, and the `[surface] [testing]` area correction made in
attempt 1. `git log --all` shows the original dated file
`events/2026-12-02-0357-issue343-finish-preflight.md` exists in no ref, so its
only surviving copy was the ledger block; this file is now its record.

Not re-applied from the attempt 1 block: its closing "review correction"
paragraph and its `validation:` line described the legacy-ledger move itself
and claimed that move was "required by root AGENTS.md". That claim is what the
P1 finding reverses, so restating it in a new immutable entry would be false
history. This entry replaces it as the correction record.

No runtime script, test fixture, lockfile or source file changed for this
repair. `apps/ocean-surface/finish.sh`,
`apps/ocean-surface/scripts/surface-scripts.test.mjs`, the surface `AGENTS.md`
section and the scripts `README.md` are exactly as reviewed at b7f8c48f. The
substantive fix (credential preflight before build, issue #343) and the attempt
2 merge-resolution entry `events/2026-12-03-0226-pr344-merge-resolution.md` are
unchanged. That entry's last paragraph said the ledger receipt "stays in legacy
events.md"; it is frozen history now and is not edited, and this entry
supersedes that statement.

`git merge-tree --write-tree origin/main HEAD` reports no conflict against
current main (59d01b52), and main's #227 did not touch `events.md`, so the
restored ledger is identical to the one main carries.

validation: `git show f9a50b41:events.md | cmp - events.md` identical, and
`git rev-parse f9a50b41:events.md origin/main:events.md` both
cecbbf5494a5c757e3646e05c6d0939249bd90c7; `git diff --name-status f9a50b41`
lists no `events.md`; from apps/ocean-surface, `node scripts/surface-scripts.test.mjs`
on /bin/bash 3.2.57 and again with `OCEAN_TEST_BASH=/opt/homebrew/bin/bash`
5.3.20 (PATH checks, smoke fixture and all 11 finish preflight cases passed on
both shells); `node --check scripts/surface-scripts.test.mjs`,
`bash -n finish.sh` on both shells, and `git diff --check` passed. CI runs no
JS or Markdown formatter or linter; no dependency changed, so no lockfile
needed refreshing. The full Rust builds and suite are left to CI. No push, PR
edit or merge.

## Preserved PR #344 receipt (quoted unchanged from the removed ledger block)

time: [22:57] [01-12-26] America/New_York
agent: [Codex] [issue343_builder]
worktree: [codex/issue343-finish-preflight]
type: [bug fix]
area: [surface] [testing]

Issue #343 follows PR #333, externally merged at 2026-12-02 03:50:56 UTC as
4ed561720540a4cb661134a623ecc1949996a25e with the credential-preflight finding
in review 6144330699 still present. The follow-up has a separate factory-owned
Mac mini worktree and factory:skip to prevent duplicate dispatcher work.

finish.sh now uses the launcher's defaulted, whitespace-stripped credential
copies before building. It preserves original credentials for launch. Unset,
empty, partial and whitespace-only credentials fail with the actionable message;
auth-off remains restricted to IPv4/IPv6 loopback binds.

Validation uses the actual unchanged script text with disposable Bash command
functions shadowing curl/trunk and a sibling launcher stub. HOME is preserved,
credentials are synthetic, config/auth paths are disposable, and no network,
real build or live launcher runs. Eleven executable cases cover unset, empty,
partial, spaces, tab/newline-only and valid credentials, both loopback bind
families and refused nonloopback auth-off. Existing seven PATH checks and
smoke/gauntlet assertions remain unchanged.

Baseline on Bash 3.2.57: two failures, tab/newline-only credentials reached
build/launch. Its unset/partial cases already displayed the intended message.
Baseline on installed Bash 5.3.20: five failures, additionally unset/user-only/
password-only cases aborted with nounset instead of that message. Repaired
fixtures passed all eleven cases on both installed shells. Both shell syntax
checks and git diff --check passed. This narrow shell verification ran without
Rust builds while the host was busy. Surface AGENTS.md and the existing scripts
index now document the preflight fixtures; no child index structure changed.

Pending factory history recorded with this substantive repair: PR #336 merged
externally as 9219f4cad9d8f0dd3f5daa8504a3b71b2017d11a at 03:10:45 UTC and
PR #338 as d3e2a902cb257b11f68073e7b91f1b7ec4a92580 at 03:20:08 UTC, with
required source builds passing but no root approval or deployment claim.
Independent PR #339 review 6144408484 confirmed its known targeted-test failure
despite Build Ocean passing; that implementation remains with its external owner.

This commit is local implementation and validation only. Root retains release
ownership after handoff; independent final-head review, required builds and
issue #54 approval remain separate gates. No merge, deployment or live
acceptance is claimed. Existing event files and legacy events.md are untouched.

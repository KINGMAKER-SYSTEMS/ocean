time: [03:05 EST] [2026-12-03]
agent: [ocean-glm (Ocean glm/glm-5.4) on local, factory run ocean-341-71dc4b attempt 3]
worktree: [codex/issue340-observatory-body @ b1a439ee]
type: [bug fix] [review correction]
area: [surface proxy] [devlog]

# Reject incomplete Observatory response bodies, with the receipt returned to a dated event file (#340 / #341)

Codex review of PR #341 flagged the 15-line append to the root `events.md` as a
P1 violation. The finding is correct. The append was written on 2026-12-02
03:36 UTC under the then-current AGENTS.md contract, which made `events.md` the
single append-only ledger and forbade new dated files; it replaced the
PR-added `events/2026-12-02-0347-issue340-observatory-body.md`. Canonical main
has since inverted that rule in #334 (f9a50b41), and this branch merged main
before that review, so the live contract applies to this commit: record work in
one new `events/YYYY-MM-DD-HHMM-<branch-slug>.md` file, and never edit, append
to or delete `events.md` or any existing event entry.

Resolution: `events.md` is restored byte-for-byte to its parent contents (the
main-side merge parent 59d01b52; identical to the current origin/main ledger,
3162 lines, verified with `git diff --quiet origin/main -- events.md`). This
file is the one dated entry the contract requires. It carries the receipt that
was in the removed append, so the original work and its validation stay
recorded. No proxy source, test, lock file or Surface devlog changed in this
repair; nothing here was pushed, merged, deployed or live-accepted.

## Original work (Codex, a11a55586860596cb2e1aadad865dc87fe9d2cd3)

Issue #340 repairs the Observatory snapshot/replay path omitted by #278.
PR #337 merged externally at 2026-12-02 03:40:40 UTC (final head
072fcd6a367ec6c0c45a52ccec1fab15fd587f48, merge
bb0a5aac55bfee4589be10f41e3dcf6dd59caca8) while its independently reported
body-read finding remained present. The completed #278 worker retained its
checkout; this follow-up used a new factory-owned Mac mini worktree.

Buffered Observatory replies now use the shared read_daemon_body helper.
A truncated or timed-out body returns the fixed 502 daemon unreachable response
before copying upstream status or cursor/cache headers. Complete replies retain
their status, bytes and allowed headers; the events stream remains unbuffered.

Original validation: newly added authenticated-router fixtures with disposable
synthetic observer tokens failed on unchanged production main for both
premature EOF and timeout after headers. Their complete-response and open-stream
cases passed. After the repair, cargo test --locked -p ocean-surface-proxy
passed all 80 tests, including the existing observer-token/resume fixture.
Package cargo fmt --check and git diff --check passed. No live services or
credentials were used. The Surface devlog names the buffered Observatory
contract; no child index changed.

Independent source review ACK: a11a55586860596cb2e1aadad865dc87fe9d2cd3.
This is local implementation and validation only. Independent final-head
review, required hosted builds and the issue #54 approval gate remain separate.
No merge, deployment or live acceptance is claimed.

## Validation of this correction

- `git diff --quiet origin/main -- events.md`: identical, so the frozen ledger
  carries no PR change.
- The only path difference against the merge parent is this new dated file:
  `git diff --stat origin/main -- events.md` is empty and
  `events/2026-12-03-0305-issue340-observatory-body.md` is the new entry.
- `cd apps/ocean-surface && rustup run 1.97.0 cargo test --locked -p ocean-surface-proxy`
  (CI's Rust pin): test result: ok. 80 passed; 0 failed. Includes the four
  `tests::daemon_body::observatory_*` fixtures. Proxy source and tests are
  unchanged by this repair, so `cargo fmt --check` and clippy results are
  unaffected.
- `git diff --check`: passed.

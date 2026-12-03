_________________________________________________________________________________

time: [03:32 EST] [12-02-26] (2026-12-02 08:32 UTC)
agent: [Codex] [PR228 recovery builder]
worktree: [codex/pr228-recovery]
type: [handoff], [refactor]: public PR #228 conflict recovery
area: [backend], [testing]: plugin frame boundaries

Re-read public PR #228 at frozen head
576986a34a82a39af91dc51acdd043de9a59ee07, then merged freshly fetched canonical
main a7e751a92e2e620d5770efa7a01be0e6f352beba in an isolated factory worktree.
The sole merge conflict was the crates/AGENTS.md Work Guidance insertion.
Resolution preserves the plugin 16 MiB frame contract alongside main's CLI
base-URL and heartbeat replay contracts. Plugin transport source and tests are
byte-identical to the prior frozen PR head; all canonical main source changes
are retained.

This remains defensive extraction hardening and boundary coverage, not a claim
that normal bounded reads had an independently reproduced size-limit bypass.
Exact-limit newline/EOF acceptance, oversized newline/EOF refusal, and first-
frame independence from trailing buffered bytes retain their previous semantics.

Validation after root handed off the sole compilation lane, CARGO_BUILD_JOBS=1,
using the confirmed idle PR342 target:
- cargo build --locked -p ocean-plugin --example ocean-example-plugin: passed.
- cargo test --locked -p ocean-plugin: 32 passed (21 unit, 3 example integration,
  8 plugin integration); no ignored tests.
- Changed-file rustfmt --edition 2021 --check and net git diff --check against
  pinned main passed. No unresolved conflict entries remain.
- Programmatic comparison verified both parents' dated event files unchanged,
  legacy events.md equal to canonical main, and plugin transport equal to the
  previous PR head. Before this entry, the net change against main was exactly
  the original PR's source, owning-guide addition and historical dated event.
- Logs: /tmp/ocean-pr228-example.log and /tmp/ocean-pr228-tests.log.
- At validation start Mini capacity was 47 GiB free, load 31.52; only the scoped
  jobs1 lane ran. Tests use finite local plugin fixtures, not paid providers or
  live daemon state. Process HOME and credential/config paths were unchanged.

Devlog pass: resolved nearest owning crates/AGENTS.md by retaining both contracts.
Parent guides and child indexes remain unchanged because scope and structure did
not change. Existing events and legacy events.md were not edited; this new
immutable canonical entry follows the user's explicit event contract.

This is local merge preparation and validation. Independent exact-head review,
required hosted builds and explicit maintainer approval holds still apply.
No push, merge to canonical main, deployment or live verification is claimed.
Root receives exclusive release custody after the frozen merge-head handoff.
_________________________________________________________________________________

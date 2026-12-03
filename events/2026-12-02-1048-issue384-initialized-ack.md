time: [05:48] [12-02-26] America/New_York; 2026-12-02T10:48Z
agent: [Codex] [issue345_builder]
worktree: [codex/issue384-initialized-ack]
type: [bug report] [handoff]
area: [backend] [testing]

Issue384, parent claim7342871991. Pinned canonical base
691c65496e2b1cd2515d5e022167e595139c4218 in a new isolated worktree.
Runtime loopback baseline reproduced both source findings: initialize completed
while the required initialized POST was held, and returned success when its POST
received502. The corrected baseline retains a client Arc so dropping a finished
task cannot abort the notification before the rejection fixture observes it.
The first fixture attempt exposed that fixture lifetime race; it is not the
final rejection evidence.

Added a default Transport::send_with_ack completion seam using the existing
notification oneshot. Synchronous transports acknowledge the send result and
still return original errors. HTTP transfers that sender into its existing
tracked, bounded POST task; the I/O loop remains free to route independent
requests and SSE. No dependencies or runtime configuration change.
Normal request background POST handling, request-local errors, immediate
completed SSE delivery, byte caps, session handling and cancellation remain.
Frozen PR240 and226 were not edited or imported.

Validation:
- Main production plus corrected fixtures: cargo test --locked -p ocean-mcp
  --lib http_initialized_:2 failed with explicit premature-success/rejected-POST
  assertions; exit101. /tmp/ocean-issue384-baseline-retained.log.
- Candidate: cargo test --locked -p ocean-mcp:60 passed (39 library,10 binary,
  9 client integration,2 server integration), zero failed/ignored; exit0.
  /tmp/ocean-issue384-final-tests.log.
- Seven new tests cover held acceptance before sequential tools/list,502
  rejection, POST deadline, independent request progress while acceptance waits,
  last-client drop closing the held POST socket, close/drop releasing the ACK,
  and default transport preserving both ACK error and returned send error.
  Existing concurrency, immediate SSE, request-local timeout and drop checks pass.
- CARGO_BUILD_JOBS=1; root-granted idle PR342 target. Absolute absent synthetic
  OCEAN_AUTH_FILE, OCEAN_CODEX_AUTH_FILE, OCEAN_CONFIG_DIR and XDG_CONFIG_HOME;
  cleared proxy variables, process HOME unchanged. Loopback fixtures only.
- Changed-file rustfmt and git diff --check passed.
- Devlog pass updated the MCP owning guide's completion and cancellation
  contracts. Parent guides/indexes remain unchanged: no scope or layout change.
  Existing history and legacy events.md are untouched.

Limit: cancelling initialize while retaining another client reference leaves
the individual POST running until its existing deadline/completion; this change
does not add per-caller cancellation. Dropping the last client or transport does
abort the tracked POST, as tested. Issue239 and returned transport-error cleanup
owned by frozen PR240 remain separate.

Root resumes exclusive release custody after handoff. Independent exact-head
review, real required builds and explicit approval holds remain necessary.
No push, PR mutation, merge, deployment or live acceptance.

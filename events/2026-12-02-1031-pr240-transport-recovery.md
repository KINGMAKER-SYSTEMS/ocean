time: [05:31] [12-02-26] America/New_York; 2026-12-02T10:31Z
agent: [Codex] [issue345_builder]
worktree: [codex/pr240-recovery]
type: [handoff] [review]
area: [backend] [testing]

Recovered actual PR240 conflict from frozen
42ea65e44104a12723bc4d650ef5c1d5681ef435 onto pinned canonical main
691c65496e2b1cd2515d5e022167e595139c4218 in a new isolated worktree.
Issue238 retains value: current main still logs returned send errors and leaves
request waiters pending, while terminal cleanup can block. Reconciled the client
to keep main's send_with_timeout deadline forwarding and PR240's terminal error
diagnostics, closed admission, pending-drain-before-cleanup, queued-line discard,
and one-second cleanup bound.

Preserved main transport.rs byte-for-byte: background HTTP POST failures remain
request-local, successful completed SSE events arrive before EOF, and POST
deadlines/close/drop cancellation remain. Updated the old PR240 HTTP fixture
expectation to verify a healthy request after 502 instead of terminal closure.
Issue384 initialized-notification completion and issue239 long unfinished SSE
latency remain separate and unresolved by this change. The historical PR240
event describes its original pre-383 semantics and remains immutable.

Verification:
- Main691c6549 production with candidate tests: focused
  send_failure_drains_queued_and_cancelled_waiters_before_cleanup failed at the
  3-second outer request deadline (exit101), reproducing the retained defect.
  Only the pure diagnostic helper was supplied for test compilation.
- Restored candidate: CARGO_BUILD_JOBS=1 and shared idle PR342 target,
  cargo test --locked -p ocean-mcp: 58 passed (37 library,10 binary,9 client
  integration,2 server integration), zero failed/ignored; exit0.
- Loopback fixtures used absent synthetic OCEAN_CONFIG_DIR/OCEAN_AUTH_FILE/
  XDG_CONFIG_HOME paths and cleared proxy variables; process HOME unchanged.
  No live provider, daemon mutation or production credential use.
- Logs /tmp/ocean-pr240-recovery-baseline.log and
  /tmp/ocean-pr240-recovery-tests.log.
- Changed client.rs rustfmt check and net diff against pinned main check pass.
- All92 main and93 prior-head dated events preserve their bytes. Main legacy
  events.md, scratch receipt, and transport.rs remain byte-identical.
- Devlog pass updates MCP's terminal-vs-request-local contract. Parent guides and
  indexes unchanged: no crate ownership, structure or build-contract change.

Coordinated root receipts supplied before freeze (not actions by this builder):
- Issue55 reopened with factory:skip after docs-only PR389 prematurely closed it:
  live health revision8a081d92 differs from main691c6549 and issue90 remains OPEN.
  Root evidence: issue comment7342544280, PR389 review6149029770. No install.
- Issues321/327/332 received factory:skip with readback to protect existing frozen
  PR322/330/334 from queued duplicate dispatch; root comments7342511689,
  7342512946 and7342514316.

Local recovery only. Root resumes exclusive release custody after handoff.
Fresh independent exact-head review, required builds, and explicit approval
holds remain necessary. No push, upstream merge, deployment or live acceptance.

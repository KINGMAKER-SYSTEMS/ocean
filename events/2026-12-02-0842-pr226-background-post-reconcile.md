time: [03:42] [12-02-26] America/New_York; 2026-12-02T08:42Z
agent: [Codex] [issue345_builder]
worktree: [codex/pr226-recovery]
type: [handoff]
area: [backend] [testing]

PR226 required another actual conflict reconciliation after PR383 merged.
Pinned main: 38ffd161137217d746cd5888b7a0b871693f98f4.
Prior reviewed PR226 head: 0bea97e9eb4357c07557c3d0d59125091b01e6d7.
Resolved only the MCP transport and owning guide conflicts, retaining the new
tracked background POST lifecycle, caller deadline, request-id error routing,
and close/drop cancellation. Main client.rs remains byte-identical.

PR383 intentionally superseded the atomic SSE queue contract described in
events/2026-12-02-0831-pr226-main-bounds-reconcile.md. That historical entry is
unchanged. Complete SSE events now remain deliverable before EOF; a later
stream error cannot retract an event already delivered. Preserve this current
main contract and its before-EOF acceptance test, with total-body and event
bounds intact. PR226 adds strict JSON/error-body UTF-8 and preserves HTTP status
when error-body length, decoding or reads fail. Its synthetic reply tests now
await HttpPoster processing, since HTTP send acknowledges background submission.

Verification:
- CARGO_BUILD_JOBS=1 CARGO_TARGET_DIR=/Users/risingtidesdev/dev/ocean-factory-pr342-recovery-dec2/platform/ocean-os/target cargo test --locked -p ocean-mcp:
  58 passed (37 library, 10 server-bin, 9 client integration, 2 server integration);
  zero failures and zero ignored. No paid provider or live daemon activity.
- Log: /tmp/ocean-pr226-383-tests.log. The shell wrapper failed assigning zsh's
  readonly status variable after Cargo finished; all suites and doc-tests have
  complete successful result lines. This wrapper error is not a test failure.
- rustfmt --edition 2021 --check on changed transport.rs and git diff against
  pinned main --check passed.
- All 92 main and 94 prior-head dated events preserve their bytes. Legacy
  events.md, main scratch receipt, and main client.rs preserve exact main bytes.
- Devlog pass: MCP guide documents strict decoding/status preservation while
  retaining main's streaming contract. Parent guides/indexes remain unchanged:
  no ownership, layout, build or crate-boundary change.

Separate PR383 notification completion issue384 (source HOLD6147277604) remains
outside PR226:
HTTP notification failures are logged after send acknowledged submission, so
initialized notification completion does not gate subsequent client requests.
Frozen PR240's send-error handling alone does not repair that asynchronous
completion gap. No claim of fixing that independent issue.

Local conflict recovery and fixture verification only. Independent exact-head
review, required hosted builds, and explicit approval holds remain with the
release owner. No push, upstream merge, installation, or live verification.

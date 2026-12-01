# Multiplayer Phase 1 report

Branch: `multiplayer-phase1`. Implementation head before this report:
`5f559a2c` (the report commit follows it). No pull request was opened. Nothing
was installed to or restarted from the user's Ocean installation.

## Status

Phase 1 remains **incomplete**. This branch is not ready for two-person
acceptance or production execution. The implemented paths have local test
coverage; there has been no live two-machine room, Cursor job, cross-node
factory job, or canary merge.

## Implemented

- Reconciled `876ea495` by retaining the existing `ocean-factory` crate and
  store schema and adding one `/v1/rooms/persistent/{key}/work` route. The
  cloud-agent commit's forgeable node header and caller-asserted finish/merge
  claims were not used. The route uses socket-derived Tailscale identity,
  exact operator `factory.toml` room/repo/harness policy, and transactional
  human-roster admission; retries bind to the original message and job.
- The direct tailnet room listener now permits an ordering-node transcript and
  roster snapshot whose membership check and read share a SQLite transaction.
  Explicit configuration starts replica bootstrap and periodic ordered sync;
  local enrollment files are reloaded for each admission, with missing or
  malformed files failing closed. Replica responses have a 64 MiB bound.
- Factory state transitions append board events in the same transaction. The
  daemon and TUI reject factory-card envelopes unless attributed to the
  `ocean-factory` Bot. Job result summaries are visible to room members as
  bounded board comments.
- Added a pinned local Cursor SDK TypeScript sidecar, including a missing-key
  skip, and descriptor-oriented Claude/Codex invocation and parsing protocols.
  None is wired to production execution. The existing dispatcher and checkout
  foundations remain available.
- Added an unwired canary gate that verifies required checks for an observed
  commit and can fast-forward the configured base using an expected-old-base
  Git lease. It fails closed on unverified policy and needs a credential that
  cannot bypass server protections. It does not guard against a PR head change
  after observation; GitHub protection must enforce current policy at push.

## Remaining gaps

1. Replica local reads, mutations and SSE stay denied because cached roster
   data does not prove fresh authority. Replica-originated message/work intake
   and authenticated legacy room operations are not activated. Ordering-node
   legacy scoped reads still have a membership/read race. Revocations do not
   cancel requests already admitted.
2. The outbound transport checks Tailscale WhoIs before connecting, rather
   than binding identity to the established TCP connection; an address
   reassignment between those operations is not fenced. Response bounds are
   per request, not a global concurrency budget.
3. No production dispatcher loop, authenticated cross-node worker protocol,
   capacity discovery, in-process Ocean turn, or confined worker implementation
   is wired. Same-UID subprocesses could read host credentials even with a
   cleared environment. Cursor, Claude and Codex cannot safely run as factory
   jobs until the checkout identity and worker credential boundaries are real.
   Uncertain jobs must not be replayed automatically.
4. The canary gate is not connected to dispatch and has not performed a live
   merge. It relies on server-side protections and non-bypass credentials; it
   must not be represented as a PR-head compare-and-swap.
5. Board comments expose the returned job summary to the room, so worker
   isolation and result-content handling need review before execution is enabled.
   No rendered Surface or two-machine acceptance has been performed.

For the next execution slice, the existing `AgentRuntime::prompt` seam is not
itself a checkout sandbox: current file tools accept absolute and parent paths,
and Bash runs as the daemon user. The descriptor-based, no-follow room-resource
readers are a starting point for checkout-scoped tools; writable execution also
needs a restricted command executor and explicit non-bypass policy. Replica
reads need an ordering-node-authorized response for each request and a verified
binding between the connection and the ordering identity. SSE must repeat that
authorization and stop on denial. Replica submissions need durable client
event IDs and confirmation, including an explicit factory-intake path.

## Rehearsal and acceptance

From the repository root:

```sh
platform/ocean-os/docs/multiplayer-phase1-rehearsal.sh
```

This runs fake-peer replication and dispatch tests and a disposable local Git
CAS fixture. It is not a two-daemon demo. The configuration examples, full
acceptance procedure, and explicit blockers are in
[the acceptance guide](platform/ocean-os/docs/MULTIPLAYER_OCEAN_ACCEPTANCE.md).
Tailscale is running on this machine, but a second authorized daemon and
person were not available or exercised. No proxy or Tailscale Serve should be
placed in front of the room listener.

## Validation

- `cargo build` from `platform/ocean-os`: passed.
- `cargo test -p ocean-daemon -p ocean-store -p ocean-factory -- --test-threads=1`:
  passed (1,096 daemon, 319 store, and 15 factory unit tests, plus empty
  platform-specific/doc-test suites). An earlier run found a stale route-count
  assertion; it was corrected and the full suite rerun successfully.
- `cargo test -p ocean-surface-ui` from `apps/ocean-surface`: passed (1,111
  unit tests and all integration suites). The package is in Surface's separate
  workspace, not the Ocean OS workspace.
- Cursor sidecar: `npm test` (4 tests) and `npm run typecheck` passed, without
  a provider call. The offline rehearsal passed (1 replication, 2 dispatch,
  8 merge-gate tests, including a disposable Git remote).
- `cargo xtask docs-check`: passed (32 packages, 169 active Markdown files,
  207 links) with installed SDK dependencies present. The checker now ignores
  generated `node_modules` trees; a regression test covers that behavior.
- `cargo check -p ocean-tui` and `cargo build -p ocean-tui --release` passed;
  the focused factory-card spoofing regression also passed. No binary was installed.

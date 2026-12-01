# Multiplayer Phase 1 report

Branch: `multiplayer-phase1`

Pushed head: `7267c5cd1f6827a12f4bdba918bf529cb0b72fd0` (verified against
`origin/multiplayer-phase1`). No pull request was opened. This report records the state after the first phase 1 implementation pass.

## Status

Phase 1 is **not complete** and is not ready for a two-machine acceptance run.
The changes in this branch are development foundations, not a deployed or
live-verified multiplayer system. No installed Ocean binaries were changed.

## Implemented foundations

- Room HTTP admission resolves a socket peer through a Tailscale LocalAPI
  provider and explicit node/user/member enrollment; tests inject a fake
  provider. Local clients require explicit opt-in. Human posts use the
  authenticated member. Several legacy room operations remain denied.
- Store-backed factory jobs and attempts support atomic human-message intake,
  claims, and uncertain-result retention. Placement and cross-node dispatch
  have fake-transport tests; no production dispatcher is running.
- An opt-in Tailscale room-only listener permits authenticated ordered
  submission; remote reads remain disabled. Ordered transcript primitives, a
  replica write fence, durable outbox and a single-step sync engine are present.
  Replica bootstrap and the outbound engine are not activated.
- Surface can render the existing transcript-backed board in the room drawer.
  Factory jobs do not yet generate its card events.
- A credential-clean public GitHub checkout primitive is present but not hosted
  or live-tested. A CI policy evaluator checks the observed head and required
  checks. Actual GitHub merging is disabled because the configured base cannot be atomically
  guarded along with the head using the current command path.

## Two-node demo

There is currently **no safe two-node demo command**. The general daemon
refuses non-loopback binds because its other routes lack network caller auth.
The room-only listener accepts submissions but cannot serve remote reads.
Do not expose its loopback listener through a reverse proxy or Tailscale Serve:
that would erase the caller's peer identity. Safe remote reads, roster
replication/revocation freshness, authenticated provisioning,
and startup wiring are required before either coworker can safely sync a room.
For isolated component exercises without a tailnet, run from
`platform/ocean-os`:

```sh
cargo test -p ocean-daemon tailnet::tests
cargo test -p ocean-daemon room_replication::
cargo test -p ocean-store room_replication::
cargo test -p ocean-factory
```

These are component tests, not a two-daemon product demo.

## Validation

- `cargo build -p ocean-daemon -p ocean-store -p ocean-factory`: passed.
- `cargo test -p ocean-daemon -p ocean-store -p ocean-factory -- --test-threads=1`:
  passed, with 1,090 daemon, 317 store and 10 factory tests.
- Surface: `cargo build -p ocean-surface-ui`, `cargo test -p ocean-surface-ui`
  (1,111 unit tests plus integration suites), and `trunk build` passed.
- `cargo xtask docs-check` and `git diff --check`: passed.

A real tailnet, a Cursor SDK run, a live canary, and rendered Surface
acceptance have not been exercised.

## Remaining gaps

1. Safe remote reads, authenticated peer discovery, provisioning, durable
   sync startup, roster changes and revocation fencing.
2. Host the factory in the daemon; enforce room/repository/harness policy and
   wire atomic human intake, capacity advertisements, execution and results.
3. Integrate and live-test public checkout, and provide credential-isolated
   in-process Ocean, Cursor SDK, Claude and Codex harnesses; current external
   adapters fail closed.
4. Produce board events and results for factory jobs, and verify both surfaces.
5. Supply a merge mechanism and policy that safely preserves green required CI
   on the observed head and configured base, then run the canary.
6. Reconcile legacy room operations with tailnet membership. Scoped reads
   have a roster-check/read race. Local direct-client opt-in is incompatible
   with loopback proxies.
7. Run the specified two-person, two-machine end-to-end acceptance scenario.

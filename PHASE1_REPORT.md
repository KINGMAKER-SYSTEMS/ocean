# Multiplayer Phase 1 report

Branch: `multiplayer-phase1`. Implementation and acceptance-smoke head:
`5f7d43d6`; this report and the acceptance-guide update follow that commit.
No pull request was opened. No installed Ocean binary or supervised daemon
was replaced or restarted.

## Status

Phase 1 is **incomplete**. The candidate is not ready for multiplayer
acceptance or production factory execution. In particular, remote room access
and replication are deliberately denied, and no production worker or merge
gate is hosted. The work below is not a substitute for the Phase 1 definition
of done in `platform/ocean-os/docs/MULTIPLAYER_OCEAN.md`.

## Implemented and tested

- Remote authorization fails closed because LocalAPI WhoIs resolves the current
  address mapping and does not prove which node key authenticated an already
  established TCP flow. The outbound transport connects first, checks that
  socket's peer and sends no HTTP request unless its provider proves the
  stronger binding. On this Mac the daemon can use the official Tailscale CLI
  to reach the GUI LocalAPI without logging its local authentication token.
- A durable replica work outbox and synchronization primitives have fake-peer
  tests for exact retries after lost replies, forged receipts, revocation and
  restart. New records bind the node key, Tailscale user ID and room member;
  legacy records without a principal fail closed. Ordering-side type receipts
  and local tombstones reject conflicting reuse. Closed-room cuts remove the
  replica records transactionally. These primitives do not open replica reads,
  mutations, SSE or client intake.
- The unhosted serial dispatcher skips unavailable capacity, cools down
  definitive unavailable results, preserves uncertain running claims, and
  keeps processing other work after an oversized result. Checkout retains
  directory descriptors and checks reservation identity; the offline macOS
  Seatbelt fixture tests filesystem, descriptor and network denials. None of
  these is a production worker or a proven race-safe sandbox launcher. Stored
  worker summaries are limited to 16 KiB.
- The unhosted canary gate pins separate push and policy-inspection identities,
  checks the expected head and base lease, and has a standalone exact-head,
  app-bound CI evidence verifier with fake-service tests. The real GitHub
  runner refuses merges until check provenance and the push credential's
  inability to forge required checks are proved. It is not wired to dispatch.

## Remaining Phase 1 work and blockers

1. **Connection-bound authorization and fresh access:** implement a verified
   authenticated flow binding, replica reads/mutations/SSE and intake, and a
   shared authority fence that makes node enrollment and factory-policy
   revocations effective through the commit. Current file-based checks can race
   an admitted transaction. The signed Tailscale identity-token endpoint
   returned HTTP 503, `not enabled for tailnet`; no token was returned. A
   nonce-bound token/TLS design is a possible direction, but token availability,
   claims, channel binding and interoperability have not been verified here.
2. **Replica recovery and ordering:** mixed pending message/work batches are
   held because the old queues do not share an order. Definitive rejection
   versus uncertain delivery needs a durable recovery protocol. Completed
   tombstones deduplicate but cannot return the original authoritative
   sequence/job receipt. Old records without typed or principal receipts need
   explicit recovery. The experimental `/work` request requires
   `expected_member` and `expected_user_id`; any external caller must update.
3. **Production dispatch and execution:** daemon hosting, authenticated
   worker protocol, capacity discovery, in-process Ocean turns, and real
   Claude, Codex and Cursor execution remain unwired. A race-safe checkout
   launcher, full inherited-descriptor and process isolation, explicit provider
   credential custody, network/IPC rules, response bounds before deserialization
   and room-visible result policy are still needed. Existing same-UID isolation
   has not been proved. Uncertain jobs must remain held and not be replayed.
4. **Protected hosted canary:** configure a separately provisioned non-bypass
   push identity and read-only policy inspector, an authenticated exact-head
   evidence adapter, and server policy that enforces the intended checks at
   push time. The available GitHub login is the repository owner and is not
   evidence of a non-bypass factory credential. The code has no actual factory
   job receipt or verified hosted policy; the real GitHub gate remains closed.
5. **Two-node acceptance:** build and run a separate candidate daemon on a
   second owner-controlled machine with adequate free space, once the identity
   and execution paths above are ready. Exercise both submissions, shared
   ordered room, cross-node execution, immediate revocation including restart,
   and the protected canary. The private Python factory has not been retired.

## Acceptance and canary evidence

`smaths-server` (`100.90.205.60`) did not respond to the Tailscale SSH attempt.
`smaths-air` (`100.69.141.9`) was reachable with its already verified SSH host
key, but its writable data volume had about 111 MiB free, insufficient for a
separate source build. The Tailscale SSH wrapper itself lacked an advertised
host key, so the verified system SSH connection was used. No remote daemon was
installed or started.

On the mini, two candidate daemons from `5f7d43d6` ran simultaneously with
separate temporary configuration, room and title databases, loopback HTTP
ports and room listeners. Both health endpoints returned 200. Unenrolled local
room requests returned 401, and a direct request from the Air returned 401.
The two owned child processes were stopped after checking their PID, parent and
working directory. Both daemons shared the mini's Tailscale identity; this
proves startup and denial only, not a two-node shared room, dispatch, revocation
freshness or acceptance. The recorded state and logs remain under the ignored
`platform/ocean-os/target/multiplayer-smoke-xkzn5s55/` directory.

A disposable local bare Git remote with a test hook requiring `build` advanced
base `1813be5625f81b6e3cc5812f22121c8e7aa89109` to head
`4fea0efe3e3cd511d32ba976851c2fb3802e1d15`; a stale expected-base lease and
unchecked head `168efd7e35fd0c690522f18b7cbba2a50db362d7` were rejected. The
resulting local ref was the green head. This was a local hook fixture, not a
hosted protected-repository canary, and it produced no factory job receipt.

## Validation

- From `platform/ocean-os`, `cargo build` passed on `5f7d43d6`.
- `cargo test -p ocean-daemon -p ocean-store -p ocean-factory -- --test-threads=1`
  passed on `5f7d43d6`: 1,100 daemon, 323 store and 27 factory tests, plus
  platform/doc-test suites. The run used separate temporary auth-file paths.
- A prior full run under high system load failed eight daemon tests that waited
  for fake turns or session writes; 1,092 passed. All eight subsequently
  passed individually. Timing contention is plausible, not a proven root cause;
  the later full run above passed.
- `cargo test -p ocean-surface-ui` from `apps/ocean-surface` passed: 1,111 unit
  tests and all integration suites. Cursor sidecar `npm test` passed four tests
  and `npm run typecheck` passed without a provider call.
- `cargo xtask docs-check` passed: 32 packages, 169 active Markdown files and
  207 local links. The documented component rehearsal passed its replication,
  dispatch and merge-gate test groups; it is not two-node acceptance. No hosted
  deployment, live model call, Cursor job or real factory execution was
  performed.

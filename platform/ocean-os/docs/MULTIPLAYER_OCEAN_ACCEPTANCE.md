# Multiplayer Phase 1 acceptance and rehearsal

Phase 1 is **not accepted**. The direct ordering-node mTLS path is narrower
than the shared-room and hosted-factory acceptance below. Current behavior and
remaining work are recorded in [the design](MULTIPLAYER_OCEAN.md) and the
repository-root `PHASE1_REPORT.md`.

## Offline rehearsal

From the repository root:

```sh
platform/ocean-os/docs/multiplayer-phase1-rehearsal.sh
```

This exercises fake-peer ordered replication and uncertain delivery, plus the
CI gate and a disposable Git remote with lease rejection. It does not start two
daemons or establish peer identity, production confinement, cross-node
execution, or hosted protection. The daemon mTLS and native-client tests use
controlled fixtures; their passing is not a two-machine acceptance run.

## Earlier denial smoke

On 2026-12-02, two isolated candidate daemons on one mini started with separate
configuration and databases. Both health checks passed; unenrolled local and
remote requests were denied. They shared a Tailscale node identity, did not
share a room, and did not prove replication, revocation, dispatch, or harness
execution. The LocalAPI identity-token endpoint returned 503 because the
service was not enabled; WhoIs alone only reports the current address mapping.
The smoke predates the direct mTLS route and must not be read as its acceptance.

A local disposable bare Git remote advanced base
`1813be5625f81b6e3cc5812f22121c8e7aa89109` to head
`4fea0efe3e3cd511d32ba976851c2fb3802e1d15`; a stale lease and an unchecked
head were rejected by the fixture. This was not a hosted-protection test or a
factory job receipt.

## 2026-12-02 same-host run

A later isolated run used two candidate daemons on the mini with separate Room
and title databases, test configurations and certificate identities. Both
health checks returned 200. With the daemons stopped, the supported store API
seeded A's actual ordering room with two human members and two transcript
markers. A then accepted a fresh B certificate enrollment. Enrolled A and an
unenrolled certificate were each denied with 401 for room open, transcript,
SSE and message submission from the mini's own Tailscale address. The two
markers remained unchanged. This is evidence of the self-source fence, not a
successful authenticated room request.

A's operator revoked the fresh B certificate, restarted A, and received 409
when attempting to re-enroll that retired certificate. An earlier part of the
same run also denied B's enrolled certificate from the same host before and
after revocation and restart. Because self-source denial already applied, those
responses do not prove revocation of a previously authorized read, write or
stream. B did not synchronize the seeded room. The run did not prove a shared
room, cross-node dispatch, worker execution, or the hosted canary. It stopped
only the candidate daemon processes it started.

At the time of the run the owner's server was offline, while the owner's Air
was unavailable through the existing SSH authentication and verified host-key
paths. No host-key or authentication checks were weakened. The local,
uncommitted evidence is `platform/ocean-os/target/phase1-acceptance-20261202/run4/evidence.json`
and `platform/ocean-os/target/phase1-acceptance-20261202/run4/room-evidence.json`;
`target/` artifacts are not durable repository records.

## Current access and recovery boundaries

The ordering daemon can admit its explicit direct mTLS route allowlist for an
enrolled certificate with a current room roster binding and exclusive
supported-writer store ownership. The direct CLI supports ordering-room open,
transcript, SSE, receipt, message, explicit cancellation and work intake. The
native Surface main window can read its configured ordering room over the same
typed direct transport; its direct message submission is disabled until
trigger consumption is production-ready. This is not access through a replica.

The replica sync primitives preserve the commit order of new interleaved
message/work outboxes, original accepted receipts and exact policy rejection or
message cancellation receipts. A historical mixed queue lacking cross-type
ordering remains held. The unregistered replica conduit and durable delivery
obligations do not yet establish a safe general client identity and delivery
fence across distinct nodes. Replica client reads, writes, SSE and recovery
remain closed. Cached roster data or a past sync cannot authorize them.

The serial dispatcher, worker journal, harness adapters, macOS sandbox fixture,
provider broker and no-PR canary gate are unhosted or fail closed. The worker
journal preserves a single-use reservation and original receipt across restart;
that does not authenticate a worker request or prove safe execution. No harness
capacity may be advertised from those fixtures. The no-PR gate checks bounded,
app-bound evidence for an exact head and reserves a durable job receipt before
its expected-old-base CAS; the GitHub runner refuses pushes until credential
and check authority are proved. Server enforcement is required at push because
policy and check status can change after the local recheck.

## Acceptance on two owner-controlled nodes

A complete run remains blocked until replica client access, authenticated
cross-node dispatch and a confined launcher exist. Do not treat a direct
ordering-node client as a replica or enable an unverified transport to perform
this procedure. Record candidate commit, node identities, timestamps, room and
job IDs, sequence/receipt evidence, and the results of each step. Never place a
proxy, Tailscale Serve or Funnel in front of a Room listener.

1. Use two independently controlled, usable machines. Verify their available
   storage and existing access without weakening SSH host-key or authentication
   checks. Build this checkout's candidate on both, with separate test configs,
   Room and title databases, and unique ports. Do not install, replace, restart
   or reuse an existing Ocean service. Bind each Room listener directly to its
   own assigned Tailscale address via `OCEAN_ROOM_BIND`; keep the general
   listener loopback-only. Point `OCEAN_ROOM_TLS_DIR` at that node's test
   `ca.pem`, `node.pem` and owner-only `node.key`.
2. Provision a disposable ordering room, human roster and explicit durable
   certificate-pin/node/user/member enrollment for both identities. Configure
   the ordering role on A, and B's replication target with A's literal address
   and TLS server name. Each outbound connection verifies the CA, name and
   exact enrolled ordering certificate pin; file-based `tailnet.toml` entries
   alone do not create the durable certificate enrollment, roster or room.
   Confirm fresh roster and ordered transcript import after authenticated sync.
3. From each machine, send a unique message through its own daemon's eventual
   replica client path. Verify original authoritative receipts and identical
   ordered messages on both nodes. Test unenrolled denial, then revoke B and
   verify read, write and SSE denial after disconnection and restart. Re-admit
   only with an explicitly enrolled different certificate pin. Revocation waits
   for protected delivery to drain; bytes already emitted cannot be recalled.
4. With an operator-allowed disposable repository and a proven isolated
   launcher, submit work from each side that can run only on the other node.
   Verify the assigned node, single execution, worker and ordering receipts,
   and the same result and board events on both nodes. Lose a response and
   restart; the uncertain claim must remain held rather than replayed. If
   `CURSOR_API_KEY` is unavailable, record the Cursor job as skipped, not passed.
5. For a disposable hosted canary, independently verify the distinct factory
   credential cannot bypass server protection or forge required app-bound
   checks. Record observed base and head object IDs, required contexts and app
   IDs, exact-head green checks, resulting ref and actual factory job receipt.
   Verify a stale expected-base lease is rejected. Do not use an owner login as
   evidence of non-bypass, change protections to force a pass, or open a PR for
   this run. If the separate credential cannot be provisioned, record that
   external blocker and the local evidence separately.

The configuration schema below is illustrative, not a provisioning command or
proof that the acceptance steps succeeded:

```toml
# A: room-replicas.toml
ordering_rooms = ["shared"]
```

```toml
# B: room-replicas.toml
[[rooms]]
key = "shared"
ordering_node = "nodekey:replace-with-ordering-node-key"
address = "100.100.100.100:4781"
tls_server_name = "replace-with-certificate-dns-name"
```

The daemon's file enrollment and the operator-controlled durable certificate
bindings are separate prerequisites. The native Surface direct client reads
its owner-controlled `~/.config/ocean/multiplayer-client.json`; the webview
cannot supply its endpoint or keys. Configure a disposable identity and room,
then verify its displayed data against the direct ordering receipt. A native
client read does not prove replica sync or enable direct message submission.

## If only one machine is usable

Run two candidate daemons with separate configurations, databases, ports and
certificate identities, and record their health and every operation actually
attempted. The normal tailnet listener rejects local-Tailscale sources, and the
Unix Room listener is a fixture rather than a production listener. Two local
daemons therefore cannot stand in for two independently authenticated tailnet
nodes. Use the isolated mTLS and replication fixtures for additional bounded
evidence; do not bypass source checks, relax SSH verification, proxy traffic or
claim those fixtures prove the shared room. Record the remaining two-machine,
worker, revocation and hosted-canary steps above as outstanding.

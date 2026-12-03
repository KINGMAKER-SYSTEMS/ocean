# Multiplayer Phase 1 acceptance and rehearsal

Run the offline component rehearsal from the repository root:

```sh
platform/ocean-os/docs/multiplayer-phase1-rehearsal.sh
```

It exercises fake-peer ordered replication after a lost response, fake-peer
factory placement and uncertain delivery, and the CI gate and a disposable Git
remote with lease rejection. It does not start two daemons or prove real
network identity, provisioning, a harness run, or a canary merge.

## Disposable two-daemon certificate smoke

From the repository root, with Python 3, OpenSSL, Cargo and a running local
Tailscale node:

```sh
PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/docs/test_multiplayer_two_daemon.py
python3 platform/ocean-os/docs/multiplayer-two-daemon.py
# Optional explicit assigned local Tailscale IPv4 and per-daemon health deadline:
python3 platform/ocean-os/docs/multiplayer-two-daemon.py --room-ip 100.64.0.1 --timeout 120
```

The smoke builds `ocean-daemon` from this checkout using `cargo build --locked -p
ocean-daemon`, discovers Cargo's debug target directory, and runs that candidate
only. It never installs binaries, operates launchd, starts factory work or calls
a model. It gives each child a neutral temporary cwd/HOME, a separate config,
room database, title database, provider-auth paths, loopback API port and direct
Tailscale room port. An allowlisted environment excludes ambient provider keys,
proxy settings and live Ocean configuration. `OCEAN_UNSUPERVISED=1` is scoped to
these children; no installed process is stopped. A model ID is selected solely
to satisfy startup; no turn is submitted and no provider credentials are supplied.

A disposable one-day CA signs **two independently generated node keys and
certificates**, with server/client EKUs and the assigned IP SAN. The room listener
loads each node's own `ca.pem`, `node.pem`, and owner-only `node.key` via
`OCEAN_ROOM_TLS_DIR`. The harness checks:

- both candidates remain running together and return `/health` 200;
- both create separate room/title databases and reject unauthenticated loopback
  room reads with 401;
- each room TLS endpoint presents its expected, distinct SHA-256 DER fingerprint,
  validated against the fixture CA and IP SAN before HTTP bytes are sent;
- no-client-certificate requests fail TLS (an HTTP denial alone does not pass);
- cross-certificate requests, including forged forwarded identity headers, still
  receive 401 from the same-machine room guard.

All owned `Popen` children are terminated and reaped on success, failure,
Ctrl-C or SIGTERM; bounded termination escalates to killing only those children.
Temporary state and private keys are deleted afterward. Failures print candidate
log tails before cleanup. Reserved ephemeral sockets are released just before
spawn; a bind race fails the run rather than changing any existing listener.
Regression tests use offline TLS fixtures and disposable subprocesses to cover
wrong-pin rejection before HTTP, missing certificates, environment isolation,
health failure and child cleanup, including SIGTERM.

This adds distinct **certificate identities**, not distinct Tailscale identities
or successful room admission. The current listener rejects local source addresses
and the mini still has one Tailscale identity. No test-only production bypass is
introduced. Positive enrollment, roster authorization and freshness are not proved
by a successful TLS handshake or a local 401. The earlier smoke below predates
this certificate harness and remains historical evidence only.

### Preparing a real second-machine denial probe

Do not require any named second host to be online for the local smoke. Once an
owner-controlled second machine has disk and verified SSH, build the same branch
there in a separate checkout and start a disposable candidate with the same
isolation as above. Its room listener must use its own assigned Tailscale IP,
`OCEAN_ROOM_BIND` and `OCEAN_ROOM_TLS_DIR`. Provision a test CA and independently
generated server/client certificates explicitly, with the server's IP SAN and
both EKUs; keep private keys on their owning machines, mode 0600. The automatic
local smoke deletes its fixture keys, so they are not reusable remote credentials.
Exchange the test CA and expected server DER fingerprint through the operators'
trusted channel. Do not enroll test credentials into a production daemon.

The same probe can target that already-running candidate without building,
starting, installing, restarting or stopping anything remotely:

```sh
python3 platform/ocean-os/docs/multiplayer-two-daemon.py \
  --probe-only 100.64.0.2:14781 \
  --ca /path/to/test-ca.pem --cert /path/to/client.pem --key /path/to/client.key \
  --expected-pin REPLACE_WITH_TRUSTED_64_CHARACTER_SHA256_HEX
```

This verifies a pinned, CA/IP-validated mutual-TLS connection followed by the
current fail-closed 401. It sends only a GET for the disposable `acceptance` room's
replication transcript. It is not SSH orchestration or a positive admission test;
if the protocol later permits that read, update the acceptance assertions rather
than treating any HTTP response as success. Each host's operator owns cleanup of
its separately started candidate.

### Leftover acceptance checklist

- [ ] Real second node: independently controlled Tailscale identity, separate
  certificate/key, enrolled node/user/member bindings, roster and ordering setup;
  two people submit unique messages and see identical ordering on both clients.
- [ ] Prove admitted certificate identity separation and reject a different,
  untrusted, unenrolled or revoked certificate, including attempted identity-header
  spoofing. Local certificate pin checks do not prove authorization.
- [ ] Live replica reads, writes, receipts, SSE/reconnect and restart recovery;
  immediate enrollment, roster and factory-policy revocation through commit and
  delivery boundaries, including existing connections and post-restart access.
- [ ] Hosted worker protocol/capacity and cross-node dispatch in both directions,
  exactly-once/uncertain delivery handling, race-safe checkout isolation and
  room-visible matching job receipts/events.
- [ ] Real Ocean, Claude, Codex and Cursor harness runs with explicit credential
  custody and provider authority; no live execution is exercised here.
- [ ] Hosted disposable canary with non-bypass push identity, independent policy
  inspection, exact-head trusted check provenance and required server protection;
  reject stale base leases and record tested head/base/result refs and job receipts.
- [ ] Separately authorize production wiring and private-factory retirement;
  neither rehearsal nor this smoke completes Phase 1. Do not merge issue #397
  into `main`.

## 2026-12-02 local and tailnet smoke

On `smaths-mini`, two candidate daemons from this checkout ran concurrently
with separate temporary config directories, room and title databases, loopback
HTTP ports, and room listeners on the mini's Tailscale address. Both `/health`
requests returned 200. Unenrolled local room requests returned 401; a direct
room request from `smaths-air` over Tailscale also returned 401. The test
stopped only its own two verified child processes. This proves startup and
denial, not two identities, a shared room, replication, revocation, dispatch,
or a harness run.

`smaths-server` did not respond to Tailscale SSH. `smaths-air` was reachable
with its previously verified SSH host key, but its writable data volume had
about 111 MiB free; no separate source build or daemon was installed there.
The mini's LocalAPI status succeeded through the Tailscale CLI. Its identity
token endpoint returned HTTP 503, saying the service was not enabled for the
tailnet. No token was returned. Remote room admission remains closed because
the available WhoIs lookup cannot prove the TCP flow's node-key identity.

A local disposable bare Git remote with a test hook requiring `build` advanced
base `1813be5625f81b6e3cc5812f22121c8e7aa89109` to head
`4fea0efe3e3cd511d32ba976851c2fb3802e1d15`; a stale expected-base lease and
unchecked head `168efd7e35fd0c690522f18b7cbba2a50db362d7` were rejected.
This is not a hosted-protection test or a factory job receipt. The GitHub
runner currently refuses every merge until check provenance and the push
credential's inability to forge required checks are proved.

Replica work delivery has fake-transport coverage for lost replies, rebinds,
revocation after restart, forged receipts and closed-room retention. New
durable records bind node key, Tailscale user ID and member; old records lacking
that identity fail closed. The experimental ordering-node `/work` request now
requires `expected_member` and `expected_user_id`; any external caller must be
updated. Mixed pending message/work queues are held because their historical
cross-type order cannot be reconstructed. Permanent rejection recovery and
returning a completed job receipt on an exact retry are not implemented. File
enrollment and factory policy changes also need a fence synchronized with the
commit before immediate revocation can be claimed.

## Two-node acceptance procedure

A complete two-person run is **blocked** until connection-bound peer identity,
replica room operations and submissions, and authenticated cross-node factory
execution are wired. Do not
interpret a successful rehearsal or an imported transcript as acceptance. The
actual run must use two independently controlled nodes, two enrolled people,
and a throwaway canary repository; it must not use a reverse proxy or Tailscale
Serve, which would obscure the caller's socket identity.

Once the missing paths are implemented:

1. Build the candidate daemon from this checkout on both machines. Use separate
   test configuration and databases, and bind the room-only listener on each
   node's own Tailscale IP with `OCEAN_ROOM_BIND`. Keep the general listener on
   loopback. Do not replace or restart an installed daemon.
2. Create a disposable room on A, explicitly enroll both node/user/member
   bindings on A, and add both people to its roster. Configure A as the ordering
   node in its `room-replicas.toml`; on B configure the room key, A's node key,
   and A's literal Tailscale address and room listener port. Configure equivalent
   explicit enrollment on B. Check that B identifies A through Tailscale and
   imports the roster and ordered transcript.
3. Send one unique message as each person from their respective nodes. Confirm
   both clients show the same ordered messages, and that an unenrolled node
   cannot read or write. Revoke B and verify reads and writes fail immediately,
   including after disconnection and restart; readmit explicitly before continuing.
4. Configure a disposable permitted repository and harness capacity on B. Have
   A submit one job that can only be placed on B, then confirm the assigned node,
   single execution, result and matching board event on both nodes. Repeat with B
   as submitter. Preserve the uncertain state if a response is lost; do not replay.
5. For the canary, confirm all required checks succeeded on the observed head and
   the base policy enforces those checks without allowing the factory credential
   to bypass protections. Confirm the expected-old-base lease rejects a concurrent
   base update and that only the tested fast-forward commits land. Record both
   observed object IDs, required checks, resulting ref and actual job receipts.

No command currently proves all these steps. Configuration alone does not grant
membership or prove freshness, cross-node dispatch, or safe merge authority.

The opt-in configuration currently understood by the daemons is shown below;
use real node keys, user IDs and Tailscale addresses from the operators' own
environment. Each daemon's `tailnet.toml` must enroll the connecting nodes:

```toml
[[nodes]]
node_key = "nodekey:replace-with-node-key"
user_id = 12345
member_id = "alice"
```

On the ordering node, `room-replicas.toml` contains:

```toml
ordering_rooms = ["shared"]
```

On the other node it contains:

```toml
[[rooms]]
key = "shared"
ordering_node = "nodekey:replace-with-ordering-node-key"
address = "100.100.100.100:4781"
```

These examples only configure the existing primitives. They do not create the
ordering room or roster, activate replica client access, or run factory work.

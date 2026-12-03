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

From the repository root (Python 3.11+, OpenSSL, Rust, and a running local
Tailscale node are required):

```sh
(cd platform/ocean-os && CARGO_BUILD_JOBS=2 cargo build --locked -p ocean-daemon)
PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/docs/test_multiplayer_two_daemon.py
python3 platform/ocean-os/docs/multiplayer-two-daemon.py local --room-ip "$(tailscale ip -4)"
```

Build the current `multiplayer-phase1` candidate, not an installed release. With
a non-default Cargo target directory, pass its candidate executable using
`--daemon /absolute/path/to/ocean-daemon`. The harness never builds, installs,
restarts supervision, discovers existing daemon PIDs, or contacts another node.
It starts exactly two owned children in temporary neutral working directories,
with an allowlisted environment, separate homes/config/room and title databases,
and four ephemeral ports. General HTTP listeners are loopback-only. The existing
room listener rejects loopback binds, so each mTLS listener uses this machine's
assigned Tailscale IP; the daemon validates that IP through LocalAPI. These test
room ports are briefly reachable on the tailnet, with a disposable CA and no
enrollment. No Tailscale settings are changed. Port selection is best-effort;
a competing bind fails the run rather than reusing an installed service. Health
startup has a 90-second deadline. Children are terminated and reaped on success,
failure, Ctrl-C or SIGTERM; temporary logs, databases and private keys are removed.
As with other process cleanup, SIGKILL or machine failure cannot run cleanup.

The smoke asserts on **both** daemons:

- `/health` returns 200 and unauthenticated HTTP room listing returns 401.
- The presented server leaf matches its expected SHA-256 certificate pin;
  the two leaf certificates and private keys are independently generated.
- Missing client certificates cannot obtain an HTTP response from mTLS.
- Presenting the other node's CA-valid client certificate still returns
  `401 room_access_denied`; possessing a CA-signed certificate is not membership.
- Each child created its own room and title database.

This is stronger than the earlier shared-Tailscale-identity smoke, but it is
**not two independently controlled nodes**. Both children still share the host's
Tailscale identity. Local-source rejection can account for the 401 even before
enrollment lookup; the smoke does not prove certificate-to-member admission,
revocation fencing, shared transcript, or replica authority. Offline harness
regression tests additionally check both presented client identities, wrong-pin
rejection before sending HTTP, missing-client-cert rejection and child reaping.
No production networking/identity implementation is modified.

### Ready for an owner-controlled second test machine

Once disk and verified SSH access are available, build the same candidate there
and start it manually in a disposable neutral directory with separate config,
`OCEAN_DB_PATH`, `OCEAN_TITLES_DB_PATH`, loopback `OCEAN_BIND`, its own assigned
`OCEAN_ROOM_BIND`, and `OCEAN_ROOM_TLS_DIR` containing `ca.pem`, `node.pem` and
owner-only `node.key`. Provision a dedicated test CA and distinct server/client
certificates out of band; never use installed production keys. This harness's
local keys are deliberately deleted, not exported or retained for remote use.
Use the remote leaf's independently verified DER SHA-256 pin, not a pin learned
from an untrusted connection:

```sh
python3 platform/ocean-os/docs/multiplayer-two-daemon.py probe \
  --host SECOND_NODE_TAILSCALE_IP --port TEST_ROOM_PORT \
  --server-name TEST_CERTIFICATE_DNS_SAN --ca /test/ca.pem \
  --cert /test/client.pem --key /test/client.key --pin EXPECTED_LEAF_SHA256
```

`probe` makes one direct, hostname-verified, pinned mTLS room request and requires
401 `room_access_denied`; it neither starts nor stops the remote daemon, uses
SSH, enrolls a member, nor runs work. The operator owns remote child cleanup.
Do not use a production room endpoint or reverse proxy. Successful admission
needs the remaining procedure below, not a weakened denial assertion.

### Leftover acceptance checklist

- [ ] Two independently controlled machines and people: candidate builds, verified
  SSH access/free disk, distinct credentials and explicit authoritative enrollment.
- [ ] Positive certificate-to-member room admission and wrong/untrusted identity
  denial on a real remote flow; immediate revocation including stalled streams,
  disconnect and restart. The local smoke's source-denial result is insufficient.
- [ ] Shared ordered transcript, roster, messages from both nodes, replica
  reads/mutations/SSE, lost-response recovery and exact-retry receipts.
- [ ] Authenticated factory execution in both directions, single execution under
  response loss, matching durable job/board receipts and confinement evidence.
- [ ] Live Ocean, Claude, Codex and Cursor harness runs with separately authorized
  provider access; no live harness or paid provider is invoked by this smoke.
- [ ] Hosted throwaway canary with non-bypass push authority, trusted exact-head
  checks and enforced protections, stale-base lease rejection and actual job receipts.
- [ ] Production host wiring and Python factory retirement remain separate work;
  this harness does not authorize installation, deployment or merging to `main`.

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

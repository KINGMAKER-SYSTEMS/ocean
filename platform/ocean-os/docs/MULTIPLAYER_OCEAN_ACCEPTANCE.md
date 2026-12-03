# Multiplayer Phase 1 acceptance and rehearsal

Run the offline component rehearsal from the repository root:

```sh
platform/ocean-os/docs/multiplayer-phase1-rehearsal.sh
```

It exercises fake-peer ordered replication after a lost response, fake-peer
factory placement and uncertain delivery, and the CI gate and a disposable Git
remote with lease rejection. It does not start two daemons or prove real
network identity, provisioning, a harness run, or a canary merge.

## Isolated two-daemon certificate smoke

From the repository root, with Rust, Python 3 and OpenSSL installed:

```sh
python3 platform/ocean-os/docs/multiplayer-two-daemon.py
PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/docs/test_multiplayer_two_daemon.py
```

The driver builds the candidate **test executable** from this checkout with
`cargo test --locked -p ocean-daemon --bin ocean-daemon --no-run`. It starts
exactly two child processes running the real daemon entry point. A `cfg(test)`
hook permits loopback room-listener binds without contacting Tailscale LocalAPI;
production binaries cannot enable this hook. Request source restrictions and
authorization middleware are unchanged, so even a valid peer certificate is
still denied on this same-host listener. This is not an enrollment bypass.

Each child has its own temporary HOME, configuration, room/title databases,
general HTTP port and direct room mTLS port. A disposable one-day CA signs two
different server/client certificates; private keys and the temporary tree are
owner-only. No provider credentials or Ocean settings are inherited; `fake-ok` is selected
only to satisfy startup configuration, and no turn is submitted. The
working directory is neutral, not a repository. No installed binary, service,
remote host, provider, factory job or hosted repository is modified. Completion,
startup failure, Ctrl-C and SIGTERM reap only the driver's owned children and
remove the temporary tree; failure prints candidate logs before removal.
As with any process harness, SIGKILL or host failure cannot run cleanup.

A successful run proves:

- Both candidate daemons are concurrently healthy (`GET /health` returns 200).
- Separate room/title databases exist under separate configuration roots.
- Unauthenticated room requests on both general listeners return 401.
- Both direct TLS listeners present their distinct expected certificate pins
  and accept a TLS handshake using the other candidate's client certificate.
- A wrong expected server pin is rejected before HTTP is sent, and requests
  without a client certificate cannot reach HTTP.
- Valid-certificate same-host room requests still return 401. This is denial
  coverage, **not** proof of certificate enrollment, roster separation, shared
  rooms, ordered replication, revocation freshness or cross-node execution.

Lifecycle regression tests additionally cover distinct port allocation,
cleanup of the first child if the second spawn fails, and leaving an unrelated
process untouched. Ephemeral port allocation has a release/bind race; a collision
fails the run rather than terminating the port owner. Re-run if necessary.

### Read-only second-machine probe

When an owner-controlled second machine has disk, SSH and a separately started
candidate listener, the same driver's probe can verify its enrolled server
certificate without installing, starting or stopping anything remotely:

```sh
python3 platform/ocean-os/docs/multiplayer-two-daemon.py \
  --probe-peer 100.100.100.100:4781 --server-name candidate-b \
  --ca /path/to/test-ca.pem --certificate /path/to/client.pem \
  --key /path/to/client.key --expected-pin REPLACE_WITH_64_HEX_SHA256_OF_SERVER_DER
```

Supply operator-provisioned test credentials and the expected leaf pin through
a trusted channel. Do not reuse the ephemeral local fixture credentials or
production keys. The probe verifies CA, server name and exact certificate pin,
then makes one read-only receipt request for a nonexistent acceptance room/event
and reports the HTTP status. That status alone grants no authority and is not
an acceptance result. Connect directly, without a proxy or Tailscale Serve.

### Leftover acceptance checklist

- [ ] Real second node: build the same candidate revision on a second
  owner-controlled machine with adequate disk and verified SSH, separate state,
  certificates and Tailscale node/user identity; no supervised installation.
- [ ] Provision durable certificate-to-node/user/member enrollment and a shared
  room/roster. Prove correct certificate admission and wrong certificate,
  unenrolled identity and wrong-member rejection on real direct connections.
- [ ] Implement/verify remaining replica client access and downstream delivery
  fencing; submit as both people and compare the authoritative ordered log.
- [ ] Revoke membership/node authority during active traffic, disconnect and
  restart; prove reads/writes and outstanding delivery fail closed immediately.
- [ ] Host authenticated dispatch and prove one execution on the other node
  from each submitter, including uncertain-delivery recovery and matching room
  events/job receipts. Local smoke makes no dispatch call.
- [ ] Run the actual Ocean, Claude, Codex and Cursor harnesses with separately
  authorized credentials, confinement and result evidence; no fake transport
  or model call is evidence of a live harness run.
- [ ] Protected hosted canary: provision non-bypass push and read-only policy
  identities, trusted exact-head checks, enforced server policy and base lease;
  record observed head/base, checks, resulting ref and actual job receipts.
  Local Git hooks and this script do not prove hosted protection.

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

A complete two-person run is **blocked** until replica client access, downstream
revocation delivery fencing, and authenticated cross-node factory execution are
wired. The branch now has a narrow certificate-bound ordering path; the earlier
smoke report predates it. Do not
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
environment. The legacy `tailnet.toml` mapping below alone does not provision durable
certificate-bound enrollment. Direct mTLS ordering admission additionally
requires that durable enrollment and exclusive supported-writer store ownership.
Each daemon's legacy `tailnet.toml` maps connecting nodes as follows:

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

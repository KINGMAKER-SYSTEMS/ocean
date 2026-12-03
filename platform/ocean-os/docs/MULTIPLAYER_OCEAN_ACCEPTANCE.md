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

From the repository root (Python 3.11+, OpenSSL with `req -addext`, Rust, and
local Tailscale required):

```sh
(cd platform/ocean-os && cargo build --locked -p ocean-daemon -j 2)
ROOM_IP=$(tailscale ip -4)
PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/docs/multiplayer-two-daemon.py local \
  --daemon platform/ocean-os/target/debug/ocean-daemon --room-ip "$ROOM_IP"
PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/docs/test_multiplayer_two_daemon.py
```

Use a candidate freshly built from this checkout, not an installed binary. If
Cargo uses a custom target directory, adjust `--daemon` to that build output.
No provider credentials or second machine are needed. The harness creates a
one-day disposable CA and distinct A/B server+client certificates, owner-only
scratch, separate homes/config/auth paths, room/title databases, and dynamically
selected ports. Both candidates run concurrently from neutral temporary working
directories. Only the general HTTP listeners use loopback: production room
listeners require the machine's assigned Tailscale IP, validated by LocalAPI.
The harness does not bypass that validation or the same-machine source guard.
It never installs, invokes launchd, or signals any PID except its own unreaped
children. Success, failure, SIGINT and SIGTERM all stop/reap those children;
SIGKILL or host failure cannot run cleanup. Port reservation is not atomic;
a competing bind fails the run rather than reusing an existing room service
(the room probe also pins the exact generated certificate).

A passing run proves:

- Both isolated candidate processes are alive together and `/health` returns 200.
- Each live room TLS listener presents its expected, distinct SHA-256 DER pin.
- A client without a certificate cannot complete an HTTP request over mTLS.
- A CA-trusted request using the other candidate's certificate receives HTTP 401
  `room_access_denied`; the local source guard is intentionally still active.
- Each candidate created its own room and title databases, and the harness
  cleaned up its owned processes. Scratch is removed unless `--keep` is supplied.

**This does not prove certificate-to-member admission or revocation.** The local
source guard rejects before room authority lookup, and both processes still share
one Tailscale node. Existing daemon TLS/admission tests cover enrolled-vs-other
certificate authority with synthetic source fixtures; those fixtures are not a
second-machine acceptance run. No production identity or networking source is
modified by this harness. The Python tests cover actual fixture mTLS, pin mismatch,
missing client certificates, environment isolation, startup failure and child cleanup.

`--keep` retains logs and disposable private keys in the printed owner-only scratch
directory; do not publish that directory. For a later independently provisioned,
un-enrolled second owner-controlled node, the same read-only probe can be pointed
directly at its literal Tailscale IPv4 and room port:

```sh
python3 platform/ocean-os/docs/multiplayer-two-daemon.py probe \
  --address "$SECOND_NODE_IP:$SECOND_NODE_ROOM_PORT" \
  --ca "$TEST_CA_PEM" --cert "$CLIENT_CERT_PEM" --key "$CLIENT_KEY" \
  --expected-pin "$SECOND_NODE_CERT_SHA256"
```

The provisioned test server certificate must include `DNS:ocean-room.test`, chain
to the supplied disposable CA, and have its DER SHA-256 pin verified out-of-band.
The client certificate must chain to a CA trusted by that server. This probe only
expects denial for an un-enrolled identity; it does not provision, enroll, SSH,
copy keys, or mutate the remote node. Do not use a proxy or Tailscale Serve. Run
candidate setup separately with operator authority once disk and verified SSH are
available; neither `smaths-server` nor `smaths-air` is contacted by the local run.

### Remaining acceptance gates

- [ ] Two independently controlled machines and two people: separate candidate
  builds, certificates, node/user bindings, explicit enrollment and room roster.
- [ ] Real certificate-bound admission: admitted peer succeeds, a different
  CA-trusted but unenrolled certificate fails, wrong server pin fails, and
  rebind/rotation cannot borrow another member's authority.
- [ ] Shared ordered transcript, both people's submissions, exact retry receipts,
  SSE reconnect and restart recovery across the real network. General remote
  room routes and replica client access are not implied by ordering-route tests.
- [ ] Immediate revocation on active reads/writes and stalled streams, including
  disconnect/restart and downstream replica delivery drain; re-enroll explicitly.
- [ ] Hosted authenticated dispatch, capacity discovery and single execution in
  both directions; lost replies preserve uncertainty rather than replay work.
- [ ] Live Ocean, Claude, Codex and Cursor harness runs with safe checkout/process,
  provider-credential and network confinement, actual job receipts and room events.
- [ ] Hosted throwaway protected canary with separate non-bypass push and read-only
  policy identities, trusted exact-head checks, base-lease rejection and final-ref
  readback tied to actual job receipts. A local Git hook is not hosted evidence.
- [ ] Retire the private Python factory only after the full Phase 1 gates pass.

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

A complete two-person run is **blocked** until replica client access,
submissions and authenticated cross-node factory execution are wired. Narrow
certificate-bound ordering routes now exist on this branch; the historical
WhoIs-only smoke above predates them. Their presence does not establish
end-to-end acceptance. Do not
interpret a successful rehearsal or an imported transcript as acceptance. The
actual run must use two independently controlled nodes, two enrolled people,
and a throwaway canary repository; it must not use a reverse proxy or Tailscale
Serve, which would obscure the caller's socket identity.

Once the missing paths are implemented:

1. Build the candidate daemon from this checkout on both machines. Use separate
   test configuration and databases, and bind the room-only listener on each
   node's own Tailscale IP with `OCEAN_ROOM_BIND`. Keep the general listener on
   loopback. Set `OCEAN_ROOM_TLS_DIR` to owner-only test material containing
   `ca.pem`, `node.pem` and `node.key`; use distinct certificates and enroll their
   exact pins in durable room authority through supported provisioning. The
   `tailnet.toml` examples below are legacy configuration primitives, not TLS
   authority enrollment. Do not replace or restart an installed daemon.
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

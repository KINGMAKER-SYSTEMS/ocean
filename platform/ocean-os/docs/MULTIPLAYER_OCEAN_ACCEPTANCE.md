# Multiplayer Phase 1 acceptance and rehearsal

Run the offline component rehearsal from the repository root:

```sh
platform/ocean-os/docs/multiplayer-phase1-rehearsal.sh
```

It exercises fake-peer ordered replication after a lost response, fake-peer
factory placement and uncertain delivery, and the CI gate and a disposable Git
remote with lease rejection. It does not start two daemons or prove real
network identity, provisioning, a harness run, or a canary merge.

## Disposable two-daemon certificate rehearsal

From the repository root, build the **candidate on `multiplayer-phase1`**, not
an installed binary, and run:

```sh
(cd platform/ocean-os && cargo build --locked -p ocean-daemon -j 2)
python3 platform/ocean-os/docs/multiplayer-two-daemon.py \
  --daemon platform/ocean-os/target/debug/ocean-daemon
python3 platform/ocean-os/docs/test_multiplayer_two_daemon.py
```

Requirements: Python 3, OpenSSL with `req -addext`, and a running Tailscale
LocalAPI. The script discovers the local IPv4 with `tailscale status --json`;
`--room-ip <local-tailnet-IPv4>` avoids CLI discovery. The daemon independently
checks that this address is assigned locally. General HTTP ports are loopback;
room mTLS ports are on this machine's Tailscale IP, **not loopback**, because the
production listener deliberately rejects loopback binds and same-machine
callers. No test hook weakens those guards. No second machine is contacted.

The script creates an owner-only temporary directory, a one-day test CA, and
separate node private keys/certificates. Each child gets a fresh HOME, config,
room/title databases, neutral cwd and dynamically selected ports. It inherits
only PATH/platform temp settings, not Ocean/provider credentials or configuration.
It installs nothing and never uses launchd, process-name kills, the installed
`ocean`, or the supervised daemon. Success, exceptions, SIGINT and SIGTERM stop
and wait for only its own children before removing the temporary files. A port
collision fails the run rather than stopping an existing listener. Startup
failure prints the temporary daemon log tails. Like any process, SIGKILL cannot
run cleanup; do not use it to stop the harness.

The executable assertions prove:

- Both candidate processes coexist, return HTTP 200 on `/health`, create their
  own databases, and reject unauthenticated loopback room reads with 401.
- Their served certificates have distinct SHA-256 leaf pins. Each room listener
  accepts the other test certificate at TLS level, requires a client certificate,
  and still rejects same-machine room reads with 401. CA/name verification and
  the expected leaf pin pass **before** the probe sends HTTP; a wrong pin fails.
- Each daemon's operator-only API can enroll both pins independently, rejects
  rebinding an existing pin to another node/user/member with 409, and can revoke
  either pin without removing the other. These synthetic node keys and user IDs
  test enrollment separation, **not** Tailscale ownership attestation or remote
  authorization. Revocation here is an API assertion, not a live-stream test.

For an owner-controlled second machine later, provision a separate candidate,
its own key/certificate, trusted CA, explicit enrollment and temporary ports via
verified SSH (adequate disk required). Do not copy a node's private key or the
CA signing key to its peer. A denial-only direct probe can then target that
candidate without starting or stopping anything remotely:

```sh
python3 platform/ocean-os/docs/multiplayer-two-daemon.py \
  --probe <second-tailnet-IPv4>:<room-port> \
  --tls-dir <local-client-tls-dir> --server-name <certificate-DNS-SAN> \
  --server-pin <trusted-second-node-leaf-SHA256-hex>
```

Supply `ca.pem`, `node.pem`, `node.key` in the client TLS directory and obtain
the server pin over the verified provisioning channel. This command expects an
**unenrolled** probe to receive 401 after successful pinned mutual TLS; it is
not the enrolled two-person acceptance run. It uses literal IPv4 directly,
without a proxy, Tailscale Serve, SSH tunnel or credential forwarding.

### Leftover acceptance checklist

- [ ] Real second independently controlled node: sufficient disk, verified SSH,
  separate candidate build/config/key, direct tailnet mutual TLS in both
  directions, and enrollment bound to the actual operators' node/user/member
  identities rather than the local fixture's synthetic IDs.
- [ ] Two enrolled humans: shared room/roster, ordered posts from both nodes,
  replica catch-up after response loss/restart, and consistent client views.
- [ ] Unenrolled identity denial and immediate revocation of reads/writes and
  active streams across a real network, including disconnect/restart/readmission.
  The mini's same-machine source guard masks remote authorization in this run.
- [ ] Authenticated cross-node dispatch in both directions, one execution per
  job, matching durable receipts/board events, and held uncertain outcomes.
- [ ] Live Ocean, Claude, Codex and Cursor harness executions with approved
  credentials, confinement, capacity discovery and room-visible result policy.
  This script performs no provider calls or production harness wiring.
- [ ] Hosted throwaway canary with enforced exact-head checks, non-bypass push
  identity, independent policy inspector, stale-base lease rejection, observed
  refs/check provenance and actual factory job receipts. A local Git hook or
  successful TLS rehearsal cannot satisfy this gate.

These checkboxes supplement the full procedure below; they do not certify Phase
1 or authorize deployment, hosted writes, retirement of the private factory, or
merging this acceptance branch into `main`.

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

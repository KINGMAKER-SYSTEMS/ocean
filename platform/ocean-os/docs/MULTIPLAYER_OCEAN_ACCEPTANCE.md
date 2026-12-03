# Multiplayer Phase 1 acceptance and rehearsal

Run the offline component rehearsal from the repository root:

```sh
platform/ocean-os/docs/multiplayer-phase1-rehearsal.sh
```

It exercises fake-peer ordered replication after a lost response, fake-peer
factory placement and uncertain delivery, and the CI gate and a disposable Git
remote with lease rejection. It does not start two daemons or prove real
network identity, provisioning, a harness run, or a canary merge.

## Isolated two-daemon certificate rehearsal

From the repository root, with Rust and `openssl` on PATH:

```sh
platform/ocean-os/docs/multiplayer-two-daemon-acceptance.sh
```

This builds the **candidate test executable from this checkout**, not an
installed daemon. It starts two concurrent daemon children through their real
startup/router/mTLS composition, using fresh EC certificates signed by a
disposable test CA. Each has its own neutral temporary cwd, HOME, sanitized
environment, config directory, room/title databases, and two dynamically selected
loopback ports. Compilation defaults to two jobs on the shared mini (override
`CARGO_BUILD_JOBS` if needed). No Tailscale service, SSH, second machine, provider
credential, installed binary, supervised daemon or Factory process is required
or restarted. All temporary files are removed and only the owned child handles
are killed and reaped, including on assertion failure or timeout. As with other
process fixtures, an uncatchable kill of the test runner cannot promise cleanup.

`two_daemon_acceptance.rs` contains the ignored child entry point. The sole
startup hook is `cfg(all(test, unix))`: an explicitly opted-in test child can
bind its room listener to loopback without querying Tailscale. It is absent from
normal daemon builds and does not relax certificate verification, room identity,
or authorization middleware. This fixture is Unix-only (including macOS).

The run asserts:

- both candidates stay alive and return `/health` 200;
- each creates separate room and title databases;
- unauthenticated room requests on each general listener return 401;
- both room listeners present their **different exact certificate pins**;
- the opposite identity completes mTLS, but its room request still returns
  `401 room_access_denied` (loopback sources remain forbidden);
- wrong expected server pins fail, and clients without a certificate cannot
  complete an HTTP request through the mTLS listener.

This is stronger than the earlier shared-Tailscale-identity startup smoke, but
**not** evidence of certificate-to-member admission, enrollment freshness,
shared rooms, remote dispatch or two independently controlled hosts. In
particular the loopback-source denial occurs before durable enrollment lookup.
The existing `room_tls::tests::` and
`tailnet::tests::tls_certificate_lookup_uses_durable_enrollment_and_observes_revocation`
cover lower-level identity binding; this script must not be reported as their
end-to-end equivalent.

### Read-only second-machine probe (explicit opt-in)

Once an owner-controlled second machine has disk and verified SSH access, build
the same candidate there and start a **separate test daemon** with neutral cwd,
isolated config/databases and a room listener on its own assigned Tailscale IP.
Do not install it or restart its supervised daemon. Provision separate test CA,
client and server certificates securely; never copy the machine's production
keys. The server certificate must include the chosen DNS SAN and both leaf
certificates need `serverAuth,clientAuth` EKUs. Keep private keys owner-only.
Exchange and verify the exact leaf SHA-256 certificate pins out of band.

The script can then probe that peer directly, without SSH automation or a proxy:

```sh
OCEAN_ACCEPTANCE_PEER_ADDR='100.100.100.100:14781' \
OCEAN_ACCEPTANCE_SERVER_NAME='ocean-room.test' \
OCEAN_ACCEPTANCE_TLS_DIR='/absolute/path/to/disposable-client-tls' \
OCEAN_ACCEPTANCE_PEER_PIN='<64 hex digits: SHA-256 of server leaf DER>' \
platform/ocean-os/docs/multiplayer-two-daemon-acceptance.sh --probe-peer
```

The TLS directory contains `ca.pem`, `node.pem`, and mode-0600 `node.key`.
This mode requires explicit parameters, starts no local or remote daemon, uses
the real pinned mTLS client, rejects a peer sharing its own certificate pin,
and expects the current fail-closed room 401. A changed admission policy must
update the probe deliberately, not silently accept a different status. It
proves only the pinned peer handshake and denial, not a shared room. No remote
probe is part of the default local run.

### Leftover acceptance checklist

- [ ] On two independently controlled machines, prove direct certificate-bound
  enrollment maps two distinct identities to the intended members; demonstrate
  unenrolled and forged identities cannot read or write. Production nonloopback
  room admission is still deliberately closed in this candidate.
- [ ] Prove a shared ordered transcript, posts from both people, replica intake,
  lost-response recovery, and durable exact-retry receipts over real sockets.
- [ ] Prove revocation at commit/delivery, on existing streams and after restart;
  local certificate presentation and a 401 do not establish this freshness.
- [ ] Wire and verify authenticated cross-node factory placement and single
  execution in both directions, result/board agreement and uncertain-job holds.
- [ ] Exercise real Ocean, Claude, Codex and Cursor harnesses with separately
  authorized provider access and confinement/credential custody evidence. The
  local script makes no paid model calls or production harness changes.
- [ ] Run the separately provisioned hosted canary: non-bypass push identity,
  trusted exact-head required checks, protected policy, stale-base lease
  rejection and real job receipts. A local Git hook rehearsal is insufficient.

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

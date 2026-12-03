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

From the repository root, build this branch's candidate, then run:

```sh
cd platform/ocean-os
cargo build --locked -p ocean-daemon -j 2
cd ../..
PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/docs/test_multiplayer_two_daemon.py
python3 platform/ocean-os/docs/multiplayer-two-daemon.py --daemon platform/ocean-os/target/debug/ocean-daemon
```

The script requires Python 3.9+, OpenSSL with `req -addext`, and a running
local Tailscale service/CLI. No other machine needs to be online. It discovers
this machine's IPv4 with `tailscale ip -4`; `--room-ip <assigned-IPv4>` overrides
discovery, not the daemon's LocalAPI validation. It refuses binaries outside
this checkout's `target/`. Build first; the script does not install or build.

Each run creates an owner-only temporary tree with a one-day disposable CA,
two distinct leaf certificates/keys, separate configs, room/title databases,
and four dynamically selected ports. General HTTP stays on loopback; room-only
mTLS listeners bind this machine's assigned Tailscale IP, as production requires.
Children run from neutral temporary working directories with an allowlisted
environment, empty auth files and no inherited provider/plugin settings. No
turns, SSH, remote writes, service management or installed binaries are used.
The script terminates and reaps only its retained child processes on success,
failure, SIGINT or SIGTERM, then removes the temporary keys and data. As with
any process, SIGKILL or host failure cannot run cleanup. Port-binding races fail
the run rather than evict another process.

A successful run proves:

- Two concurrent candidate processes start with isolated room/title stores;
  both general `/health` endpoints return 200 and unauthenticated `/v1/me`
  requests return 401.
- Both real daemon room listeners present the expected, distinct SHA-256 leaf
  pins under a verified CA/server name while the opposite fixture identity
  supplies its client certificate. A client without a certificate receives no
  HTTP bytes. Same-host authenticated room requests remain denied (401/403).
- No same-host source guard is disabled, and no fixture enrollment claims that
  a certificate pin is itself a verified Tailscale node identity.

For the existing exact-pin and connection-identity regression tests, run from
`platform/ocean-os`:

```sh
cargo test -p ocean-daemon room_tls::tests:: -- --test-threads=1
```

Those are component tests, not additional two-daemon room acceptance. The
Python regression tests cover certificate generation/key permissions, port
selection, installed-binary refusal, and child/temporary-tree cleanup on failure.

### Leftover acceptance checklist

- [ ] Run candidates on a real second owner-controlled machine with disk and
  verified SSH access. This script can run unchanged there with that host's
  `--room-ip` and locally built candidate, without restarting an installed daemon.
  Two independent local smokes still do not prove cross-node authorization.
- [ ] Provision shared trust and distinct durable node credentials on those
  machines through an approved enrollment procedure; do not copy ephemeral
  private keys or disable the same-host source guard to simulate this gate.
  Explicitly enroll certificate/node/user/member bindings and roster entries.
- [ ] Verify both enrolled people can submit, see one ordered transcript, and
  reject wrong pins, unenrolled identities and revoked identities across real
  sockets, including reconnect/restart and in-flight delivery fencing.
- [ ] Complete replica intake/read/mutation/SSE and recovery acceptance, including
  lost replies, authoritative receipts and mixed pending queues. Use current
  certificate-bound enrollment/protocol, not the historical TOML-only examples
  below as an admission recipe.
- [ ] Exercise authenticated cross-node placement, single execution, uncertain
  delivery retention and matching room/job receipts with the live Ocean, Codex,
  Claude and Cursor harnesses. No provider or harness calls occur in this smoke.
- [ ] Run a disposable **hosted** protected canary with non-bypass credentials,
  exact-head required-check provenance and expected-base lease rejection. A
  local Git hook rehearsal is not hosted enforcement evidence.

Keep the historical smoke/report below as point-in-time evidence. The branch
now contains certificate-bound ordering authority and fenced delivery primitives;
this harness does not certify all Phase 1 paths or authorize production use.
Issue #397 is a **do-not-merge** testing slice, not permission to merge into main.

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

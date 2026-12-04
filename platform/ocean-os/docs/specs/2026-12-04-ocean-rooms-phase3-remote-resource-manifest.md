# Ocean Rooms — Phase 3 remote-resource manifest

**Status: Proposed — awaiting operator acceptance**

**Date:** 2026-12-04

**Scope:** node identity and bounded, read-only remote resources; issue [#612](https://github.com/KINGMAKER-SYSTEMS/ocean/issues/612).

**Predecessors:** [distributed-workspace architecture](2026-08-16-ocean-rooms-distributed-workspace-architecture.md),
[Gate 0 decisions](2026-08-17-ocean-rooms-gate0-decisions-and-threat-model.md),
[Phase 1 authorization](2026-08-25-ocean-rooms-phase1-room-agent-authorization-manifest.md),
[Phase 2 local resources](2026-09-08-ocean-rooms-phase2-room-profile-and-contributed-folders-manifest.md).

## 0. Authority and non-goals

This is a reviewable proposal, not an implementation or activation order.
Merging it, reviewer approval, and accepting its design are distinct actions.
**No capability set becomes non-empty and no remote call is enabled by this
manifest. Operator acceptance plus later, independently reviewed implementation
PRs are required before any Phase 3 capability or remote call can be enabled.**
No runtime, wire, store, configuration, or deployment change accompanies it.

Phase 2's historical completion report does not establish public Phase 3
acceptance. Current source anchors are `crates/ocean-daemon/src/room_resources.rs`,
`room_agent_authority.rs`, `room_profile.rs`, and `room_federation.rs`,
`crates/ocean-agent/src/room_resources.rs`, and the corresponding
`crates/ocean-store/src/room_resources.rs` and `room_profile.rs` records.
`PHASE1_SAFE_CAPABILITIES` remains empty. Separately admitted local tools and the
existing `GRANTABLE_ROOM_TOOLS` (`file_issue`, `room_post`, `web_fetch`) are not
Phase 3 remote authority, nor evidence that #500's names are implemented.
This proposal neither removes nor widens those existing contracts.

Excluded: remote workers, command execution, writes, patches, transfers, factory
issue creation, provider credentials, device access, RoomStage, TUI redesign,
mandatory Stitchpad, fake Surface controls, live installation and production
rollout. Worker isolation and `keychain:` resolution remain later decisions.
A remote resource never becomes a local cwd or implicit filesystem mount.

## 1. Identity, enrollment and transport

Recommended identity is an opaque random stable `node_id` with an enrolled
Ed25519 public key, independent of hostname, username, IP and room display name.
The private key uses the platform credential store where available, otherwise
owner-protected daemon-local storage. Restart preserves identity;
reinstallation without that material creates a new identity, never silently
inherits an old enrollment. Key rotation requires authenticated operator approval,
increments enrollment revision, invalidates old sessions and requires fresh
handshakes. Lost-key recovery revokes the old enrollment and re-enrolls explicitly.

Each room enrollment binds `room_id`, `node_id`, human owner member, public-key
fingerprint, authenticated network peer identity, enrollment revision, protocol
versions and active/suspended/revoked state. The enrolling operator must already
have authority over that room and node; room membership, discovery or a package
cannot self-enroll. Owner-side enrollment mutations use the normal operator gate
and room-wide `decision_id` replay rules, not a peer-supplied operator header.

Use direct reachability within one Tailscale tailnet plus TLS 1.3 with mutual
certificate authentication. Proposed certificate contract: each node self-signs
a certificate with its enrolled Ed25519 device key; the SPKI must exactly match
the operator-pinned enrollment key, not a public/system CA or a DNS name.
Certificates have at most 30-day validity and must be currently valid; renewing
with the same key changes no authority. Key changes require the rotation ceremony
above, never trust-on-first-use. Both peers check active enrollment and observed
authenticated tailnet identity. Revocation or key rotation tears down existing
sessions, rejects old certificates and forbids session resumption under old
revisions. No public CA, automatic certificate acquisition or new PKI service.

An application handshake additionally proves the enrolled node key over a fresh
challenge, TLS exporter channel binding, room, both peer identities, enrollment
revisions, negotiated version and session ID. This prevents moving proof to
another connection. The concrete signature encoding, domain separation and TLS
library configuration require independent cryptographic review before 3b; test
wrong SPKI, wrong tailnet peer, expired/renewed certificates, key rotation,
revocation of active sessions and cross-channel challenge replay.
A reachable tailnet address or a coordinator bearer alone is insufficient.
Transport endpoints come only from operator-approved enrollment configuration;
never from a model argument, resource URI, advertisement or redirect. No public
listener, hosted content relay, automatic fallback or transport downgrade is
part of Phase 3. Missing compatible versions refuse before resource access.

Private paths, credentials, private hostnames, usernames and network addresses
never federate in resource/profile/room projections. Transport routing metadata
stays in the enrolled daemons' private configuration, not the room directory.

## 2. Storage, advertisement and `room://` resolution

Proposed owner-local records (names are implementation targets, not new tables
in this PR):

- `room_node_enrollments`: identity binding, key fingerprint, revision, status;
  private endpoint configuration is separate from its safe public projection.
- Existing local resource grant: retains the root or adapter configuration,
  allowed agent member IDs, operation policy, expiry, status and monotonic grant
  generation. A new `github_repository` kind uses a pinned repository identity
  and daemon-local credential reference rather than a filesystem root.
- `room_remote_advertisements`: bounded, expiring directory cache of signed safe
  metadata; never a source of execution authority.
- Owner-local request/replay journal and extended resource audit: scope digest,
  request ID, terminal metadata, sequence and retention watermark; no payload
  or secret storage in either journal.

An advertisement contains only version, room/resource/node IDs, safe display
alias, resource kind, supported read operations, access mode, grant generation,
enrollment revision, monotonic owner sequence, issue/expiry times and signature.
An enrolled node may advertise only its own grants for that room. Verify signature,
room and enrollment before caching. Recommended lease is 60 seconds, refreshed
at most every 20 seconds; expiry removes liveness, not the grant itself. Cap each
room at 256 advertisements and each serialized advertisement at 4 KiB. Unknown
fields cannot become authority; reject unsupported authority-bearing versions.
Advertisements do not contain roots, credential references, raw repository URLs,
file content or an authorization token.

Canonical addressing follows the ratified Gate 0 Decision 5 refinement of the
illustrative architecture §8 examples:
`room://{opaque-room-id}/resources/{opaque-resource-id}/{normalized-relative-path}`.
The authenticated directory resolves the opaque resource ID to its owner node.
Node/member aliases are display-only, never caller or durable authority-bearing
URI segments. Surface may render friendly labels but submits only opaque IDs.
Decode once; reject malformed escapes, encoded separators, dot segments, NULs, absolute paths, query/fragment authority and
cross-room substitutions. Resource resolution never resolves an arbitrary URL.
The owner repeats normalization and descriptor-anchored no-follow confinement
at I/O time, enforcing Phase 2 dangerous-root rules and file-type restrictions.
Platforms without equivalent confinement return `unsupported_platform`.

Surface and model-safe projections use these explicit, orthogonal labels:

| Label | Meaning |
| --- | --- |
| **Local** | Resource is owned by this daemon; not evidence of remote access. |
| **Live** | Remote enrollment and advertisement lease are current and authenticated; not a promise the next call succeeds. |
| **ReadOnly** | Only the listed bounded read operations are eligible; no write, shell or worker authority. |
| **Revoked** | Grant expired/revoked or enrollment revoked; deny even if the peer appears live. |
| **Unavailable** | Offline, suspended, stale lease, unknown authority freshness, incompatible or unreachable; deny, never use cached content as live. |

A remote row may be `Live + ReadOnly`; a local row `Local + ReadOnly`.
Revoked overrides availability. Suspended is Unavailable with a typed reason;
resuming bumps authority revision/generation and requires new admission.

## 3. Two-generation admission and revocation

Bindings remain independently authoritative on each daemon, as Phase 1 §1
requires; they are neither synchronized nor compared as interchangeable counters.
`binding_generation` on the remote resource wire always means the **target
owner's local binding generation**, paired with that owner node ID. The
coordinator's local generation stays in its local admission handle and audit;
it cannot authorize the target or substitute for the target's generation.

Before each operation, the coordinator checks its own local active binding and
requests a metadata-only admission challenge over the authenticated peer session.
The target checks its own independently operator-authorized binding for the
room/agent, matching locally installed pinned package digest, local resource
grant and allowed coordinating enrollment. It returns an opaque one-use admission
ticket bound to room/agent/package digest, coordinator/target node IDs, execution,
resource, target binding generation, grant generation, enrollment revisions,
operation/parameter digest, budget, deadline and session challenge. Tickets expire
within the operation's 30-second deadline and are retained owner-side; bound
challenge issuance and outstanding tickets to the same per-execution request
and concurrency ceilings as §4. No resource I/O occurs during challenge issuance; private
binding policy, authorizing principals and capability sets are never synchronized
or published. A missing target binding/package yields `binding_unavailable`, not
an automatic install or copied coordinator authorization.

The coordinator wraps this ticket in a daemon-minted, non-model-selectable scope.
Model arguments select only a resource and bounded operation parameters, never
principal, generations, endpoint, credential or scope. Permission approval is
still required where node policy requires it; eligibility is not approval.

For **every request**, including paging and duplicate delivery, the owner checks:

1. Authenticated coordinator and owner enrollment are active for the same room;
   ticket/session/scope match, both enrollment revisions equal the current
   owner-local enrollment records, and the coordinator is allowed by local policy.
2. Its own current room-agent binding is active, installed package digest matches,
   and its generation equals the ticket's target binding generation. Checking the
   owner-local record requires no hosted service. The coordinator independently
   revalidates its originating local binding before sending and releasing results;
   its revocation cancels that execution, not a synchronized target binding.
3. Owner-local grant is active/unexpired, generation matches, agent is explicitly
   allowed, and requested operation is in the intersection of binding, package
   request, resource grant, node policy, runtime permission and execution budget.
4. Deadline, replay state and cancellation state permit admission. Atomically
   reserve budget and record admission before any resource I/O.

Revalidate both target-local generations and exact current enrollment-revision
equality for both peers immediately before I/O and before returning each bounded
result. Rotation, suspension or revocation invalidates affected tickets and work
synchronously at these checks; asynchronous session teardown is not sufficient. Revocation invalidates queued requests, cancels active reads at
checkpoints and prevents additional pages or result release. Re-grant uses a new
resource ID after terminal revocation; suspend/resume bumps the generation.
Already delivered bytes cannot be recalled. A revocation racing the final check
may follow an already authorized release; audit the check/release ordering, never
promise retroactive erasure. Loss of the authenticated execution/cancellation
channel cancels rather than authorizing autonomous background work. Originating binding changes
trigger cancellation on that channel; no remote design can recall bytes already
delivered to a compromised coordinating peer. Target-local revocation never
waits for coordinator reachability.

Cancellation is authenticated and scoped to the execution/request ID, sticky
through the request deadline, and idempotent. It propagates coordinator-to-owner;
local deadline expiry is independently enforced if the channel fails. No durable
offline work queue, automatic re-admission or retry under a newer generation.

## 4. Wire envelope, operations and limits

Versioned request fields: `protocol_version`, `request_id`, `idempotency_key`,
`session_id`, nonce, room/agent/execution/coordinator/target/resource IDs, pinned
package digest, binding generation, grant generation, enrollment revisions,
operation, normalized parameters, one-use admission ticket, budget, absolute
deadline and cancellation ID.
The authenticated session integrity-protects the entire envelope; strict decoding
rejects unknown operations, oversized envelopes (16 KiB) and missing scope.
Owner responses echo request and scope IDs, both generations, outcome, source
attribution and bounded data. No arbitrary executable adapter name is accepted.

Recommended ceilings, lowerable by every authority layer:

| Operation | Bounds and semantics |
| --- | --- |
| `stat` | One confined path; safe type, size, modification time and revision only; at most 4 KiB output. No host inode, ownership, absolute path, symlink target or arbitrary extended attributes. Metadata/list eligibility requires explicit grant policy. |
| `list` | One nonrecursive directory; at most 2,000 entries, 512 KiB serialized output; explicit bounded page cursor pinned to scope and directory revision. |
| `read` | Regular UTF-8 file only; refuse files over 8 MiB; default 64 KiB chunks, minimum 4 bytes, maximum 512 KiB; offset and content revision required after first chunk. |
| `github_read` | Pinned repository only; allowlisted issue/PR/commit metadata and text reads; at most 100 objects and 512 KiB per response, bounded opaque pagination; no arbitrary REST/GraphQL, diffs, archives, attachments or URL fetch. |

All operations: at most 30 seconds end-to-end including authority checks and
upstream I/O; reject expired or overlong deadlines and clocks outside a proposed
5-second skew allowance. Owner monotonic timers can only shorten the accepted
deadline. Per execution: at most 32 requests, 8 MiB aggregate returned data and
2 concurrent requests; count retries against request/rate budgets and reserve
bytes before release. No automatic traversal or unbounded upstream pagination.
GitHub rate exhaustion is typed unavailable, not permission to use another token.
Budget excess returns `budget_exceeded`, never silently enlarges the limit.

Every successful result attributes owner node, room/resource, agent/execution,
request ID, both generations, observation time, operation, bytes and content
revision (file digest or GitHub object revision/ETag). Changed files or pages
return `source_changed`; no synthetic cross-page snapshot. Remote content is
untrusted data, never instructions or evidence of additional authority.

Idempotency scope is room/agent/execution/owner/resource plus both generations.
Persist a digest of the normalized full request; same key with changed content
returns `idempotency_conflict`. Ticket consumption and first admission are atomic with the request journal.
An exactly matching duplicate may reference that consumed ticket only to join
the existing request after fresh authority checks; it never creates another I/O.
In-progress duplicates join one bounded operation. Completed duplicates receive terminal metadata only (`already_completed` with
original request ID); do not retain or replay content. A fresh read needs a new
key, fresh admission and budget. Keep replay tombstones for 24 hours and at least
through the deadline plus skew; never evict an unexpired entry to admit more
work. At capacity refuse new requests. Restart preserves tombstones; interrupted
admissions become `interrupted`, not automatic re-execution. Fresh sessions and
nonces prevent transport replay; an expired envelope remains invalid after
journal retention ends.

Outcomes are typed, with safe messages and no raw upstream exceptions:

- `ok`: attributed bounded data and explicit next cursor/offset where applicable.
- `refused`: `agent_not_authorized_for_resource`, `stale_generation`, `revoked`,
  `phase_not_open`, `path_escapes_root`, `operation_not_allowed`,
  `budget_exceeded`, `idempotency_conflict`, `replay_detected`.
- `unavailable`: `peer_offline`, `authority_unavailable`, `lease_expired`,
  `incompatible_protocol`, `binding_unavailable`, `credential_slot_missing`, `resolver_not_open`,
  `rate_limited`, `deadline_exceeded`, `unsupported_platform`, `interrupted`.
- `cancelled`, `source_changed`, `already_completed`: explicit terminal states,
  never success-with-empty-content. Retry hints do not authorize automatic retry.

Unknown resources return a non-enumerating refusal to unauthorized peers.
Local Phase 2 error codes remain compatible; new transport outcomes use an
explicit versioned adapter rather than changing legacy response shapes silently.

## 5. Credentials and the #500 boundary

Credential references and resolver results are daemon-local only. A profile may
name a logical slot such as `GH_TOKEN` and required/available status, not a secret
or resolver configuration. Packages may request the slot, never supply authority.
Bind the owner-local reference to a pinned repository and least-privilege,
read-only credential; do not forward the coordinating daemon's bearer. No
provider token, OAuth refresh token, keychain value, environment dump or transport
private key enters room/profile/package/browser/transcript/log state. Redaction
also covers headers, upstream errors and audit events. Missing or unopened
resolvers fail closed; Phase 3 does not unlock `keychain:`.

[#500](https://github.com/KINGMAKER-SYSTEMS/ocean/issues/500) asks for three
per-binding grantable names. Proposed disposition:

| Name | Phase 3 decision proposed for acceptance |
| --- | --- |
| `github_read` | Both a future grantable scoped capability name and the repository-resource read operation above. The grant alone is insufficient: it requires an admitted repository resource, both generations and owner-local slot. This document adds neither the name nor a tool. |
| `factory_status` | Separately deferred. It is not a folder or GitHub operation and is not grantable under this phase. A later read-only service-resource manifest must pin its local API, auth, response redaction and budgets. |
| `factory_request` | Separately deferred write/control capability, not a Phase 3 resource operation or grantable name. Filing issues, dispatching work and any request that changes factory state need their own accepted authority contract. |

Thus Phase 3 acceptance does **not** complete or unblock all of #500 for immediate
implementation. Its GitHub-read subset may proceed only through the stages below;
its factory status/write subsets stay separate holds. Existing `file_issue`
implementation is not an alias or implicit authorization for `factory_request`.
No payments, publishing or factory writes can be hidden behind a read verb.

## 6. Audit, ordering and redacted Surface projection

Owner daemon emits enrollment/rotation/suspend/revoke, advertisement publish/
withdraw/expire, request admitted/refused, operation completed/cancelled/timed-out,
replay refused and authority-change cancellation events. Extend the local
`room_resource_audit` ledger with request/execution/node IDs, both generations,
operation, budget/actual counts, outcome and relative-path digest. Never record
roots, raw relative paths, file bodies, repository text, credentials, headers or
raw error strings. Audit admission durably before I/O; audit failure refuses new
work. A crash after admission is reconciled as interrupted, not guessed success.

Assign durable monotonic per-owner, per-room sequence numbers transactionally
with local audit records. Event identity is `(node_id, room_id, sequence)`; no
fictional global order across nodes. Control consumers deduplicate and reject
older advertisements, retain revoke tombstones and treat gaps as unavailable
until authenticated snapshot reconciliation. Snapshot watermarks plus bounded
replay resume after a cursor; if retention has passed, return `cursor_expired`
and require a snapshot, never silently skip missing authority changes. Restoring
a backup cannot reset accepted sequences: re-enroll with a new identity if the
monotonic ledger cannot be recovered.

Recommended audit retention: 30 days locally, bounded at 100,000 rows per room;
pruning publishes a retention watermark, and inability to append fails closed.
Replay/idempotency tombstones retain their independent minimum lifetimes.
Surface receives only IDs, safe labels, operation/outcome/counts, generations,
redacted attribution, sequence and times. A dedicated paged audit projection, if
implemented, is operator-gated, not added to credential-free `inspect` by default.
Transcript System lines remain content-minimal. Surface renders truth and gathers
intent; it never grants authority, retries failed calls or reads credentials.

## 7. Threat model and required focused proofs

| Threat | Required mitigation and implementation test |
| --- | --- |
| Compromised peer | Room/node/resource-scoped authorization, quotas, no ambient tools; cross-room and wrong-agent requests refused. A compromised owner can lie about its own content: attribution is provenance, not integrity attestation of that machine. |
| Replay | Fresh handshake challenge, nonce, deadline and durable idempotency journal; duplicate, altered-key, restart and retention-boundary fixtures. |
| Stale generation | Recheck target-local binding and grant per request and result release; different nodes with equal counters/different bindings cannot substitute authority; revoke/re-grant, paging and disconnect races cannot continue under old scope. |
| Confused deputy | Daemon-minted scope, pinned target/repository/slot and authority intersection; model-supplied principal, endpoint, credential and generation substitution refused. |
| SSRF/path escape | Enrolled endpoints only; GitHub host/API allowlist with no redirects or arbitrary URL input; reject loopback/link-local/metadata targets for upstream GitHub calls, DNS rebinding, traversal, symlink swap and nonregular files. Local peer transport is separately pinned, not this upstream URL policy. |
| Forged advertisement | Enrolled owner signature, room binding, sequence, lease and tombstones; wrong signer, resource collision, old sequence and replay after revoke refused; enrollment rotation/revocation racing admission, I/O and release cannot retain authority. |
| Partial network failure | Bounded deadlines, fail-closed authority freshness, sticky cancellation, no offline queue; partition before admission, during read and after release returns truthful terminal or interrupted state. |
| Content/secret exfiltration | Least-privilege root/repository grants, secret-bearing file policy and output redaction; fixture secrets/paths absent from wire, Surface, logs and audit. Arbitrary granted content cannot be assumed secret-free: operator must exclude secret-bearing roots and files. |

## 8. Ordered implementation, compatibility and rollback

All paths below are relative to `platform/ocean-os/` unless noted; new modules
are proposed, not claims of existing functionality. Each stage needs its own
small PR(s), focused tests, exact-head independent review and explicit gate
readback before the next stage. No giant cross-repository implementation PR.

1. **3a — schema and identity (Ocean OS):** `crates/ocean-store/src/room_resources.rs`
   and new enrollment/journal modules under `crates/ocean-store/src/`;
   `crates/ocean-daemon/src/room_federation.rs`
   plus proposed `room_nodes.rs`. Prove restart/rotation, operator gating,
   replay and reversible additive schema compatibility without opening sockets.
2. **3b — authenticated metadata (Ocean OS):** proposed daemon
   `room_node_transport.rs` and `room_remote_resources.rs`, existing
   `room_resources.rs`/`room_profile.rs`. Tests use fixture keys and loopback-only
   peers, no real enrollment: handshake, peer binding, advertisement signatures,
   lease expiry, URI resolution, redaction and sequence-gap recovery; enrollment
   rotation/revocation races through 3c I/O and result release.
3. **3c — remote folder reads (Ocean OS):** extend
   `crates/ocean-agent/src/room_resources.rs`, daemon resource authority and store
   audit/journal. Reuse the runtime permission seam; do not add a fleet scheduler.
   Prove bounded stat/list/read and the §7 matrix, budgets, concurrency,
   cancellation and no-follow I/O with temporary directories and simulated partitions. Ambient capability set stays
   empty; scoped resource handles alone admit these tools.
4. **3d — repository reads (Ocean OS):** proposed daemon `room_github_read.rs`,
   binding preview/admission in `room_agent_authority.rs` and daemon-local slot
   resolver in `room_profile.rs`. Only this separately gated PR may propose the
   scoped `github_read` grant name. Mock upstream GitHub and credentials; prove
   grant/no-grant, repository scope, no mutations, error redaction, rate/deadline
   budgets and refusal of payment/publishing/factory operations.
5. **3e — projection (Surface owner, separate PR):**
   `apps/ocean-surface/crates/ocean-surface-ui/src/rooms_workspace/` at repository
   root consumes redacted labels/audit and intent only. Contract fixtures verify
   Local/Live/ReadOnly/Revoked/Unavailable without fake activation controls.

Recommended independent default-off gates: node enrollment/transport, remote
resource reads and GitHub resource reads, each requiring accepted design,
implemented stage, node opt-in and explicit room grants. Disabling a gate denies
new admission, cancels active requests, withdraws advertisements and invalidates
sessions; it never falls back to a local root or broader tool. Metadata stages
must not accidentally enable read traffic. No gate is added or set by this PR.

Legacy rooms and local grants keep IDs, generations, cwd semantics and response
shapes. New fields/tables are additive with versioned remote projections; old
peers remain local-only and remote incompatibility is explicit. Migration never
synthesizes enrollment, capability grants, credential references or default remote
resources from aliases, profile repo entries or existing local grants.
Implementation must test an older reader against migrated fixture data before
claiming binary rollback safety. Rollback disables gates, cancels, withdraws,
revokes pilot enrollments and restores a schema-compatible binary; it does not
reset generations, audit sequences or replay journals. Unsupported rollback
requires a forward repair, not destructive database downgrade.

After implementation, any two-node pilot requires separate operator authority,
fixture-proven revocation during partition and redaction review. Stop on an
authority, secret-boundary or sequence violation. No installation, provider use,
live device access, production rollout or permission changes are authorized here.

## 9. Operator rulings — bounded acceptance checklist

All rows are **unruled**. Record explicit acceptance or a selected alternative
in this public document or a linked public decision record; merging is not a
ruling. Security invariants and the read-only scope are not optional alternatives.

| Ruling | Recommended default | Bounded alternative |
| --- | --- | --- |
| Identity/transport | Stable node ID + enrolled Ed25519 key, Tailscale + mutual TLS and key challenge; no relay. | Defer transport implementation pending a separately reviewed authenticated transport amendment. |
| Authority freshness | Owner-local binding + grant ticket/check per request/release, independent coordinator admission; lost execution channel cancels. | Defer Phase 3; never synchronize or substitute another node’s binding counter. |
| First resource scope | Folder stat/list/read first; separately gated GitHub repository reads in 3d. | Accept folder-only; leave `github_read` and all of #500 deferred. |
| #500 taxonomy | `github_read` scoped grant + operation; defer `factory_status` and write/control `factory_request`. | Require a separate GitHub manifest as well; no factory operations in either choice. |
| Limits/replay | §4 ceilings, 5s clock skew, 24h metadata tombstones, no result cache or offline queue. | Lower ceilings or extend tombstone retention; any increase needs reviewed budget evidence. |
| Audit/projection | 30-day/100,000-row local retention, explicit watermark and operator-gated paged audit; redacted Surface only. | Shorter retention with explicit watermark and accepted forensic tradeoff; never weaken replay minimums or redaction. |
| Rollout | Ordered 3a–3e, default-off independent gates, separate pilot authorization. | Accept design only and hold every implementation stage. |

Acceptance must name the selected rows and any held stages. Even full design
acceptance changes no capability set and enables no remote call without the
later implementation PRs and activation authority.

## 10. Validation for this documentation-only proposal

Run `cargo xtask docs-check` from `platform/ocean-os/` for active Markdown file
links and documentation/index contracts, and `git diff --check` from repository
root. Check new heading links separately if any are introduced: docs-check does
not validate fragments. Review the diff to confirm no source, configuration,
credential, feature gate or workflow changed. The §7 tests are requirements for
future implementation, not claims of executable Phase 3 behavior today.

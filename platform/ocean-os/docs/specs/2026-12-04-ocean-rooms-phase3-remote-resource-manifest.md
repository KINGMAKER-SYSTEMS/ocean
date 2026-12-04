# Ocean Rooms — Phase 3 remote-resource manifest

**Status: Proposed — awaiting operator acceptance**

**Date:** 2026-12-04

**Scope:** node identity and bounded, read-only remote resources; authority/wire draft for [#614](https://github.com/KINGMAKER-SYSTEMS/ocean/issues/614), part of #612.

**Predecessors:** [distributed-workspace architecture](2026-08-16-ocean-rooms-distributed-workspace-architecture.md),
[Gate 0 decisions](2026-08-17-ocean-rooms-gate0-decisions-and-threat-model.md),
[Phase 1 authorization](2026-08-25-ocean-rooms-phase1-room-agent-authorization-manifest.md),
[Phase 2 local resources](2026-09-08-ocean-rooms-phase2-room-profile-and-contributed-folders-manifest.md).

## 0. Authority and non-goals

This is a reviewable proposal, not an implementation or activation order. Merging it, reviewer approval, and
accepting its design are distinct actions. **No capability set becomes non-empty and no remote call is
enabled by this manifest. Operator acceptance plus later, independently reviewed implementation PRs and
explicit activation authority are required before enabling either.** No runtime, wire, store, configuration,
workflow or deployment change accompanies it. This completes only the proposed authority/wire contract, not
the overall Phase 3 proposal. Assurance and implementation planning are separate proposed documents, not
prerequisites for merging this inert draft. PR #613 sections 0–5 were reference material only, not accepted
policy. Proposal merge is not operator acceptance.

Phase 2's historical completion report does not establish public Phase 3 acceptance.
Source anchors checked on this branch (not implementation targets):

- Daemon [resources](../../crates/ocean-daemon/src/room_resources.rs): local grants and per-call checks;
  [bindings](../../crates/ocean-daemon/src/room_agent_authority.rs): pinned admission and permission checks;
  [profile](../../crates/ocean-daemon/src/room_profile.rs): local intent and slot-status probes;
  [federation](../../crates/ocean-daemon/src/room_federation.rs): room bridge, not resource admission.
- Agent [resources](../../crates/ocean-agent/src/room_resources.rs): scoped local list/read and confinement.
- Store [resources](../../crates/ocean-store/src/room_resources.rs) and
  [profile](../../crates/ocean-store/src/room_profile.rs): local generations and replay-safe intent.

`PHASE1_SAFE_CAPABILITIES` remains empty. Separately admitted local tools and the existing
`GRANTABLE_ROOM_TOOLS` (`file_issue`, `room_post`, `web_fetch`) are not Phase 3 remote authority, nor
evidence that #500's names are implemented. This proposal neither removes nor widens those existing
contracts.

Excluded: remote workers, command execution, writes, patches, transfers, factory issue creation, provider
credentials, device access, RoomStage, TUI redesign, mandatory Stitchpad, fake Surface controls, live
installation and production rollout. Worker isolation and `keychain:` resolution remain later decisions. A
remote resource never becomes a local cwd or implicit filesystem mount. Tool-inventory enforcement and
credential-status federation are not added here.

## 1. Identity, enrollment and transport

Recommended identity is an opaque random stable `node_id` with an enrolled Ed25519 public key, independent
of hostname, username, IP and room display name. The private key uses the platform credential store where
available, otherwise owner-protected daemon-local storage. Restart preserves identity; reinstallation
without that material creates a new identity, never silently inherits an old enrollment. Key rotation
requires authenticated operator approval, increments enrollment revision, invalidates old sessions and
requires fresh handshakes. Lost-key recovery revokes the old enrollment and re-enrolls explicitly.

Each room enrollment binds `room_id`, `node_id`, human owner member, public-key fingerprint, authenticated
network peer identity, enrollment revision, protocol versions and active/suspended/revoked state. The
enrolling operator must already have authority over that room and node; room membership, discovery or a
package cannot self-enroll. Owner-side enrollment mutations use the normal operator gate and room-wide
`decision_id` replay rules, not a peer-supplied operator header.

Use direct reachability within one Tailscale tailnet plus TLS 1.3 with mutual certificate authentication.
Proposed certificate contract: each node self-signs a certificate with its enrolled Ed25519 device key; the
SPKI must exactly match the operator-pinned enrollment key, not a public/system CA or a DNS name.
Certificates have at most 30-day validity and must be currently valid; renewing with the same key changes no
authority. Key changes require the rotation ceremony above, never trust-on-first-use. Both peers check
active enrollment and observed authenticated tailnet identity. Revocation or key rotation tears down
existing sessions, rejects old certificates and forbids session resumption under old revisions. No public
CA, automatic certificate acquisition or new PKI service.

An application handshake additionally proves the enrolled node key over a fresh challenge, TLS exporter
channel binding, room, both peer identities, enrollment revisions, negotiated version and session ID. This
prevents moving proof to another connection. Proposed signed objects use RFC 8785 canonical JSON, Ed25519
signatures, SHA-256 digests and unpadded base64url binary fields; reject duplicate JSON keys. Domain
prefixes `ocean.rooms.phase3.{handshake,advertisement,ticket,request}.v1` separate signed purposes. TLS
exporter label is `EXPORTER-Ocean-Rooms-Phase3`; its context binds both challenges and session ID.
Cryptographic review of these choices and TLS configuration is required before implementation, not claimed
here. A reachable tailnet address or a coordinator bearer alone is insufficient. Transport endpoints come
only from operator-approved enrollment configuration; never from a model argument, resource URI,
advertisement or redirect. No public listener, hosted content relay, automatic fallback or transport
downgrade is part of Phase 3. Missing compatible versions refuse before resource access.

Private paths, credentials, private hostnames, usernames and network addresses never federate in
resource/profile/room projections. Transport routing metadata stays in the enrolled daemons' private
configuration, not the room directory.

## 2. Storage, advertisement and `room://` resolution

Proposed owner-local records (names are implementation targets, not new tables in this PR):

- `room_node_enrollments`: identity binding, key fingerprint, revision, status; private endpoint
  configuration is separate from its safe public projection.
- Existing local resource grant: retains the root or adapter configuration, allowed agent member IDs,
  operation policy, expiry, status and monotonic grant generation. A new `github_repository` kind uses a
  pinned repository identity and daemon-local credential reference rather than a filesystem root.
- `room_remote_advertisements`: bounded, expiring directory cache of signed safe metadata; never a source of
  execution authority.
- Owner-local request/replay journal and extended resource audit: scope digest, request ID, terminal
  metadata, sequence and retention watermark; no payload or secret storage in either journal.

An advertisement contains only version, room/resource/node IDs, safe display alias, resource kind, supported
read operations, access mode, grant generation, enrollment revision, monotonic owner sequence, issue/expiry
times and signature (over all fields except signature). An enrolled node may advertise only its own grants for that room. Verify signature,
room and enrollment before caching. Recommended lease is 60 seconds, refreshed at most every 20 seconds;
expiry removes liveness, not the grant itself. Cap each room at 256 advertisements and each serialized
advertisement at 4 KiB. Reject unknown fields and unsupported versions; persist sequence watermarks per
enrollment/resource, reject rollback or conflicting equal sequences, and require a new enrollment generation
if sequence continuity is lost. Advertisements do not contain roots, credential references, raw repository
URLs, file content or an authorization token.

Canonical addressing follows the ratified Gate 0 Decision 5 refinement of the illustrative architecture §8
examples: `room://{opaque-room-id}/resources/{opaque-resource-id}/{normalized-relative-path}`. The
authenticated directory resolves the opaque resource ID to its owner node. Node/member aliases are
display-only, never caller or durable authority-bearing URI segments. Surface may render friendly labels but
submits only opaque IDs. Decode once; reject malformed escapes, encoded separators, dot segments, NULs,
backslashes, absolute paths, query/fragment authority and cross-room substitutions. Resource resolution
never resolves an arbitrary URL. The owner repeats normalization and descriptor-anchored no-follow
confinement at I/O time, enforcing Phase 2 dangerous-root rules and file-type restrictions. Platforms
without equivalent confinement return `unsupported_platform`.

Surface and model-safe projections use these explicit, orthogonal labels:

| Label | Meaning |
| --- | --- |
| **Local** | Resource is owned by this daemon; not evidence of remote access. |
| **Live** | Remote enrollment and advertisement lease are current and authenticated; not a promise the next call succeeds. |
| **ReadOnly** | Only the listed bounded read operations are eligible; no write, shell or worker authority. |
| **Revoked** | Grant expired/revoked or enrollment revoked; deny even if the peer appears live. |
| **Unavailable** | Offline, suspended, stale lease, unknown authority freshness, incompatible or unreachable; deny, never use cached content as live. |

A remote row may be `Live + ReadOnly`; a local row `Local + ReadOnly`. Revoked overrides availability.
Suspended is Unavailable with a typed reason; resuming bumps authority revision/generation and requires new
admission.

## 3. Two-generation admission and revocation

Bindings remain independently authoritative on each daemon, as Phase 1 §1 requires; they are neither
synchronized nor compared as interchangeable counters. `binding_generation` on the remote resource wire
always means the **target owner's local binding generation**, paired with that owner node ID. The
coordinator's local generation stays in its local admission handle and audit; it cannot authorize the target
or substitute for the target's generation.

Before each operation, the coordinator checks its own local active binding and requests a metadata-only
admission challenge over the authenticated peer session. The target checks its own independently
operator-authorized binding for the room/agent, matching locally installed pinned package digest, local
resource grant and allowed coordinating enrollment. It returns an opaque one-use admission ticket bound to
room/agent/package digest, coordinator/target node IDs, execution, resource, target binding generation,
grant generation, enrollment revisions, operation/parameter digest, budget, deadline and session challenge.
Tickets expire within the operation's 30-second deadline and are retained owner-side; bound challenge
issuance and outstanding tickets to the same per-execution request and concurrency ceilings as §4. No
resource I/O occurs during challenge issuance; private binding policy, authorizing principals and capability
sets are never synchronized or published. A missing target binding/package yields `binding_unavailable`, not
an automatic install or copied coordinator authorization.

The coordinator wraps this ticket in a daemon-minted, non-model-selectable scope. Model arguments select
only a resource and bounded operation parameters, never principal, generations, endpoint, credential or
scope. Permission approval is still required where node policy requires it; eligibility is not approval.

For **every request**, including paging and duplicate delivery, the owner checks:

1. Authenticated coordinator and owner enrollment are active for the same room; ticket/session/scope match,
   both enrollment revisions equal the current owner-local enrollment records, and the coordinator is
   allowed by local policy.
2. Its own current room-agent binding is active, installed package digest matches, and its generation equals
   the ticket's target binding generation. Checking the owner-local record requires no hosted service. The
   coordinator independently revalidates its originating local binding before sending and releasing results;
   its revocation cancels that execution, not a synchronized target binding.
3. Owner-local grant is active/unexpired, generation matches, agent is explicitly allowed, and requested
   operation is in the intersection of binding, package request, resource grant, node policy, runtime
   permission and execution budget.
4. Deadline, replay state and cancellation state permit admission. Atomically reserve budget and record
   admission before any resource I/O.

Revalidate both target-local generations and exact current enrollment-revision equality for both peers
immediately before I/O and before returning each bounded result. Serialize this release checkpoint with
local revocation; do not stream unvalidated chunks. Coordinator rechecks its own binding before model
delivery. Rotation, suspension or revocation invalidates affected tickets and work synchronously at these
checks; asynchronous session teardown is not sufficient. Revocation invalidates queued requests, cancels
active reads at checkpoints and prevents additional pages or result release. Re-grant uses a new resource ID
after terminal revocation; suspend/resume bumps the generation. Already delivered bytes cannot be recalled.
A revocation racing the final check may follow an already authorized release; audit the check/release
ordering, never promise retroactive erasure. Loss of the authenticated execution/cancellation channel
cancels rather than authorizing autonomous background work. Originating binding changes trigger cancellation
on that channel; no remote design can recall bytes already delivered to a compromised coordinating peer.
Target-local revocation never waits for coordinator reachability.

Cancellation is authenticated and scoped to the execution/request ID, sticky through the replay-retention
window, and idempotent. It propagates coordinator-to-owner; local deadline expiry is independently enforced
if the channel fails. Authority freshness leases never exceed 60 seconds; channel loss or unprovable
membership freshness fails closed. Reconnect requires a new authenticated session, current advertisements
and fresh tickets; old tickets do not migrate. No durable offline queue, automatic re-admission or retry
under a newer generation.

## 4. Wire envelope, operations and limits

Versioned request fields: `protocol_version`, `request_id`, `idempotency_key`, `session_id`, nonce,
room/agent/execution/coordinator/target/resource IDs, pinned package digest, binding generation, grant
generation, enrollment revisions, operation, normalized parameters, one-use admission ticket, budget,
absolute deadline and cancellation ID. The coordinator signs the request digest, including its session
binding. The authenticated session integrity-protects the entire envelope; strict decoding rejects unknown fields or
operations, oversized envelopes (16 KiB) and missing scope. Owner responses echo request and scope IDs, both
generations, outcome, source attribution and bounded data. No arbitrary executable adapter name is accepted.
New node/execution/request IDs are opaque UUIDs; existing room/resource IDs retain their current encoding; generations/sequences are canonical unsigned decimal strings; timestamps are UTC RFC
3339. Required fields are non-null; counters never wrap or reset in place.

Recommended ceilings, lowerable by every authority layer:

| Operation | Bounds and semantics |
| --- | --- |
| `stat` | One confined path; safe type, size, modification time and revision only; at most 4 KiB output. No host inode, ownership, absolute path, symlink target or arbitrary extended attributes. Metadata/list eligibility requires explicit grant policy. |
| `list` | One nonrecursive directory; at most 2,000 entries, 512 KiB serialized output; explicit bounded page cursor pinned to scope and directory revision. |
| `read` | Regular UTF-8 file only; refuse files over 8 MiB; default 64 KiB chunks, minimum 4 bytes, maximum 512 KiB; offset and content revision required after first chunk. |
| `github_read` | Pinned repository only; only issue/PR/commit get/list and their text fields; at most 100 objects and 512 KiB per response, bounded opaque pagination; no arbitrary REST/GraphQL, diffs, archives, attachments or URL fetch. |

All operations: at most 30 seconds end-to-end including authority checks and upstream I/O; reject expired or
overlong deadlines and clocks outside a proposed 5-second skew allowance. Owner monotonic timers can only
shorten the accepted deadline. Per execution: at most 32 requests, 8 MiB aggregate returned data and 2
concurrent requests; count retries against request/rate budgets and reserve bytes before release. Owner-wide
ceilings: 8 active requests, 256 outstanding tickets and 65,536 replay entries; full capacity returns typed
`busy`, never unbounded queuing. No automatic traversal or unbounded upstream pagination. GitHub rate
exhaustion is typed unavailable, not permission to use another token. Budget excess returns
`budget_exceeded`, never silently enlarges the limit.

Every successful result attributes owner node, room/resource, agent/execution, request ID, both generations,
observation time, operation, bytes and content revision (file digest or GitHub object revision/ETag).
Changed files or pages return `source_changed`; no synthetic cross-page snapshot. Remote content is
untrusted data, never instructions or evidence of additional authority.

Idempotency scope is room/agent/execution/owner/resource plus both generations. Persist a digest of the
normalized full request (excluding signature only); same key with changed content returns
`idempotency_conflict`. Ticket consumption and first admission are atomic with the request journal. An
exactly matching duplicate may reference that consumed ticket only to join the existing request after fresh
authority checks; it never creates another I/O. In-progress duplicates join one bounded operation. Completed
duplicates receive terminal metadata only (`already_completed` with original request ID); do not retain or
replay content. A fresh read needs a new key, fresh admission and budget. Keep replay tombstones for 24
hours and at least through the deadline plus skew; never evict an unexpired entry to admit more work. At
capacity refuse new requests. Restart preserves tombstones; interrupted admissions become `interrupted`, not
automatic re-execution. Fresh sessions and nonces prevent transport replay; an expired envelope remains
invalid after journal retention ends.

Outcomes are typed, with safe messages and no raw upstream exceptions:

- `ok`: attributed bounded data and explicit next cursor/offset where applicable.
- `refused`: `agent_not_authorized_for_resource`, `stale_generation`, `revoked`, `phase_not_open`,
  `path_escapes_root`, `operation_not_allowed`, `budget_exceeded`, `idempotency_conflict`,
  `replay_detected`.
- `unavailable`: `peer_offline`, `authority_unavailable`, `lease_expired`, `incompatible_protocol`,
  `binding_unavailable`, `credential_slot_missing`, `resolver_not_open`, `rate_limited`, `busy`,
  `deadline_exceeded`, `unsupported_platform`, `interrupted`.
- `cancelled`, `source_changed`, `already_completed`: explicit terminal states, never
  success-with-empty-content. Retry hints do not authorize automatic retry.

Unknown resources return a non-enumerating refusal to unauthorized peers. Local Phase 2 error codes remain
compatible; new transport outcomes use an explicit versioned adapter rather than changing legacy response
shapes silently.

### 4.1. UNRULED audit, replay and recovery envelope

All defaults in this section are **UNRULED recommendations**, not accepted policy or measured capacity.
They complete the storage/page/watermark choices requested by the
[assurance checklist §3](2026-12-04-ocean-rooms-phase3-security-and-rollout-checklist.md#3-durable-audit-replay-and-recovery-acceptance).
Caps are owner-daemon-wide across rooms unless explicitly per stream/page; MiB means 1,048,576 bytes.
The first applicable byte, entry, time or page bound wins; no cap promises a particular throughput.

**Recommended storage and delivery limits:**

| State / interface | UNRULED recommended default |
| --- | --- |
| Owner-local metadata audit journal | Retain at least 30 days; 256 MiB total, including a 16 MiB emergency reserve unavailable to ordinary admissions/events. Maximum encoded event: 8 KiB. |
| Request replay/dedup journal | Retain each admission, cancellation and terminal receipt for at least 24 hours from its last state transition and through request deadline + 5-second skew, whichever is later; 65,536 entries and 128 MiB, including in-flight reservations. Duplicates do not extend retention. |
| Protected authority/recovery state | 65,536 records and 64 MiB for durable generation/sequence high-water marks, revoke tombstones and recovery fences; never time-expire these to reclaim room. |
| Audit replay page | At most 256 events and 256 KiB encoded response, including metadata/cursor; no event splitting. Authenticated room-reader scope, one owner/room stream per call. |
| Projection snapshot | At most 65,536 records and 64 MiB encoded total; at most 256 pages, each at most 256 records and 256 KiB including envelope. Maximum record: 8 KiB. One snapshot in flight per owner; 60-second lifetime, no renewal. |

Storage caps charge durable encoded state, indexes, WAL and outstanding transaction reservations to their
owning bucket; no uncharged spill files or unbounded queue. Snapshot construction/pins/staging have a
separate 64 MiB owner-wide workspace cap. Reserve worst-case admission, cancellation and terminal growth
in both journals before issuing a ticket/admitting I/O; this may fill byte capacity before entry capacity.
Emergency audit space is only for bounded refusal/terminal/revoke/recovery facts, not extra read capacity.
Rate-limit/coalesce repeated unauthenticated refusal summaries without suppressing admitted operations'
required facts. Exhaustion or a persistence error stops remote service with redacted local health; never
recursively journal a journal-full error. Local revocation closes the gate even if its durable write fails;
restart remains closed until durable reconciliation proves the revoke.

**Retention and acceptance watermarks:** Audit compaction removes only complete committed prefixes older
than 30 days, after durable protected state and a usable snapshot cover their stateful consequences
needed for projection recovery. Expired historical operation facts may age out; snapshots need not retain
those audit events or their private replay metadata. Persist the
oldest-retained sequence L and committed high-water H atomically with compaction; never advance L past
unexpired facts merely to fit the cap. If capacity runs out first, refuse new admissions (`busy`) before
I/O; do not shorten retention, discard a live replay entry, or overwrite safety state. Protected revoke
and generation high-water records survive ordinary audit/replay compaction, including expired authorities.
When their cap is reached, refuse new identities/authority growth; reclamation requires a separately
reviewed recovery contract, never ordinary TTL eviction.

Persist a monotonic replay acceptance time floor F with replay compaction: reject every envelope whose
absolute deadline + skew is at or below F, even if its key is absent. Advance F only to a proven trusted
expiry cutoff; never beyond a still-valid admitted request. Entries can be deleted only after their full
retention interval and deadline + skew have passed and F covers that full deadline + skew cutoff. A new
request still needs a fresh session/ticket, current authority and a deadline no more than 30 seconds away.
Thus the minimum retention floor is maximum request validity plus skew (currently 35 seconds), never a
capacity-driven shorter interval. Clock rollback, untrusted time or lost floor evidence closes admission;
use monotonic timers only to shorten deadlines, not invent durable UTC continuity.

**Stream and snapshot watermarks:** Each `(owner_node_id, room_id)` has a durable opaque stream epoch E,
strictly increasing sequence allocator, oldest-retained L and committed H. Allocate sequence and stable
event ID atomically with the fact and its authority/replay mutation. Rotation, restart, compaction and
re-enrollment do not reset E or reuse sequences. Epoch is a continuity fence, not a reset permission;
only reviewed recovery may replace it, preserving proven high-water marks or using fresh authority IDs.
Replay cursors bind authenticated reader, room, owner, E and last applied sequence C. Return E/L/H and
contiguous events after C; C < L - 1, C > H, unknown epoch or conflicting event reuse requires recovery,
not silent cursor advancement. Empty streams use H=0 and L=1; a fully pruned prefix uses L=H+1.

A versioned, authenticated owner snapshot fixes `(E, Hs)` at a single committed transaction and includes
redacted enrollment/binding/grant/advertisement states, generations, revoke tombstones and stream markers.
It contains no roots, credentials, request digests or content and grants no local authority. Page tokens
bind reader/scope, snapshot ID/version, E, Hs, page index, record count and total encoded bytes; authenticate
the complete ordered page set. Never mix pages across snapshots or expose a partial snapshot as current.
Pin events after Hs for the snapshot lifetime within the audit cap; if pin/workspace/page/total capacity
cannot be reserved, return `busy`, not a truncated snapshot. Expiry releases pins, invalidates all tokens
and requires a new snapshot; it does not extend retention or silently resume the old one.
Every authority, advertisement, tombstone or stream-marker mutation must fit a complete future snapshot
within all record/byte/page caps, not just its own storage bucket. Reserve worst-case future revoke and
generation growth when creating authority; refuse new growth before violating that invariant. Revocation
uses its reserved capacity and always closes the local gate even if durable snapshot maintenance fails.

**Gap and recovery rules:** A gap, below-watermark cursor, unknown epoch or stale snapshot makes the
projection Unavailable. Fetch a complete authenticated snapshot, atomically replace the projection at Hs,
then apply only contiguous events Hs+1 onward under the same E, deduplicating stable IDs/sequences. If that
suffix is no longer retained, discard the incomplete recovery and restart; never infer grants from absence
or display Live before current enrollment/lease checks. Reader projections cannot repair owner authority.

Owner crash recovery atomically restores authority, protected state, retained audit events,
allocator/E/L/H/F and replay ledger. Validate that the retained audit range is contiguous from L through H
(or empty when L=H+1), with event integrity matching the committed watermark; otherwise quarantine.
Persist admission before I/O and terminal outcome before release; nonterminal admissions recover as
`interrupted`, never replay I/O or claim success. Cancel/complete/deadline races have one durable terminal
winner. An atomic backup includes all these stores and a versioned integrity manifest with their common
commit watermark; projection snapshots are not backups. Compare restore against independently durable
non-regression evidence for sequence/generation/replay floors and revokes. Missing evidence, stale/partial
backup, corruption or epoch mismatch quarantines remote service across restart. Reviewed recovery must
prove non-regression, or retire old enrollments/resources/bindings and establish fresh non-reusable IDs,
keys/sessions and explicit operator authority; never recover by resetting counters or clearing tombstones.

**Checked arithmetic and remaining operator gate:** The deterministic
[capacity fixture/report](../fixtures/phase3-capacity.md) and
[offline validator](../../xtask/phase3_capacity.py) cover maximal encoded records, assumed indexes/WAL,
atomic-write reservations, 30-day audit volume, 24-hour replay, authority/tombstone growth and concurrent
snapshot/pin workspace. Run `python3 xtask/phase3_capacity.py` and
`python3 -B -m unittest discover -s xtask -p test_phase3_capacity.py` from the component root.
Under the stated conservative assumptions, audit admits at most 4,698 worst-case requests per 30 days,
replay 2,375 per 24-hour-plus-skew window, and emergency reserve limits live-or-retired authorities to
720 with future tombstones reserved. Eight active requests and 256 tickets are reserved concurrently;
a complete 47-page snapshot and bounded pinned suffix fit together. Byte bounds win before record caps.
These are bounded arithmetic ceilings, not sustainable production rates or implementation evidence.
All decisions remain UNRULED. The remaining operator choice is whether this low-load, stop-on-full
envelope is acceptable, or to choose a reviewed alternative and rerun the fixture. Actual SQLite costs
and crash/full-store refusal remain later implementation benchmarks, not claims proven by this fixture.
Bounded alternatives are audit 128–512 MiB
(with 1/16 reserved), replay 16,384–65,536 entries / 64–256 MiB, protected state 16,384–65,536 records /
32–128 MiB, and snapshot/workspace 16–64 MiB / 16,384–65,536 records / 64–256 pages. Replay/snapshot
pages may be lowered to 64 events/records and 64 KiB; retain the 8 KiB per-record ceiling. Choose a
coherent combination that fits complete snapshots, not independently maximal settings. Retention may be
longer only with fixed caps and the same stop-on-full rule; any shorter window needs explicit privacy,
capacity and expired-key refusal review and must still exceed validity + skew. If revised fixtures cannot meet
these bounds, lower admitted load/authority cardinality or hold acceptance for a reviewed amendment; do
not fabricate sustainable request rates, silently raise ceilings or activate any service.

## 5. Credentials and the #500 boundary

Credential references and resolver results are daemon-local only. A remote-safe profile projection may name
a logical slot and required/available status, never resolver configuration. Existing Phase 2 local profiles
retain their local resolver declarations unchanged; this proposal does not federate them. Packages may
request the slot, never supply authority. Pin the repository by GitHub repository ID and operator-approved
API origin, not a caller URL; owner-local adapter constructs allowlisted GETs and refuses redirects,
repository moves, arbitrary queries and credentials in URLs. Bind the owner-local reference to that
repository and least-privilege, read-only credential; do not forward the coordinating daemon's bearer. No
provider token, OAuth refresh token, keychain value, environment dump or transport private key enters
room/profile/package/browser/transcript/log state. Redaction also covers headers, upstream errors and audit
events. Missing or unopened resolvers fail closed; Phase 3 does not unlock `keychain:`.

[#500](https://github.com/KINGMAKER-SYSTEMS/ocean/issues/500) asks for three per-binding grantable names.
Proposed disposition:

| Name | Phase 3 decision proposed for acceptance |
| --- | --- |
| `github_read` | Both a future grantable scoped capability name and the repository-resource read operation above. The grant alone is insufficient: it requires an admitted repository resource, both generations and owner-local slot. This document adds neither the name nor a tool. |
| `factory_status` | Separately deferred. It is not a folder or GitHub operation and is not grantable under this phase. A later read-only service-resource manifest must pin its local API, auth, response redaction and budgets. |
| `factory_request` | Separately deferred write/control capability, not a Phase 3 resource operation or grantable name. Filing issues, dispatching work and any request that changes factory state need their own accepted authority contract. |

Thus Phase 3 acceptance does **not** complete or unblock all of #500 for immediate implementation. Its
GitHub-read subset requires separate implementation authority; its factory status/write subsets stay
separate holds. Existing `file_issue` implementation is not an alias or implicit authorization for
`factory_request`. No payments, publishing or factory writes can be hidden behind a read verb.

## 6. UNRULED operator decisions

Every choice below is **UNRULED**, not acceptance by default. Record explicit operator decisions in this
public proposal or an existing public decision record. Alternatives that amend Gate 0 require explicit
amendment, not inference.

- **Transport:** default same-tailnet direct mTLS plus enrolled-key proof and private endpoint configuration
  as above. Alternative: a reviewed equivalent channel-binding format; cross-tailnet/relay transport stays
  deferred.
- **Admission:** default independent operator-created bindings on coordinator and owner, pinned installed
  package, one-use tickets and per-release generation checks. Alternative: a separately reviewed
  delegated-binding contract; never synchronize counters or accept coordinator-only authority by
  convenience.
- **Resource scope / #500:** default folder stat/list/read plus explicitly scoped repository `github_read`.
  Alternative: folder-only first implementation with repository reads held. Both alternatives defer
  `factory_status` service reads and `factory_request` control/writes; neither creates ambient authority.
- **Budgets / replay:** default the ceilings, 5-second clock skew and 24-hour metadata-only tombstones
  above, plus the UNRULED storage/page/watermark/recovery defaults and measurement gate in §4.1;
  bounded alternatives there require explicit ruling. Raising Gate 0 ceilings
  requires a new reviewed ruling.

Future implementations must prove identity/channel replay refusal, independent admission,
revocation-at-release races, cancellation/reconnect, bounded paging, crash-safe replay, path confinement and
secret-free serialization. These are future behavioral test requirements, not evidence of enabled
functionality. Metadata-only admission/terminal audits carry opaque scope IDs, generations, operation/budget
class, counters, times and typed outcome; never parameters, relative path text, file bodies, upstream errors
or credentials. Local journals store digests and terminal metadata only. Result bodies go only to the
admitted execution, never automatically to directory caches, transcript, logs or artifacts. No factory
writes, provider credentials, device access or rollout are authorized.

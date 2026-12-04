# Ocean Rooms Phase 3 — security and rollout acceptance checklist

**Status:** Proposed — awaiting operator acceptance
**Date:** 2026-12-04
**Scope:** standalone assurance and implementation planning for node identity and read-only remote resources.

## 1. Authority boundary and predecessors

Read the accepted [distributed-workspace architecture](2026-08-16-ocean-rooms-distributed-workspace-architecture.md),
[Gate 0](2026-08-17-ocean-rooms-gate0-decisions-and-threat-model.md),
[Phase 1](2026-08-25-ocean-rooms-phase1-room-agent-authorization-manifest.md), and
[Phase 2](2026-09-08-ocean-rooms-phase2-room-profile-and-contributed-folders-manifest.md).
Their accepted invariants remain controlling; this checklist does not amend them.
PR #613 draft sections 6–10 are reference material, not accepted decisions.
This proposal stands alone and depends on no parallel proposal landing first.

**Stop gate:** before implementation, obtain explicit operator acceptance of both
this security checklist and a separately reviewed Phase 3 authority/wire contract.
That contract must resolve identity proofs, cryptographic algorithms/envelopes,
rotation/recovery, authenticated caller admission, canonical request binding,
version negotiation, operation schemas, leases, budgets and exact failure semantics.
Acceptance or merge of this document alone changes no capability set and enables
no remote call. Independent security review is not operator authorization.

Everything below is a **proposed future requirement**, not shipped behavior or an
executable Phase 3 test suite. Unchecked boxes are evidence gates, not permissions.
No code, workflow, configuration, credential, deployment, device, RoomStage/TUI,
mandatory Stitchpad, or fake-control changes belong to this proposal.

## 2. Proposed contract assumptions to verify, not infer

- [ ] Human-owned enrollment binds room/member/node, protected Ocean device-key
  possession, authenticated same-tailnet peer and monotonic enrollment generation.
  Neither tailnet address, room bearer, coordinator nor advertisement grants access.
- [ ] Enrollment/rotation/revocation and local authority mutations require the
  authenticated local operator, room-role checks, replay-safe approval and Phase 1
  browser anti-CSRF boundary; loopback reachability and peer credentials do not suffice.
- [ ] Target-local authority intersects current membership, binding/package digest,
  resource grant, node policy, requested capability, runtime decision and budget.
  Source assertions cannot manufacture a binding on the owner. The authority/wire
  contract must explicitly reconcile independently owned binding generations.
- [ ] Each request binds source/target, room/agent/resource opaque ids, enrollment,
  binding and grant generations, request/idempotency ids, canonical operation digest,
  deadline and budgets to authenticated proof. Unknown or mismatched fields fail closed.
- [ ] Folder operations are only bounded `stat`, nonrecursive `list` and `read`;
  no workers, shell, writes, patches, installs, bulk transfer or offline execution queue.
  Gate 0 ceilings still apply: 8 MiB/file, 32 MiB aggregate result, 2,000 listing
  entries, 30-second operation deadline, authority leases at most 60 seconds;
  no redirects, automatic retries or recursive delegation. Lower limits are allowed.
- [ ] Owner-local revocation blocks new reads immediately; connected cancellation
  and generation checks prevent further chunks/results escaping after revocation.
  Partitioned authority expires, never extends itself; refresh failure stops work.
- [ ] `github_read` remains only a proposed future scoped repository-read grant
  and operation, requiring its own accepted scope and separate gate. A profile
  `RepoRef`, credential-slot presence or folder grant is not repository authority.
  `factory_status` and `factory_request` stay deferred; no factory writes in Phase 3.

## 3. Durable audit, replay and recovery acceptance

### Event vocabulary and privacy

- [ ] Fixed-schema events cover enrollment requested/approved/refused, key rotation,
  suspension, revocation and recovery; advertisement published/refreshed/expired/
  withdrawn/rejected; operation admission/refusal/start/completion/cancellation/
  timeout; and replay hit/mismatch/expired, reconciliation gap/snapshot and restore.
  Include binding/package-stale and grant/create/suspend/resume/revoke/re-grant
  transitions with their generations in the same atomic journal/snapshot coverage.
  Record cancellation requested separately from the winning terminal outcome.
- [ ] Allowlist metadata only: opaque room/owner/node/agent/resource/request ids,
  event class, enrollment/binding/grant generations, operation/budget class, typed
  reason/outcome, timestamps and bounded counters. Correlate source and owner
  decisions without claiming a global ordering or treating source audit as authority.
- [ ] No paths (including relative paths), content, prompts, credentials, headers,
  URLs, hostnames, addresses or raw upstream errors in audit, replay, telemetry or
  Surface. User-controlled labels are Surface-only under §4. Canonical operation digests
  used privately for replay must not become public path/content fingerprint oracles.
  New public digest fields require explicit review; Phase 2 history is not rewritten.

### Ordering, deduplication and revocation

- [ ] Owner store allocates a durable, strictly increasing sequence per
  `(owner_node_id, room_id)` stream in the same transaction as the audit fact and
  authority/journal mutation. Never reset or reuse sequence numbers on restart,
  re-enrollment, compaction or rollback. Rotation preserves stream continuity.
- [ ] Deduplicate inbound facts by owner/room/sequence and stable event id;
  identical delivery is harmless, conflicting reuse is rejected and reconciled.
  Only authenticated owner facts can advance that owner's projection cursor.
- [ ] Operation replay ledger binds idempotency key to source, target, room,
  generations and private canonical digest. Exact duplicates return a redacted
  receipt/status, not cached file content or renewed authority; changed payload
  under the same key refuses. Duplicates never repeat resource I/O.
- [ ] Keep generation high-water marks and revoke tombstones for enrollment,
  binding, grant and advertisement identities. Revoked ids cannot resurrect;
  re-grant/re-enrollment creates fresh authority. Delayed advertisements cannot
  overwrite revocation, even after ordinary event retention expires.
- [ ] Contract fixes bounded replay TTL, dedup capacity, maximum request lifetime
  and clock-skew tolerance. A request outside its lifetime or below a retained
  replay acceptance watermark refuses; eviction must never make an old key new.
  If safe bounds cannot be maintained, stop admission rather than evict unsafely.

### Retention, reconciliation and crashes

- [ ] Publish redacted oldest-retained and committed high-water sequence markers
  plus a versioned snapshot watermark. Replay has fixed page/byte bounds and
  authenticated room-reader scope, not a global all-rooms feed.
- [ ] On a gap, unknown stream epoch or cursor below retention, mark projection
  Unavailable; fetch an authenticated owner snapshot including tombstones and
  generations at watermark H, then apply contiguous events after H. Do not infer
  grants from missing events, silently skip gaps, or use a snapshot as local authority.
- [ ] Atomically journal admission before resource I/O and persist terminal outcome
  before releasing a result. Crash between them recovers as interrupted/unknown,
  never success and never automatic re-execution; require fresh explicit intent.
  Deadline/cancel/complete races produce one durable winning terminal state.
- [ ] Audit persistence failure (disk full, corrupt store, transaction failure)
  refuses admission before I/O. No unaudited result release on terminal write
  failure. Use bounded reserved capacity for refusal/terminal/revoke facts;
  exhaustion stops remote service and raises redacted local health, not recursion.
  Revocation must still close the local gate if persistence fails; keep service
  closed across restart until durable revocation/authority reconciliation succeeds.
- [ ] Backups atomically include authority generations, tombstones, audit sequence
  allocator, replay ledger and watermarks. Stale/partial restore is quarantined:
  no remote admission until reviewed recovery proves non-regression against durable
  high-water evidence or fresh non-reusable authority under the accepted contract.
  Do not invent safe counters from an older backup. Test crash/restart/restore at
  every transaction boundary using disposable fixtures.

## 4. Redacted Surface projection

- [ ] Daemon emits an allowlisted DTO: opaque ids, approved safe alias, owner label,
  generations, status/reason enums, bounded freshness and replay watermark.
  Normalize, length-bound and safely render all aliases/owner labels; omit paths, peer addresses, credential resolution
  values, request headers, content, raw errors or private replay digests.
- [ ] Render **Local** for owner-local custody, **Live** only for current authenticated
  reachability, **ReadOnly** for effective eligible read operations, **Revoked** for
  terminal authority loss, and **Unavailable** for expired/unknown/unreachable state.
  These are separate dimensions: Live is not permission; Local is not remote access.
  Revoked takes precedence over stale Live; Unavailable retains a typed reason
  distinguishing offline, unreachable, denied, suspended, stale and unsupported.
- [ ] Surface renders daemon truth and gathers intent; it never grants authority,
  refreshes a lease optimistically or treats a button/alias/profile as approval.
  Pending intent remains pending until authenticated daemon confirmation. A stale
  snapshot cannot enable a read or hide revocation. No fake or inert grant controls.

## 5. Threat → mitigation → focused future fixture test

| Threat | Required mitigation | Focused fixture evidence |
| --- | --- | --- |
| Compromised peer/coordinator | Dual peer/device proof and target-local intersection | Valid room bearer/wrong device; valid device/wrong peer; neither admits |
| Replay | Bound digest/key, deadline and durable acceptance watermark | Duplicate after crash does no I/O; changed payload and pruned old key refuse |
| Stale binding/grant generations | Exact generations at admission and before each result chunk | Revoke or rotate between chunks; no further bytes; old request refuses |
| Confused deputy | Explicit room/resource scope; no ambient cwd/token/tool fallback | Cross-room id and absent grant fail despite privileged daemon environment |
| SSRF/path escape | Enrolled peer destination only; no caller URL/redirect; owner handle confinement | DNS/redirect substitution, absolute/traversal paths and symlink-swap race refuse |
| Forged advertisements | Authenticated owner, sequence/generation checks and tombstones | Other owner signature, reordered stale publication and revoked alias cannot revive |
| Denial of service | Per-node concurrency/rate caps, bounded queues and backpressure | Flood reads/events/reconnects; memory stays bounded and revocation still closes admission |
| Partial network failures | Bounded leases/deadlines, no offline queue; gap/snapshot recovery | Drop ACK, partition, reorder and reconnect: no duplicate I/O or false Live/success |
| Content/secret exfiltration | Read scope/budgets; no secret capability; redacted metadata | Canary paths/tokens/headers/upstream errors absent from all projections/audit; over-budget result refuses |

Read authorization intentionally returns selected permitted content, not arbitrary
secret access; pattern redaction is not a confidentiality boundary. Test denied
secret-bearing roots/files, cross-resource prompt injection, and destination limits.
Also inject journal-full/corrupt-store failures, terminal races and stale backup
restores; assert fail-closed service, stable counters and no sensitive serialization.

## 6. Proposed implementation ownership and ordered holds

Paths below are relative to `platform/ocean-os/`, except the explicit Surface path.
New modules are proposals, not claims that files or tests already exist.

1. **Hold: accepted contracts and independent security/cryptographic review.**
   Resolve all UNRULED decisions; revalidate Phase 1/2 generation/revocation gates.
2. **Store/enrollment/journal, no transport.** `crates/ocean-store/src/lib.rs`
   and its schema/migrations; daemon `crates/ocean-daemon/src/room_federation.rs`
   and proposed sibling `room_nodes.rs`. Prove atomic journal, replay, tombstones,
   additive/idempotent migration, backup and crash behavior before network work.
3. **Authenticated metadata only.** Proposed daemon siblings `room_node_transport.rs`
   and `room_remote_resources.rs`; prove peer binding, version refusal, authenticated
   advertisements and snapshot/gap handling. Metadata availability enables no reads.
4. **Folder reads.** Daemon `room_resources.rs`, store resource authority, and
   `crates/ocean-agent/src/room_resources.rs`; prove per-call generation intersection,
   confinement, budgets, cancellation and redaction before enabling read dispatch.
5. **Separate GitHub hold.** Proposed daemon `room_github_read.rs` with
   `room_agent_authority.rs`/`room_profile.rs`; only after scoped repository-read
   authority, local credential custody, fixed upstream endpoints and response bounds
   are independently accepted/tested. No profile-derived token or factory operation.
6. **Truthful presentation.** Repository-root
   `apps/ocean-surface/crates/ocean-surface-ui/src/rooms_workspace/`; implement only
   reviewed redacted DTO/state fixtures, then separately review cross-layer behavior.

- [ ] Separate default-off transport, folder-read and GitHub-read gates; transport
  alone permits no resource call, folder enablement never enables GitHub. Unknown
  gate/version/operation refuses. Gate state is node-local, not federated authority.
- [ ] Each stage supplies fixture-only focused tests and independent exact-candidate
  review; attach commands/results and migration/old-reader evidence before advancement.
  Fixtures use synthetic keys, peers, repositories and disposable stores; no live
  tailnet, GitHub call, credentials, production database or device mutation.
- [ ] Additive compatible migration preserves existing local Rooms behavior and
  explicit denial defaults. Test old readers against upgraded fixtures: they must
  not interpret new projections as grants or reopen permissive remote paths.
- [ ] Rehearse rollback by closing the three gates and stopping in-flight remote
  results; retain generations, tombstones, audit/replay journals and watermarks.
  Never drop/reset security state to downgrade. If an old binary cannot preserve
  these invariants, hold downgrade and keep remote service off; use a reviewed fix.
- [ ] No live pilot, deployment or capability enablement without separate explicit
  operator authority specifying nodes, room, scope, time bounds and rollback owner.

## 7. UNRULED operator decisions

| Decision | Recommended default | Alternative requiring explicit ruling |
| --- | --- | --- |
| Audit/replay retention | Local metadata audit: 30 days with a fixed byte cap; replay acceptance: 24 hours with a fixed entry cap; tombstones/generation high-water marks survive compaction | Shorter/longer bounded windows with capacity, privacy and expired-key refusal evidence; no unbounded ledger |
| Audit projection | Authenticated room readers see redacted status and bounded recent lifecycle facts, not a new unauthenticated audit feed | Operator-only audit view; any broader reader scope needs explicit privacy review |
| Rollout and holds | Ordered stages above, all three gates off, independent review at each hold; GitHub stays closed after folder acceptance | Defer GitHub entirely or split stages more finely; no bundled enablement or inferred live pilot |

Before acceptance, explicitly rule on the numeric storage/page caps and watermark/recovery details
proposed in [authority/wire manifest §4.1](2026-12-04-ocean-rooms-phase3-remote-resource-manifest.md#41-unruled-audit-replay-and-recovery-envelope),
including its remaining fixture measurement gate. That section traces §3's journal caps, reserves,
retention floors, protected tombstones/generations, stream/snapshot watermarks and gap/crash/restore
requirements to UNRULED defaults or bounded alternatives. It is not a separately accepted contract yet;
no checklist item is checked by this amendment. Retention must never undercut maximum request validity
plus skew or erase revoke/replay protection.

## 8. Validation of this proposal only

Currently executable checks: `cargo xtask docs-check` from `platform/ocean-os`,
local Markdown target/fragment verification, `git diff --check`, and final changed-line
count (target ≤250, hard limit <400 including indexes/event). Future fixture tests
above become implementation acceptance requirements only after the separate gates;
passing today's documentation checks proves neither remote security nor rollout readiness.

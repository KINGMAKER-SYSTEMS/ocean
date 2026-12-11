# ocean-store — Durable Rooms + Federation Store

## Purpose

SQLite-backed durability for persistent rooms: rosters, transcripts, room
access projections, the outbox, normalized federation mentions, local execution
bindings and replay decisions, attachments, profiles, resource grants and
participant retirement. One database file (`rooms.db`), one owning crate.

## Ownership

- **Scope:** `crates/ocean-store/`
- **Parent contract:** `../AGENTS.md` — read it first
- **Owns:** room/roster/transcript persistence, `room_access` + `outbox`
  durability, local and mirrored room read cursors, federation credential
  custody, producer counters, confirmed ingest, trigger-claim journal;
  local owner roles, agent authorization, immutable decision replay, attachment
  metadata, profiles, resource grants/audits and participant aliases
- **Does not own:** HTTP projection (daemon), federation network client,
  agent sessions/memory, Longhouse titles

## Local Contracts

- `room_store_owner.rs` holds cooperative inode-keyed shared locks for file-store openers and exclusive locks for a multiplayer daemon. Distinct paths to the same DB contend; SQLite uses a separate lock file so macOS SQLite's own file locking remains usable. The owner-only per-user lock directory is `/tmp/ocean-room-store-locks-<uid>`; lock files are retained to avoid unlinking live locks. Direct SQLite users, older binaries that do not participate, malicious same-user lock-file replacement, and unsupported non-Unix exclusive ownership are outside this contract. Verify `cargo test -p ocean-store room_store_owner::tests`.
- `SqliteRoomStore::has_multiplayer_exclusive_ownership` reports whether the supported file-store instance acquired the multiplayer exclusive owner lock; in-memory and ordinary shared opens do not grant it.
- `room_delivery.rs` retains a single-use, exact certificate/room delivery reservation until an explicit release. Its active-token lookup matches room, pin, node, user, member and generation but grants no authority without a live room check and connection fence. A replica persists the matching local release obligation before contacting ordering; its bounded recovery inventory remains readable through restart and pending revocation, and finishing requires the exact recorded pins and generations after an authenticated ordering acknowledgement. Database triggers refuse certificate revoke, roster removal/replacement, room close and factory-rule deletion while affected deliveries remain active, including after restart; trigger upgrades run atomically and preserve prior obligations. A release before its delayed reserve writes a tombstone so the reserve cannot later open. Unknown-token tombstones require a matching room member and are capped at 1,024 per room/certificate; exhaustion fails closed. The release pin must come from the live TLS connection; an acknowledgement is a cooperative replica assertion, not proof against a malicious peer. No network route relies on this module yet. Verify `cargo test -p ocean-store room_delivery::tests`.
- `room_authority.rs` stores explicit certificate-pin to node/user/member enrollments, roster-removal and room-close denies, and room/repository/harness factory rules in `rooms.db`. A certificate and node each have at most one live binding; exact enrollment retries are idempotent, conflicting bindings fail, and revoked certificate DER pins are permanently retired. Readmission requires a different certificate pin and generation; a different DER pin does not prove a new private key. The schema cannot reconstruct pins deleted before this migration, so historical revocations are not retroactively tombstoned. A revoke or authorized close first persists a pending deny; fresh lookups and bound transactions reject pending certificates, roster members, rooms and rules across restart until a retry finishes the change. Legacy and bound roster additions check the deny within their write transaction, so replacement cannot erase a pending revoke. The certificate-bound message, replication snapshot/submission, roster admission and work-intake variants recheck the exact binding and generation in the same transaction as roster validation and the operation. New bound work also checks its factory rule in that transaction; already accepted exact retries preserve their original receipt. The store does not authenticate connections or fence response delivery: daemon callers must obtain pins from live TLS and enforce permit lifetimes for reads and streams. Other mutations still require their own fresh checks.
- `room_trigger_delivery.rs` atomically snapshots bounded append-time policy and roster with each new ordering-node replicated human message. Only eligible Local, non-federated, non-quarantined rooms without pending roster/close changes enter global recovery inventory or can be claimed. Pending entries can be claimed once; claimed or held entries remain unavailable for automatic replay across restart. Only the daemon may execute turns and must settle or hold each claim based on known outcome. Verify `cargo test -p ocean-store room_trigger_delivery::tests`.
- `room_creation.rs` atomically creates a room with its human creator, admits a human only for a current human actor, and rechecks authenticated human message authors within the message-append transaction.
- `room_client_status.rs` resolves replica submissions only for the exact principal and body digest. Accepted replica receipts require the corresponding durable imported human message; active import holds and pending revocations deny the query. Its ordering-side lookup checks the current certificate generation and roster in the same transaction and returns only the original acceptance or exact durable cancellation, never a fabricated pending result. Callers must still fence response delivery and obtain fresh ordering-node authority. Verify `cargo test -p ocean-store room_client_status::tests`.
- `room_ordering_open.rs` reads at most 32 contiguous rows and 512 KiB of SQL-preflighted text with bounded room metadata and roster, exact current certificate/roster authorization, and truthful continuation in one immediate transaction. It rejects nonlocal/federated rooms, federated message history, persistent legacy quarantine and oversized rows; it returns raw rows that the daemon must project and fence. SQLite guards prevent a configured ordering room from gaining nonlocal state, federation credentials or federated messages. Migration persistently quarantines preexisting conflicts even if their visible metadata is later cleared; no automatic recovery exists. Verify `cargo test -p ocean-store room_ordering_open::tests` and `ordering_rooms_cannot_gain_federation_or_reactivate_legacy_conflicts`.

### Schema (private; consumers use APIs, never SQL)

- `factory_jobs` ties one job to a committed human message; exact retries are idempotent, conflicting retries fail. An immediate transaction claims a queued job once and records an attempt; only its assigned node can settle it. Unavailable attempts return to the queue; uncertain running claims remain held across restart. Job creation, claim and settlement atomically append `ocean-board` card events to the ordered room transcript under the synthetic bot author `ocean-factory`; results are included as bounded card comments. The ordering-node `submit_factory_message` atomically writes a roster-checked human transcript row, idempotent submission receipt and job; it requires the daemon to authenticate the source and enforce repo/harness policy. Existing `create_factory_job` is a separate operation; a recovery scan is not implemented.

- `factory_jobs.rs` also stores an optional finished-job merge lease. A lease is accepted only for a `done` result, with a nonzero SQLite-signed-range PR number and exactly 40 hexadecimal characters for each expected head/base OID; invalid leases refuse before any job, attempt or transcript write. Board moves follow the persisted job state: merge-pending and failed jobs stay in review, queued jobs return to backlog, and plain done completions move to done; only successful gate settlement moves a merge-pending card to done. Legacy stores gain nullable lease columns before the merge-pending index is created, preserving existing jobs on reopen. The store records gate results but does not authenticate GitHub evidence or dispatch a merge; the factory gate remains unwired.

- `factory_canary.rs` reserves at most one push per running factory job in a file-backed store, switching that connection to SQLite FULL synchronous before committing the reservation. It records exact refs, OIDs, required app IDs and actor identities, starts uncertain, and confirms only the reserved head after the caller independently reads the remote ref. No retry occurs automatically. Receipts persist across restart with their job and cascade if the job is deleted; callers must authenticate evidence and reconcile uncertain outcomes.

- `factory_worker.rs` is an unhosted worker-side journal, not execution or network authorization. A file-backed FULL-synchronous reservation binds one room/orderer/job to an exact attempt, request digest and both node/user/member identities; the store rechecks current local replica enrollments, roster and import hold. Exact retries return the original acceptance without permission to launch again; conflicting attempts fail closed, including after completion or restart. Completion is exact and bounded; a separate local recovery lookup returns reserved, done or failed without granting disclosure authority. Each room is capped at 4,096 receipts, which cascade with room deletion. The caller must still authenticate the live connection, obtain fresh ordering authority and assignment, enforce repo policy and prove isolated execution. No worker route uses this primitive. Verify `cargo test -p ocean-store factory_worker::tests`.

- Worker result summaries are bounded to `MAX_FACTORY_RESULT_BYTES` UTF-8 bytes before any settlement; an oversized result leaves the claim and attempt running and appends no board event. Future transports must additionally bound responses before deserialization and enforce room-visible content policy.

- `src/room_connection.rs` owns the singleton initial team-service origin.
  Initialization is an IMMEDIATE transaction, refuses any existing federation
  credential, access history or pending redemption, and never replaces an origin.
  Exact retries are unchanged. The daemon must separately validate the URL and
  operator authority and preserve environment overrides; this store API performs
  no networking, activation or credential migration. Local owner/Room state survives.
- `rooms`, `participants`, `messages` — durable rooms, rosters and transcripts.
- `src/room_replication.rs` supplies opt-in fixed ordering configuration, transactional roster-checked human submission and exact retry, trusted local replica provisioning, durable message and factory-work outboxes and contiguous replica transcript ingest. Work retries require exact node, author, event, body, job, repo and harness fields; conflicting event types fail closed. Dequeue requires an exact committed replica transcript row and caller-validated ordering-node receipt. Replica transcript inserts are fenced by a SQLite trigger; only an authenticated ordering-node import may temporarily open its transaction-scoped guard. The ordering snapshot checks the requesting Human, role, roster and transcript in one SQLite read transaction. A replica can replace its Human roster only from the authenticated ordering node; a stored snapshot alone does not confer fresh read authority. This crate does not authenticate connections, dispatch jobs, or fence unmarked metadata writes.
  A shared durable queue sequence preserves new message/work interleaving. Legacy queues with one type can be migrated; a legacy mixed queue without ordering evidence remains held for recovery. Batch snapshots check every raw queued principal, including rows hidden by a stale roster or beyond the delivery page. New ordering work submissions preserve the original job receipt despite later state changes; legacy submissions without the receipt fail closed. Confirmed replica entries retain immutable original message/job receipts and exact typed tombstones; callers must authenticate and obtain fresh ordering authorization before using them. Principal receipts bind events to the Tailscale user ID as well as node/member; legacy events without one fail closed. The ordering node records an exact policy-rejected work item only if it was not already accepted and the current bound policy denies it. An exact rejection retries after later policy changes; replica removal requires the authenticated exact rejection, and uncertainty retains the item. Closed-room retention removes queues, receipts, rejections and factory rules with the transcript transactionally.
- Replica imports start with a durable generation-bound hold, including on store reopen. Production bootstrap, roster and transcript import, receipt/rejection settlement, and hold clearance recheck the exact pre-response ordering enrollment in their own transactions. Only a complete current-generation sync may clear the hold, and pending roster/close denials block roster replacement, settlement, and clearance. No-op revalidation serializes with concurrent store authority changes but never grants fresh read authority. `ordering_live_authority` checks the ordering role, exact enrollment and current membership in one transaction; the daemon must still fence subsequent grant delivery and revocation. `replica_live_authority` checks both current enrollments, local roster and a clear hold together; it still requires the daemon's live upstream permit. Bound client message intent intake requires a lowercase 64-hex event ID and checks both enrollment generations, the configured ordering node, hold and pending denials in its write transaction. This intent is not an ordering-node acceptance; the caller must obtain the authoritative receipt. Explicit exact-message cancellation reserves a rejection only if acceptance is absent; an accepted event resolves to its original receipt. Cancellation is never automatic.
  `messages.attachment_id` is nullable; migration preserves existing rows.
- `room_agent_owners` records local attribution; `room_local_roles` separately
  records Local owner authority. Attribution is not execution admission.
- `room_agent_bindings` and `room_agent_decisions` store exact definition
  digests, capabilities, activation/status, canonical-TEXT generations and
  immutable authorization decisions.
- `room_attachments` stores immutable metadata only. Blob custody, server id
  validation and filesystem ordering belong to the daemon. Generic attachment
  mutations retain agent attribution; `add_human_attachment` and
  `remove_human_attachment` require a human in the same IMMEDIATE transaction as
  metadata and marker writes. Return the committed upload record without a
  fallible postcommit lookup; callers may clean bytes only on precommit failure.
- `federated_event_mentions` stores validated member ids separately from trigger
  claims; `federated_event_mentions_known` distinguishes authoritative empty sets
  from legacy unknown metadata.
- `src/room_profile.rs` owns reference-only `room_profiles` and immutable
  `room_profile_decisions`; no credential values belong in profiles.
- `src/room_resources.rs` owns `room_resource_grants`, immutable
  `room_resource_decisions` and content-free `room_resource_audit`.
- `src/room_retirement.rs` owns `room_participant_aliases`, immutable
  `room_retirement_decisions`, and exact pending retirement receipts. A pending
  decision denies the source member before permit drain, survives restart, and
  can be resumed only with the same successor, decision id, and request digest;
  a separate roster removal cannot consume it. Aliases preserve frozen
  historical bindings.
- `room_access` — per-room access projection (`state`, `confirmed_sequence`
  as canonical decimal u64 TEXT, `member_projection` JSON).
- `outbox` — locally-authored unconfirmed events with full producer tuple
  (`client_event_id`, `source_id`, `source_sequence`) and stable `position`.
- `room_read_cursors` and `room_read_cursor_mirrors` — per-principal local and
  upstream-mirrored read positions as canonical decimal u64 TEXT. Mirror writes
  use `RoomReadCursorMirrorCas`: callers supply the previously observed mirror;
  mismatches return `Stale` without writing, including stale clears.
- `room_agent_runs` — team-platform P3 mutable work-card projections
- `room_agent_settings` (team-platform P4) keys per-room agent overrides by `(room_id, agent_id)` with a JSON `RoomAgentSettings` body that cascades with the room; writing empty settings deletes the row. `AwaitingReply` runs are parked, not open: `interrupt_open_room_agent_runs` leaves them parked, and `parked_room_agent_runs(key, thread_root_seq)` finds them for resume. Resumption is a two-step compare-and-swap under immediate transactions: `claim_parked_room_agent_run(run, answer_seq)` succeeds for exactly one answer while the run is parked and unclaimed; `settle_room_agent_run_answer(run, answer_seq, resumed)` then closes it `Done` (successor admitted) or releases the claim (still parked), and touches nothing claimed by another answer. `settle_room_agent_run_answer_from_evidence(run, answer_seq)` settles a claim whose holder can no longer report (a dropped request, and every outstanding claim at startup): `Done` only when a run triggered by that answer exists for the same room and agent; otherwise it is released.
  `{run_id, room_id, started_at, body JSON RoomAgentRun}` (cascade with the
  room). Not a transcript: `put_room_agent_run` upserts (seeding/recovery); the running turn writes through `put_room_agent_run_from_turn`, which in one immediate transaction never rewrites a stored terminal run and keeps the stored `answer_seq`, so turn writes never regress claim state; `room_agent_runs`
  returns the newest N oldest-first, `interrupt_open_room_agent_runs` fails
  every non-terminal run at startup.
- `room_prefs` (team-platform P6) keys owner-local `RoomPrefs` JSON by
  `room_id` (cascade with the room); open rooms only, default prefs delete the
  row. Read-side P6 APIs: `search_room_messages` (bounded `LIKE ? ESCAPE '\'`
  over `kind = 'message'` with `%`/`_`/`\` escaped, newest first),
  `open_room_names(limit)` (SQL-bounded row materialization, not a bounded-scan
  guarantee), `room_participants` (open-room roster without transcript hydration),
  and `recent_room_messages_with_parent_author` (newest N
  rows paired with the thread parent's author for inbox classification).
- `daemon_owner` — singleton team-platform P2 owner identity
  `{participant_id, display_name}`. `owner_identity_as(member_id, default)`
  mints it once. The configured team member id only seeds a fresh install:
  with no owner row yet, the participant id is
  `owner_participant_id_for_member(member_id)`: exactly the member id
  `GET /v1/identity` (#41) reports, trimmed, case kept, no length cap, except
  that each `@` (legal in a member id, but a mention boundary) becomes `-`
  (`ec@kingmaker` → `ec-kingmaker`, `Jay.V` → `Jay.V`); never the login name. An owner already persisted in `rooms.db` is never re-keyed, whatever
  `member.toml` says now or later, so its roster rows and authored rows stay
  valid; moving it would be a separate explicit migration (not built).
  Without a member id the id is derived from the first display name
  (`owner_participant_id`) and never changes. `set_owner_display_name_as`
  renames the owner row and the owner's Human roster rows in one transaction.
  Display data only — never an authentication principal.
- P2-A federation tables: `federation_instance` (singleton instance id),
  `room_federation` (bearer credential — PRIVATE), `room_member_bindings`
  (member→agent binding, `registration_key` PRIVATE, agent name unique per
  room), `producer_counters` (next source_sequence per room+member),
  `federated_events` (dedup + monotonic order index),
  `processed_room_triggers` (at-most-once trigger-claim journal), and
  `pending_redemptions` (v1.2 amendment table 7: pre-room `{redemption_id,
  bearer, invite_code}` custody, `invite_code` UNIQUE — bearer AND invite
  code are PRIVATE).

### Load-bearing invariants

- `room_latest_attention_seq` is the Local room-list conversation frontier,
  excluding only routine System convene/bootstrap/admission/output audit rows.
  Exact case and label/space boundaries matter; human messages, failures and
  authority changes remain attention. SQL filters before LIMIT without loading
  a transcript. `room_latest_durable_seq`, cursors and all stored rows retain
  their full sequence semantics.

- **u64 as canonical decimal TEXT.** Counters, cursors, and sequences are
  stored via `write_u64_text` and re-read only through
  `parse_canonical_u64_text`; noncanonical text fails closed. Never compare
  or `MAX()` these columns in SQL — lexicographic order is not numeric order.
- **Atomicity.** Every multi-row federation mutation runs in one IMMEDIATE
  transaction: `allocate_outbox_pending` (counter advance + outbox insert)
  and `ingest_confirmed_event` (dedup check, monotonic check, transcript
  append, dedup-index insert, full-tuple outbox removal, cursor advance,
  trigger claims) commit all-or-nothing.
- **Outbox removal requires the full producer tuple.** A confirmed event
  deletes an outbox row only when `client_event_id`, `source_id`, and
  `source_sequence` all match — never `client_event_id` alone.
- **Confirmed ingest is fail-closed.** Dedup cross-checks BOTH persisted
  copies: the `federated_events` index tuple must equal the parsed transcript
  `FederatedMessageMeta`, and that meta must equal the incoming event — every
  field, plus exact persisted payload and normalized mention-set equality,
  never raw JSON bytes or a column subset. Full equality yields
  `IngestOutcome::Duplicate`; an authenticated exact replay may fill legacy
  unknown mention metadata without replaying a turn or advancing the cursor.
  Any divergence (including index vs
  transcript), a missing/unreadable indexed transcript row, a
  `global_sequence` at or below the ordering baseline, or a missing access
  row ⇒ error and full rollback. The ordering baseline is
  max(last indexed sequence, persisted `room_access` cursor), so a
  bootstrap/recovery cursor set ahead of the local index rejects stale
  sequences and the cursor can never regress. Sequence gaps are accepted.
- **Trigger claims are at-most-once per (room, ledger event, target).**
  Claims commit inside the ingest transaction, only for locally-bound
  targets, and never for agent-authored rows.
- **Producer counters never reuse a sequence.** Allocation is transactional
  across connections; exhaustion at `u64::MAX` fails closed.
- **Credential custody.** `bearer_token`, `registration_key`, and pending
  redemption secrets (bearer + invite code) are never serialized into
  projections, transcripts, logs, or error messages. `RoomCredential` and
  `PendingRedemption` have redacting `Debug` and no `Serialize`. `open()`
  enforces owner-only (0600) mode on the DB and its sidecar files BEFORE any
  DB work and again after create/migration (Unix); filesystem errors fail
  closed except `NotFound`.
- **Pending redemptions never fork.** `get_or_insert_pending_redemption` is
  an atomic get-or-insert keyed by `invite_code`: an existing code returns
  the STORED triple and discards caller-supplied values. Promote takes exact
  inputs `(redemption_id, room, bearer, local_human_member_id)` and is
  all-or-nothing: install credential + delete pending in one transaction;
  exact replay after response loss is an idempotent no-op; every other state
  is corruption with no partial write.
- **Bindings are write-once per member.** A retried registration with the
  identical `(room, member, agent, key)` tuple is an idempotent no-op; the
  same member with a different agent or key fails closed — rebinding
  requires an explicit unbind. Registration-key derivation is frozen for
  P2-C (freeze v1.2 §3); this crate stores the column opaquely.
- **Local agent ownership follows current roster kinds.** Retained
  `room_agent_owners` bindings apply only to a current Agent; `owner_present`
  requires a current Human. Reusing a departed id for another kind must not
  inherit attribution or project a live owner. Artifact `on_behalf_of` remains
  a creation-time snapshot and historical bindings remain intact.
- **`update_room_access_safe` is the runtime refresh path**: it never touches
  the outbox and its cursor only advances. `replace_room_access` is
  destructive test seeding only.
- **Caller projection follows credential custody.** Non-Local `room_access`
  reads `caller_member_id` and P2 speaker field `local_member_id` from one
  `room_federation.local_human_member_id` snapshot alongside access state; no
  credential means both are absent, and Local always means absent. Projection
  replacement never installs caller identity or credentials.
- **Mirrored cursor writes are compare-and-swap.** `set_room_read_cursor_mirror`
  evaluates the expected prior mirror and write under one IMMEDIATE transaction.
  `Applied` returns the durable projection; `Stale` never mutates the row. Callers
  must handle newer concurrent `Some` values monotonically while reserving a
  clear for an expectation that still matches.


### Production Rooms persistence invariants

- **Legacy migration order.** Add nullable `messages.federated` by schema introspection before replication indexes, triggers and quarantine are installed. Preserve existing rows; replication DDL failure refuses store open and its transaction rolls back. Existing conflicting ordering history stays quarantined after cleanup and restart.
- **Migration boundary.** These APIs and original fixtures are the first
  persistence stage toward running source
  `0abb558179af3ff848d3bd19ac67aff246299ce1`. The daemon's admission, profile,
  resource, attachment and retirement interfaces remain a dependent stage.
  This foundation is not complete parity or a deployable runtime replacement.
- **Durability.** File stores verify WAL, explicitly choose synchronous NORMAL,
  set a five-second busy timeout and foreign keys before migration, and preserve
  owner-only DB/sidecar modes. NORMAL preserves atomicity but may lose the latest
  committed transaction on power loss; it does not promise FULL durability.
- **Closed-room guard.** Content and authority writes, including exact decision
  retries, check openness inside their transaction. Secret revocation and
  content-free late resource audit remain available; cuts apply only to closed
  rooms and preserve room/access/authority history.
- **Admission generations.** Authorization/status mutation, immutable decision
  and audit commit together. Exact `(room, agent, generation, session)` checks
  gate authorized history, reply/failure writes and outbox allocation in the same
  transaction. A revoked binding is terminal; stale or absent bindings refuse.
- **Decision namespace.** Agent, profile, resource and retirement decisions
  share one room-wide namespace. Exact content replay is idempotent; conflicting
  replay fails closed. Agent authorization and status writes check all four
  ledgers under their write transaction before mutation, preserving exact Agent
  ledger replay. Generation integers migrate to canonical decimal TEXT.
- **Local bootstrap.** Establishing a Local owner, package-derived Agent and
  attribution is one idempotent transaction. It creates no execution binding or
  decision. Owner eligibility requires a current Human.
- **Attachment ordering.** Immutable metadata and its System marker commit
  together; uploader/remover is roster-checked in that transaction. Daemon bytes
  must be fsynced before metadata commit and unlinked only after deletion/cut
  commits. Stored ids never authorize paths on their own.
- **Bounded history.** Forward and newest-tail paging are distinct, including
  separate closed-room audit APIs. `RoomRecord.transcript_has_more` carries the
  limit-plus-one sentinel; a full page is not proof of another page. Mutable
  room-list ordering cursors encode the captured timestamp and id boundary.
- **Profiles and grants.** Profiles contain references only. One live grant per
  canonical root is enforced by a partial unique index; effective expiry is
  revoked, revocation is terminal, and grant generations/replay are exact.
  New profile writes validate every repo, default-folder, and agent-default
  resource reference inside the same IMMEDIATE transaction as decision replay
  and profile persistence. Exact consumed profile replays are resolved before
  reference validation, so revoking a referenced grant does not break an
  identical retry; mismatched replay remains refused. Missing or effectively
  revoked references are refused, while suspended grants remain resumable.
  Status changes and expired-root retirement parse canonical u64 TEXT and
  increment in Rust with checked arithmetic, including values above SQLite's
  signed range. Exhaustion rolls back the decision, grant/status, audit and
  room touch; exact replay and valid no-op status decisions require no increment.
  Resource audit stores path digests rather than path text.
- **Retirement.** Human-to-Human merge moves the Local owner and current Agent
  attribution, removes the placeholder, and records alias + decision + minimal
  audit atomically. HTTP eligibility remains daemon policy; alias chains are
  bounded to eight links. A chain ending at that exact boundary resolves;
  a further link or any repeated id (including a self-cycle) fails closed
  without returning partial authority.
- A retired alias `from_id` permanently reserves that room-scoped participant
  identity. Every roster-creating path, including ordinary, owned-Agent, and
  bootstrap joins, checks the alias ledger inside its IMMEDIATE transaction;
  a racing join is either removed by the later retirement or refused after it.
  Alias list reads return the oldest 256 ordered rows plus `has_more` for
  bounded daemon projections; the underlying durable ledger remains complete.
- `inspect_room_identity` returns only room id, name, and closed state without
  hydrating transcript rows; daemon inspect responses combine that bounded
  metadata with the bounded public alias list.
- **Policy and markers.** The hand-written trigger codec preserves both build
  and CI flags. Omitting a policy mutation leaves persisted flags intact. Store
  marker names use core `bounded_prose`; structured audit payloads remain raw in
  storage and require daemon read-boundary projection before display or prompts.

## Work Guidance

- Add new durable state to this crate; do not let the daemon or a network
  client own SQL against `rooms.db`.
- New u64-valued columns must use the canonical-decimal TEXT helpers and get
  reopen + fail-closed tests.
- Keep new error variants coordinated with
  `ocean-daemon/src/persistent_rooms.rs::room_store_error_response`
  (exhaustive match).

## Verification

- `cargo test -p ocean-store`
- Lease/schema recovery: `cargo test -p ocean-store factory_jobs::tests -- --test-threads=1` covers disposable fresh/legacy stores, reopen, lease bounds, refusal without writes and board projection before and after gate settlement.
- `cargo clippy -p ocean-store --all-targets -- -D warnings`
- Workspace impact: `cargo check --workspace` (daemon matches
  `RoomStoreError` exhaustively).

## Child devlog Index

- (none)

# ocean-store — Durable Rooms + Federation Store

## Purpose

SQLite-backed durability for persistent rooms: rosters, transcripts, room
access projections, the outbox, normalized federation mentions, local execution
bindings and replay decisions, attachments, profiles, resource grants and
participant retirement. One database file (`rooms.db`), one owning crate. What
requests to models used is in a second one, `usage.db`.
Also the copies of all of Ocean's data (`src/snapshot.rs`).

## Ownership

- **Scope:** `crates/ocean-store/`
- **Parent contract:** `../AGENTS.md` — read it first
- **Owns:** room/roster/transcript persistence, `room_access` + `outbox`
  durability, local and mirrored room read cursors, federation credential
  custody, producer counters, confirmed ingest, trigger-claim journal;
  local owner roles, agent authorization, immutable decision replay, attachment
  metadata, profiles, resource grants/audits and participant aliases;
  `session_messages`, the rows of turns sent with a caller's own id and of work
  that waits for a session
- **Does not own:** HTTP projection (daemon), federation network client,
  agent sessions/memory, Longhouse titles

## Local Contracts

### Schema (private; consumers use APIs, never SQL)

- `RoomReader` has every read of `rooms.db` and `RoomWriter` every change; the
  writer lends its reader through `Deref`, and `SqliteRoomStore` is another name
  for it. A method of `RoomReader` takes `&self`, writes nothing and never mints
  what is missing. A change that looks at the rows first starts with
  `begin_write`, which takes the write lock before that look. `RoomReader::open`
  is a connection of its own that SQLite lets read only; two reads that must agree
  need one `snapshot`, so no method of `RoomReader` begins a transaction itself.
- SQLite is built with `LIBSQLITE3_FLAGS` from `.cargo/config.toml` at the root of the
  repository, or connections wait for each other at every page. Cargo looks for that
  file from the folder in which it starts, not from `--manifest-path`.
- `src/room_connection.rs` owns the singleton initial team-service origin.
  Initialization is an IMMEDIATE transaction, refuses any existing federation
  credential, access history or pending redemption, and never replaces an origin.
  Exact retries are unchanged. The daemon must separately validate the URL and
  operator authority and preserve environment overrides; this store API performs
  no networking, activation or credential migration. Local owner/Room state survives.
- `src/room_cards.rs` owns the partial index of messages that carry a board card
  and `room_cards`, the only read a board needs. The condition of the index is the
  first check of `ocean_board::decode`, in SQL, so SQLite keeps it for every writer,
  an older Ocean included. The read names the index and fails without it. `(room_id,
  seq)` is the primary key of `messages`: do not add a second index on it. Verify
  with `cargo test --locked -p ocean-store --lib room_cards`.
- `src/room_damage.rs` owns `step_past_damaged_event`: the System line for a confirmed
  message that cannot be shown and the new cursor, both or neither. Verify with
  `cargo test --locked -p ocean-store --lib room_damage`.
- `src/room_context.rs` owns what a room agent reads besides the newest messages: the
  end of a thread, and the summary with `covers_seq`, the newest message it covers.
  `write_room_summary` moves the words and the number in one transaction. It adds
  `pinned` and `covers_seq` to `room_artifacts` with ALTER; an older Ocean keeps
  reading and writing the table. Verify with `cargo test --locked -p ocean-store
  --lib room_context`.
- `src/agent_definitions.rs` owns `agent_definitions` (the file names and hashes
  behind an approved digest, kept while a binding names it), the list of rooms that
  approved one agent folder, and the suspension of a room's agents when it closes.
  Verify with `cargo test --locked -p ocean-store --lib agent_definitions`.
- `src/room_message_ids.rs` owns ids that senders give their posts: `room_message_ids`
  for local rooms, and `client_event_id` within one producer's stream for shared ones.
  The same id with another text is `MessageIdTaken`. Verify with `cargo test --locked
  -p ocean-store --lib room_message_ids`.
- `src/jobs.rs` owns `jobs`: one row per shell command that a turn runs as a job. When
  the command goes on after its call, `detach_job` adds a row of kind `job` with the
  same id to `session_messages`, below the message of the turn, and `finish_job` ends
  both in one transaction and marks the result `owed`. Such a row has no `to_session`,
  so it never holds up a queued message, and `running`, `list` and the start of the
  daemon leave it out. `StopMessages` says which stops reach jobs. When the daemon starts,
  `catch_up_jobs` makes good what an older Ocean did: it opens the row of a job that still
  runs, and plans the wake for one that has ended under an Ocean without wakes. `told` is 1
  from the moment when the chat hears that the job goes on until its wake is planned, so
  that this happens once. A number is never given out twice.
  `wait` is set for a job without a command; an older Ocean finds no runner for it and
  calls it lost.
- `src/wakes.rs` plans when Ocean wakes a chat for a result that it is owed
  (`reply_after_ms`), counts the tries, and keeps when somebody last stopped a chat
  (`stopped_chats`, written by `stop` in its transaction). A result stays `owed` until a
  model has answered, also while a wake carries it, because an older Ocean looks for
  `owed` only. `cut_off_wakes`, at the start of a daemon, brings forward those that had
  begun without a turn. Rows of any kind can use it: whoever ends one calls `plan_on`. A chat
  with a row that runs or waits for a provider (`has_turn`) is not woken, and no try is
  used up. But a wait for a provider holds up no task that can go on (`GOES_ON`), as when a
  person has typed into the session of a helper: the wake takes its place. Verify with
  `cargo test --locked -p ocean-store --lib wakes`.
- `src/helpers.rs` has the rules for tasks between sessions. `send` saves a task beneath
  the message of its sender, with that message if it has none yet, or nothing at all when
  one of the `TaskLimits` is reached. A task that ends is `owed` to its sender (`owe_on`),
  unless the sender is over or asked to stop. When no turn of a message goes on (its turn
  has ended, or its wait for a provider), `wait_on` leaves it `waiting` while `is_open_on`
  says so, with the end that it has afterwards. `begin_wake` gives it its next turn,
  `put_back` undoes that, and `due` ends what waits for nothing any more. So a `waiting`
  row needs something open beneath it or a `not_before_ms`, also in a test. An older Ocean
  ends a task without a word; `catch_up` tells its sender when the store is opened. Verify with `cargo test --locked -p ocean-store --lib helpers`.
- `src/questions.rs` has the rules for what a task asks. The question is a `waiting` row
  beneath it whose result is the answer. For the session that gave the task there is a second
  row of the kind `asked`, which is owed to it like a result and is deleted when the question
  is closed. `PAUSED` keeps the task out of the scan for deadlines, and `close_all_on` moves
  its deadline on whichever way the question ends. A question has no `to_session`, so
  no rule for the work of a session takes it for some. Verify with
  `cargo test --locked -p ocean-store --lib questions`.
- `src/session_messages.rs` owns `session_messages`: one row per agent turn sent
  with a `message_id`, and per message that Ocean queues. It holds a request hash,
  the turn's state and its result, never a token. `body` has the request, and is
  the right to run it: `start` keeps it only for a turn that may be resumed,
  `resume` uses it up, and `finish` clears it. `settings` has the same without the text, for
  the later turns of a helper's task and of one that has asked, and stays. `cancel_ms` says that the message was
  asked to stop, and `resume` leaves such a row alone. A `waiting` row with
  `not_before_ms` waits for a provider, whatever is beneath it, and has the queries of its
  own in `src/session_messages/provider_waits.rs`; `SessionMessage::stopped`
  tells from it and `deadline_ms` how such a row ends. `stop`, `finish` and `due`
  stop whole trees along `parent_id` in one transaction: rows without a turn end
  there, and the running ones are returned for the daemon to tell. Opening the
  store does the same beneath messages that an older Ocean ended. `enqueue` puts a
  row below its parent, and refuses when that is over or the receiver has enough.
  Every open row has `finished_ms` NULL, which is what the partial index holds.
  `SessionMessageStore` is a second connection
  to `rooms.db` with `synchronous=FULL`. `finish` and `end_turn` save the final state and the
  result in one update, and the first final state of a row stays, but for `catch_up_jobs`. `list` never
  reads requests or results, and walks an index instead of the table. `clean_up` leaves rows that are still open. Add
  columns to `ADDED_COLUMNS` as well as to the table, and mark them `built` in
  `docs/SESSION_MESSAGES.md`, which a daemon test compares with it. Verify with
  `cargo test --locked -p ocean-store --lib session_messages`.
- `src/usage.rs` owns `usage.db`, a file of its own: `requests` has a row for each
  request to a model and keeps it for 90 days, `days` has their sums per UTC day for
  good. Both change in one transaction. NULL in a row means unknown; `days` counts
  such rows in `unknown_tokens` and `unknown_cost`. `limits` has the last number of
  each limit header per login label, and the first reading of another `login_key`
  under that label removes those of the login before. `src/usage/read.rs` answers from a connection of its own
  that cannot write. Verify with
  `cargo test --locked -p ocean-store --lib usage`.
- `src/database_version.rs` owns `user_version` of `rooms.db`. Raise
  `SCHEMA_VERSION` only when an older Ocean cannot read the data, because that
  Ocean then refuses to start; an added table or column does not need it.
  Opening the store never lowers the number.
- `room_prefs` stores owner-local mute and archive flags in its JSON body.
  `list_page_by_archive` applies the archive filter before the cursor page
  limit. Missing preferences and legacy bodies default to unarchived. An older Ocean
  refuses a body with a field that it does not know, so a new preference gets a table
  of its own, as `room_local_only` has (`src/room_local_only.rs`).
- `rooms`, `participants`, `messages` — durable rooms, rosters and transcripts.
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
- `src/room_profile.rs` owns reference-only `room_profiles`, the default-off
  `agent_mention_convening` policy and immutable `room_profile_decisions`;
  no credential values belong in profiles. The additive column migration keeps
  legacy profiles off and serializes inspection/ALTER in an IMMEDIATE transaction.
  Enabled reads require the current approving decision id, so rollback-era profile
  replacements fail closed. `room_agent_mention_convening` exposes stored intent
  (no profile means false, unknown room is an error). Confirmed ingestion reads
  that same policy inside the claims transaction. The sixth consecutive verified
  agent message exhausts the shared-stream budget until a verified Human message
  commits. Each new Agent message counts independently of local bindings and
  opt-in. Replay leaves the budget intact. Verify with
  `cargo test --locked -p ocean-store --lib ingest_`.
  Profile writes are trusted persistence APIs: daemon callers authenticate the
  operator, and include the policy in the approved decision digest. Verify with
  `cargo test --locked -p ocean-store --lib room_profile::tests`.
  `RepoRef` optionally stores `github_repository_id` and `credential_slot`
  (#820); absent pins preserve legacy rows and wire payloads. The focused
  reopen fixture checks pre-pin JSON and both persisted pin fields, including
  the full positive u64 ID range. Validate with
  `cargo test --locked -p ocean-store room_profile`.
- `src/room_resources.rs` owns `room_resource_grants`, immutable
  `room_resource_decisions` and content-free `room_resource_audit`. Pure grant
  checks are unit-tested without a database: exact (not prefix, superstring or
  case-folded) `authorized_agent_member_ids` membership including empty-list
  denial, and `effective_status` treating `expires_at == now` as Revoked while
  terminal Revoked survives a future expiry. In-memory tests call the grant
  loader and profile reference validator directly for stored, live, unknown,
  and revoked grants and for empty references. Verify with
  `cargo test --locked -p ocean-store --lib room_resources::tests`.
- `src/room_retirement.rs` owns `room_participant_aliases` and immutable
  `room_retirement_decisions`; aliases preserve frozen historical bindings.
- `src/room_mail_drafts.rs` owns immutable draft versions, decisions and mail
  dispatch reservations. Reservation rechecks the current approved version,
  open-room active agent authority and exact stored payload in one IMMEDIATE
  transaction. The daily cap counts reservations per sending mailbox across
  rooms by UTC calendar day (`YYYY-MM-DD`); ambiguous attempts stay reserved,
  and only provider confirmation changes a row to confirmed.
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
- `room_agent_schedule_state` (#501) keeps one scheduled agent's durable
  position `{next_due_at, day, fired_today}` by `(room_id, agent_member_id)`;
  the schedule itself lives in `room_agent_settings`, and a row here without
  one is inert. `scheduled_room_agents` lists every `active` binding in an open
  room whose settings carry a schedule (an inner join: no settings row, no
  listing), with its position when one was ever planned.
  `put_room_agent_schedule_state` pins `expected_generation` in one IMMEDIATE
  transaction and returns `None` (writing nothing) for a re-authorized,
  suspended or revoked binding. Removing the schedule in
  `put_room_agent_settings`, or `clear_room_agent_schedule_state`, forgets the
  position so a schedule saved again starts from a full cadence.
- A scheduled-tick turn has nobody to reply to, so `append_authorized_agent_reply`
  with `thread_parent_seq == None` writes a NEW top-level `message` attributed to
  the agent (#502). `daily_cap` bounds exactly that case — top-level `message`
  rows this agent authored in this room during the current UTC day — and is
  refused with `ScheduledPostCapReached` having written nothing. A threaded reply
  (mention, thread reply or invoke turn) is never counted. Agent-authored rows
  never wake other agents; that loop guard lives in the daemon.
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
  `federated_events` (dedup + monotonic order index; `local_seq` is a real
  INTEGER column, and `idx_federated_events_room_local_seq` makes confirmed
  ingest's `ORDER BY local_seq DESC LIMIT 1` ordering baseline one index seek
  instead of a scan of the room's whole history),
  `processed_room_triggers` (at-most-once trigger-claim journal), and
  `pending_redemptions` (v1.2 amendment table 7: pre-room `{redemption_id,
  bearer, invite_code}` custody, `invite_code` UNIQUE — bearer AND invite
  code are PRIVATE).

### Scheduled settings reconciliation

`put_room_agent_settings` atomically replans an existing deadline from acceptance
when cadence changes, retaining the UTC daily usage count. Non-cadence edits
retain the deadline; removal clears its state so re-enabling starts fresh.
Verify with `cargo test --locked -p ocean-store schedule_`.
Scheduler position writes compare the enumerated binding generation and complete
schedule, refusing stale snapshots. Removal and settings replacement share one
transaction; top-level scheduled output still enforces the daily post cap.

### Copies (`src/snapshot.rs`)

`src/places.rs` says where the data and its copies are. Its list of items is all
that a restore brings back, so a new file or database of the config folder belongs
there, unless it holds logins or keys, opens a door or can be made again. What stays
out is named in the table of `docs/OPERATIONS.md`. The daemon's `copies.rs` says when to copy.
`ocean restore --use` names and skips what it does not know, but Oceans from
before #2694 refuse the whole copy. So a new item waits until none of those is
in use; `needs-you-seen.json` does.

- `remove_before` makes room when the limit for disk space is reached. It never removes
  the newest copy. It works on a full disk, also on APFS, where nothing can be renamed
  then: there a copy loses its list first, so that nobody restores half of it.
- A copy exists only after its final rename, and nothing changes it afterwards:
  a file that did not change is one hard-linked file in many copies.
- Chats are replaced by a rename, so size and time come from the open file.
- Never open a live database with `std::fs` in the daemon's process: closing it
  drops SQLite's locks. `metadata` is fine.
- Of two items that need the same name in a copy, the one that the copies have
  keeps it, and the other one is reported in every round.
- What cannot be read keeps its last good version and is reported. What cannot be
  written ends the round, removes `partial` and leaves the older copies.
- `snapshot/restore.rs` puts a copy back. The rename of the folder `restore` into
  place decides it: before that nothing has changed, and from there on every run
  finishes the same plan while `refuse_unfinished_restore` keeps daemons and
  copies away. It moves the present data and never deletes it. The files beside a
  database (`-wal`) move with it.
- `snapshot/second_disk.rs` writes to a disk that may not protect its files. A new
  table with a credential must be added to `remove_keys` there.
- Verify with `cargo test --locked -p ocean-store --lib snapshot`.

### Disk space (`src/storage.rs`)

`measure` walks everything that belongs to one Ocean and gives each byte to one
`Part`, with what deletes it and whether the daemon's limit counts it. Whatever is in
the config or state folder without a `Part` of its own is `Other`; give a new kind of
data a `Part` when it can grow. It only reads: the daemon's `storage.rs` deletes, and
only through the clean-up of each part. `ocean doctor` calls it without a daemon. A
part that a person made is never `limited`. Verify with
`cargo test --locked -p ocean-store --lib storage`.

### Load-bearing invariants

- `room_latest_attention_seq` is the Local room-list conversation frontier,
  excluding the exact System `auto-convene: ` prefix and stored System JSON
  for bootstrap, admitted admissions, and output audits. Human messages,
  refused admissions, visible failure rows and authority changes still count.
  SQL filters before LIMIT without loading a transcript.
  Durable sequence and cursor APIs still include every stored row.
- `room_conversational_tail` filters routine notices and successful audits
  before taking the newest conversation rows for an agent prompt. It retains
  refusal, failure and authority details and pins the trigger and its thread
  parent in sequence order.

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
  separate closed-room audit APIs. Both seek to their cursor, so a page costs the
  same wherever it is in the log. A caller that serves or pages a transcript takes
  the room from `load_room` and the rows from a page; a record always decodes the
  oldest rows. `thread_page` reads one thread's rows alone, open room or closed.
  `RoomRecord.transcript_has_more` carries the limit-plus-one
  sentinel; a full page is not proof of another page. Mutable room-list ordering
  cursors encode the captured timestamp and id boundary.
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

- `cargo test -p ocean-store --test room_existence` checks room existence and sorted keys across a soft close.

- `cargo test -p ocean-store`
  includes direct unit tests for room-list cursor decoding, thread parent
  sequence conversions, owner display names, capability normalization, the
  room enum TEXT codecs (artifact kind/state, participant kind, message
  kind), `parse_ts` offset normalisation, and `synchronous_label`.
- `cargo test --locked -p ocean-store --lib room_metrics::tests` checks outbox
  age against SQLite clock samples instead of assuming writes and reads share a second.
- `cargo test --locked -p ocean-store --lib room_latest_attention`
- `cargo test --locked -p ocean-store --lib room_conversational_tail`
- `cargo clippy -p ocean-store --all-targets -- -D warnings`
- Workspace impact: `cargo check --workspace` (daemon matches
  `RoomStoreError` exhaustively).

## Child devlog Index

- (none)

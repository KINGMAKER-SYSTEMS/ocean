# ocean-core — Shared Protocol Types

## Purpose

This crate owns shared protocol types used across Ocean clients, daemon, runtime, and SDK surfaces: requests, responses, events, sessions, and common data structures.

## Ownership

- **Scope:** `crates/ocean-core/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Primary responsibilities:** stable shared types, serialization contracts, cross-crate API compatibility

## Local Contracts

- Last-turn status and failure classification are additive, optional session detail fields; live detail can include the retained terminal request error. `SessionDetail.model_rounds` (cumulative) and `SessionDetail.last_turn_model_rounds` (per-turn) plus `PromptResponse.model_rounds` are additive, legacy-default fields reporting the true provider round count even when stored messages are trimmed.
- `RequestStatus.error` and `last_event.error` carry the terminal cause. Both
  projections are optional and default absent on legacy responses. Terminal
  failures retain the existing `message` field.
  Verify `cargo test --locked -p ocean-core request_status_error_is_additive_and_optional`.
- Prompt responses include a stable terminal reason and integer result code; decode older daemons without either field.
- `PromptResponse::failure_message` can hold what a provider sent back, so it stays in memory. Whatever is written to disk takes `PromptResponse::saved_failure`.
- Treat public type changes as cross-crate contract changes.
- `RoomAgentSchedule.quiet_hours` is optional and defaults absent on legacy
  settings; the UTC window includes both endpoints and can wrap midnight.
  The daily cap bounds scheduled wakes and top-level scheduled output, not
  threaded replies.
- Preserve serde compatibility unless the breaking change is intentional and documented.
- Keep protocol types free of daemon/runtime implementation details.
- `clients.rs` is the one table of client names. Every question about a
  `client_type` (flag, harness profile, place in a list, whether a person types
  or can answer, whether Ocean may wake its chats, what the agent is told, which names may rename a chat) reads it;
  add a field, never a second list. Flag and harness are part of saved chats' prompts, so changing
  one costs their prompt cache. A name is self-declared and must never decide a
  permission. Raise `VERSION` (`clients` in `/health`) when a sender has to know
  that a new name is understood. Verify with
  `cargo test --locked -p ocean-core clients::`.
- `clients/*.md` are the texts of that table. Each states facts, in at most 150
  words: who reads, on what screen, what it draws and which components can be
  answered. Whether to ask, and which tool to use, is said by the base prompt and
  the tools. Change a text together with the client it describes. The terminal's
  list of components has a test in `ocean-tui`; the other lists are kept by hand.
  Sentences about components or the browser tools stand on a line of their own, because
  `Client::text_without_tools` leaves such lines out for a native CLI.
- `src/private_files.rs` says which files and folders hold credentials by their names, for every
  crate that serves, copies or indexes files and for the walls of ocean-spawn.
  Whether a path leads into such a folder is the business of
  `ocean_runtime::private_files`.
- `src/redact.rs` hides keys and tokens in a text that is shown, logged or saved. The
  caller passes the secrets that it holds; a pattern that cannot finish hides the rest of
  the text. Use `redact_provider_text` for the words of another program. `tests/redact.rs`
  replays answers recorded from Freefall, where it comes from. Verify with
  `cargo test --locked -p ocean-core --test redact`.
- Session synchronization uses a bounded `SessionSyncSnapshot` plus opaque
  boot-local `SessionEventFence`; it carries the persisted monotonic
  legacy-default-zero model `config_revision`, excludes raw messages, tool
  rows/payloads, thinking, and image metadata, caps visible user/assistant text
  at 512 rows and 1 MiB, and reports truncation counts. `AgentReplayGap` is reset-required and
  never claims ordering/range semantics for UUID event ids.
- `SessionGoal` is both the stored record and the session-config `goal` field;
  `SessionGoalUpdate` is that route's PATCH value. Status names (`active`,
  `done`) and actions (`set`, `complete`, `clear`) are stable.
- `src/inspect.rs` holds what a client shows about a session besides its
  transcript. In `ContextBreakdown` (`SessionDetail.context`) only the two
  totals and the cache counts can come from a provider, and the totals only
  while `counted`; `parts` is always an estimate, and a client must mark an
  estimate as one. `context` is null until something was measured, and only an
  older daemon leaves it out.
- `src/usage.rs` is what one request to a model leaves behind. `None` there means
  unknown, never zero, and no field may hold text of a request, a key or an account
  name. `Asker::for_person` is set only with proof and is not saved.
  `src/usage_answers.rs` is what `GET /v1/usage` and `GET /v1/limits` answer.
- `PermissionMode` wire names are stable (`manual`, `automatic`, `skip_all`);
  clients display daemon-reported saved/effective settings rather than deriving
  policy locally.
- `person_required` (`PermissionStatus`, `OceanEvent::PermissionRequest`,
  `RoomRunPermission`) says that only a person who saw the call may allow it.
  `PermissionDecisionRequest.by_person` is the client's word that one did; set it
  only from a key press or a click. Both are additive and absent when false.
- `can_always_allow` (`PermissionStatus`, `OceanEvent::PermissionRequest`) says that
  `allow_session` would cover later calls of the tool, or of the same kind if `tool`
  names one, such as `lsp rename`. Offer that answer only then:
  otherwise it counts for the one call. `PermissionStatus.room` is the key of the
  room whose agent asks. Both are additive and absent when they say nothing.
- `DurableSessionTurn` keeps what a turn that goes on with it runs with, such as
  `thinking_level`, and in `wakes` how many wakes in a row came before.
- `clients.rs`: `helpers` says whose agents may send helpers, and `HELPER` is the name
  under which Ocean runs one. The name alone gives a sender nothing.
- `wake.rs` has the first words of the message with which Ocean wakes a chat, and
  tells such a message apart, and the one with which a helper gets its task. The web
  client includes the file by path, so it may use only the standard library and no
  `crate::` path.
- `permission.rs` decides what every screen shows of a waiting call: all fields,
  nothing cut, hidden characters as codes, the agent's own reason last. It also puts
  the answer in words, with the connected device that gave it. The web
  client includes the file by path, so it may use only serde and serde_json.
- `permission_card.rs` builds the card that the terminal and the editor bridge show:
  a title for the tools it knows, and the lines of the call with an edit as one
  diff. No field may be missing from the lines, and a title says only what the
  arguments and the caller's folder prove. `always_allow` is the text of a yes for
  the rest of the run.
- `extensions.rs` decides what every screen says of an installed extension: its
  state, why, where it is on, and the command for the next step. The terminal app,
  the web client and its proxy use it, the last two by path, so it too may use only
  serde and serde_json. `ExtensionList` is also the list of fields that the proxy
  hands on: add none that a screen does not show. An answer without one of its
  fields reads as an older daemon's.
- `OceanEvent::DeviceChange` is sent live and never stored, so an older Ocean
  never has to read it. It has no number, code or secret.
- `TokenUsage.context_is_floor` is additive and legacy-default false. It marks
  a `context_tokens` reading taken before a failure or a turn-limit stop;
  consumers must not present a marked reading as the final request.
- `RoomAgentRun.request_id` is optional, additive, and legacy-default absent
  (`skip_serializing_if`), so run bodies stored before it still decode. It is
  the daemon request id a client may cancel, never a decision token or other
  credential.
- `SessionDetail.durable_turn` records the latest admitted request identity,
  timestamps, prompt and accepted-user row boundary. Absent on legacy sessions;
  status and error remain in the existing outcome fields. Its optional
  `exact_model`, absent for an ordinary turn, is the only model that may run or
  continue the turn.
- `SessionDetail.steering` (terminal `SteeringOutcome` records, oldest first)
  and `SessionDetail.finished_requests` (terminal request ids, most-recent
  first) are additive, legacy-default empty (#148). They carry identity, not
  content: clients reconcile mid-turn steer rows and Stop targets by
  `steer_id`/turn id, never by text. Absent fields mean "no record", which a
  client must treat as unresolved — never as delivered or dropped.
- The closed Track-0 `RoomId` projection family is retired. Durable room contracts use the open `RoomKey` model; do not recreate projection DTOs without a new audited API design.

### Federation types

- `RoomMessage.federated` and optional `attachment_id` remain additive,
  legacy-default absent. Attachment links omit the key when absent;
  `RoomAttachment` is metadata only and never defines filesystem authority.
- `FederatedMessageMeta`, `FederatedRoomMemberProjection`, `FederatedActorType`,
  `FederatedRoomRole`, `MemberPresence` (`live` | `unavailable`; no `stale`),
  `PublicAgentDescriptor`, `RoomOutboxItem`, `OutboxItemState`,
  `RoomAccessProjection`, `RoomAccessState`, `CreateInviteRequest` (`Serialize`
  only), `InviteResponse`, `RedeemInviteRequest` are owned here.
- `RoomAccessProjection.local_member_id` (team-platform P2) is optional and
  additive: the credential's local human member id, projected by ocean-store
  from the credential row without ever touching the bearer.
- Every new struct field is required unless individually `#[serde(default)]` or
  `skip_serializing_if`. Do not remove `Serialize`/`Deserialize` from types
  the daemon routes use. Trigger flags `on_build_failure` and `on_ci_failure`
  default off independently; evaluator support does not imply daemon admission
  or an available event source.
- `PublicAgentDescriptor` explicitly transforms live `GET /v1/agents` fields;
  local paths, provider credentials, tool config, and permission posture are
  NEVER included. Forbidden keys (`owner_principal_token_id`,
  `provider_api_key`, `execution_role`, `local_paths`, `tool_config`,
  `permission_posture`) must not survive serde roundtrip on any type.
- `ocean-store` and `ocean-daemon` own their implementation surfaces; this
  crate owns the type definitions + exhaustive serde round-trip/enum/backward
  compat + required-field + forbidden-key tests.
- `RoomAccessProjection.caller_member_id` is optional, legacy-default absent,
  and derived by the store from the daemon's room credential. It contains no
  bearer and participates in projection equality so caller changes survive SSE
  dedup. Browser participant ids and roster roles do not identify the caller.


### Rooms persistence parity

- `RoomPrefs.archived` is an owner-local boolean and defaults to false in
  legacy preference bodies.
- The persisted Rooms foundation follows running source
  `0abb558179af3ff848d3bd19ac67aff246299ce1`. Store APIs and wire additions
  alone do not restore daemon execution authority or lift the migration hold.
- `bounded_quotable` bounds characters after dropping controls;
  `bounded_prose` additionally strips brackets before the bound so marker names
  cannot author a Markdown destination. Store and daemon marker composers share
  this rule; URL validation must compare against the primitive, not prose.

## Work Guidance

- Prefer explicit fields and stable enums over implicit client-specific conventions.
- Update downstream crates when shared types change.
- Document any migration or compatibility risk in the monorepo-root `events/` entry for the work.

## Verification

- `cargo test -p ocean-core`
- `cargo check --workspace`

## Child devlog Index

No child boundaries defined within `ocean-core/` at this time.

## PR completion note

- Decision-token comparison folds length inequality without narrowing the length XOR; 256-byte NUL padding must never authenticate. Regression: `decision_token_rejects_zero_padding_that_aliases_the_length_xor`.

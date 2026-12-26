# Ocean Ecosystem Contract

Status: active contract for runtime and first-party surfaces.

## Terms

- `Project`: repo/product identity. A project is the durable named thing Ocean recognizes, configures, and caretakes.
- `Workspace`: one concrete checkout/worktree/local directory on disk. A workspace has a path and may belong to a project.
- `Session`: one daemon-owned agent/human work thread with a persisted workspace binding that an explicit later request may rebind under current workspace-resolution rules.
- `Surface`: a UI/client attached to a session, such as the Tauri desktop app, Chrome extension, web/PWA, TUI, ACP, CLI, or voice.
- `Canvas`: a tldraw/CRDT document visible from a surface. Concurrent
  operator+agent edits converge via the per-component version-vector merge
  (OCEAN-258); see `docs/OCEAN_CANVAS_CONVERGENT_MERGE.md`.
- `LiveKit room`: the real-time audio/video/data collaboration container.
- `Longhouse`: the reasoning/federation plane.

## Invariants

1. A product surface chooses or creates a session before it submits a turn.
2. A session stores its workspace root, but every turn request still carries the required `cwd` field. A caller may send an explicit cwd, or an empty cwd together with `project_id`; an empty cwd without a project is rejected. A valid new binding may intentionally rebind and persist the resumed session.
3. Product surfaces subscribe with `GET /v1/agent/events?session_id=<id>`.
4. Product surfaces submit turns with `session_id=<id>`.
5. SSE events never change a surface's active session, and never cross between
   sessions. A subscriber on `?session_id=<id>` receives only that session's
   events. Only user attach/select or explicit session creation can change a
   surface's active session.
   - **Extension-event exception.** `AgentTurnEvent::Extension` events (e.g.
     Longhouse council events) carry an optional `scope`. A council spans many
     agents/sessions, so it often has no single owning session. Delivery rules:
     - `scope = Some(session_id)` — treated exactly like any session-bearing
       event: delivered only to that session's subscribers (and `?all=1`).
     - `scope = None` (council-wide / global-by-design) — delivered **only** to
       subscribers who opt into the global stream via `?all=1`. It is **never**
       delivered to a session-scoped subscriber. This keeps the no-crossing
       guarantee intact: a council never leaks into an unrelated session's
       transcript; it reaches the deck (which subscribes globally) by design.
   - **Verified against `crates/ocean-daemon/src/main.rs:3453` (`should_emit_agent_event`)
     on 2026-06-06.** The live SSE filter matches this contract exactly:
     `(Some(want), Some(sid)) => sid == want` (a scoped subscriber sees only its
     own session), `(Some(_), None) => false` (a council-wide `scope = None`
     event is never delivered to a scoped subscriber), and `(None, _) => all`
     (any session-bearing or council-wide event requires the explicit `?all=1`
     firehose opt-in). `Extension` scope routing is implemented by
     `AgentTurnEvent::session_id()` returning `*scope` for `Extension` events
     (`crates/ocean-agent-sdk/src/lib.rs:487`).
6. The global `/v1/agent/events` stream (no `session_id`, opt in with `?all=1`)
   is for debug, the Longhouse deck, and legacy clients only. Session-bearing
   events and council-wide extension events are delivered there only when
   `?all=1` is set. It never has `tool_call_chunk`, the live output of a running
   call: only a stream with `session_id` and `live_output=1` has that, and only a
   client that lets the result replace it may ask.
7. `client_type` describes render/communication medium. It is not a session id, workspace id, LiveKit participant id, or canvas id. See [Naming the client](#naming-the-client).

## Runtime Flow

```text
Project -> Workspace -> Session -> Turns -> Events
Surface -> Session
```

New first-party surface flow:

```text
choose/create Project or local directory
choose/create Workspace
POST /v1/agent/sessions
GET /v1/agent/events?session_id=<id>
POST /v1/agent/turns { session_id, prompt, cwd, project_id?, client_type }
```

`POST /v1/agent/sessions` is **live** in the daemon today. It explicitly
allocates and persists a session before the first turn instead of relying on the
implicit create-on-turn path. Shape:

```text
POST /v1/agent/sessions
  { "workspace_root": "<path>",       # required; resolved to git toplevel if inside a repo
    "project_id": "<uuid>",           # optional; falls back to the project's workspace_root
    "client_type": "surface-tauri" }  # optional render/communication medium

-> { "session_id": "<id>",
     "cwd": "<resolved working dir>",
     "client_type": "surface-tauri" }
```

The returned `session_id` is then carried on `GET /v1/agent/events?session_id=<id>` and on every `POST /v1/agent/turns`. Resuming does not make `cwd` optional: each turn must provide it, or provide an empty value with `project_id` so the daemon can resolve the project workspace. A different valid binding intentionally rebinds the persisted session.

Two surfaces intentionally sharing one session both subscribe to the same `session_id`.
Two surfaces on different sessions cannot receive each other's session-bearing events.

### Turn request shape

The full `AgentTurnRequest` accepted by `POST /v1/agent/turns` (source of truth:
`crates/ocean-agent-sdk/src/lib.rs`, `struct AgentTurnRequest`):

```text
POST /v1/agent/turns
  { "prompt": "<operator instruction>",   # required
    "cwd": "<working directory>",         # required (may be empty when project_id is set)
    "session_id": "<id>",                 # optional; a new session is created if omitted
    "create_if_missing": true,            # optional; create that session when it does not
                                          #   exist yet, instead of refusing the turn
    "client_type": "surface-tauri",       # optional render/communication medium
    "project_id": "<uuid>",               # optional; with empty cwd the daemon binds the
                                          #   turn to the project's workspace_root
    "guidance": ["focus on tests"],       # optional list of guidance hints
    "thinking_level": "high",             # optional ThinkingLevel; per-turn reasoning-effort
                                          #   override, applied to this turn only (does not
                                          #   mutate the runtime's global thinking_level)
    "message_id": "<uuid>",               # optional; the caller's own id for this turn,
                                          #   so a repeated request never runs twice
    "title": "Fix the build",             # optional; what a person called this work, such as
                                          #   an issue's title. The chat gets it as if a
                                          #   person had typed it, unless a person did
    "on_restart": "resume",               # optional, only with a message_id; what a daemon
                                          #   restart does with the turn: "stop" it (the
                                          #   default for programs) or "resume" it once
    "model_id": "claude-opus-4-7" }       # optional; per-turn / per-session model override
                                          #   (OCEAN-36). Drives this turn only, leaving the
                                          #   runtime's global model selection untouched, so
                                          #   independent client windows can each pin a model
                                          #   without racing through POST /v1/model.
```

Every field except `prompt` and `cwd` is optional. `thinking_level` and
`model_id` are per-turn overrides: they never mutate global runtime state, which
is what lets two ACP/surface windows run different models or reasoning efforts
against the same daemon concurrently. (`model_id` is OCEAN-36; source of truth
`crates/ocean-agent-sdk/src/lib.rs`, `AgentTurnRequest::model_id`.)

### Naming the client

`client_type` names the program that sends the turn. `ocean_core::clients` lists
every name Ocean knows and what it means. Any other name works too, but its
chats count as background work.

A chat belongs to the client that last named it. A client that a person types in
takes a chat over; a program does not take over a person's chat. A wake runs as
the chat it arrives in and changes neither its name nor its prompt.

AgentsWorld has three names. Send them only when `GET /health` reports `clients`
of `1` or more; an older daemon knows only `factory-console`.

- `agentsworld-chat`: a person typed the message.
- `agentsworld-thread`: a background chat. Nobody can answer a question there.
- `agentsworld-wake`: a report or a reminder. It is a wake.

### Turns of people

`POST /v1/agent/turns` and `POST /v1/sessions/{id}/compact` take an optional header
`X-Ocean-Operator` with the owner's key. A client that a person uses sends it, but
only to an Ocean on the same computer. With it and the name of a person's client the
turn gets a slot that programs have to leave, and goes first at a login that was rate
limited. A missing or wrong key refuses nothing: the turn then counts as a program's.
The web server of Ocean Surface sends the key with the turns of whoever is signed in.
A connected device needs no key. Programs must not send it; see
[People first](OPERATIONS.md#people-first).

### Sending a turn again after a lost reply

This section and the two after it describe how a program gives work to a session
today. [`SESSION_MESSAGES.md`](SESSION_MESSAGES.md) has the whole design and marks
what is still planned.

A caller that gets no reply cannot tell whether the turn started. With its own
`message_id` (a random UUID, new for every turn) it can send the same request
again, also after a daemon restart:

- Send it only when `GET /health` reports `session_messages` of `1` or more.
  An older daemon ignores the field. The reply echoes `message_id` when it was
  honoured, and the id is also the turn's `turn_id`.
- The same request again answers `200` with `"repeated": true` and the `turn_id`
  and `session_id` of that turn. `status` is the state it has reached since.
  A repeat needs no free turn slot, and it waits while the first copy is still
  being admitted.
- The same id with a different request answers `409` `message_id_conflict`, and
  so does the id of a recent turn that was sent without a `message_id`. Key
  order, null fields, `decision_token` and `client_context` do not count as a
  difference. The first `decision_token` stays in force.
- A refused turn leaves its id unused, so the same request can be sent again.
- `503` `message_not_saved` means that Ocean could not save the id. Nothing ran.
- `503` `message_lookup_failed` means that Ocean could not look the id up, so it
  does not know whether the turn has run. Send the same request with the same id
  again, never under a new one. `status` and `session_id` say nothing here.

This is how Ocean's own clients try again: the web app, the terminal,
`ocean prompt`, the courier hub and `oceanmesh`. Use the same rules.

- Read `GET /health` before every try. Another Ocean may answer by now, and one that
  does not know the ids would run a repeat as new work.
- Send what a person wrote, without `on_restart`, with an id only to an Ocean that
  reports `5` or more. An older one resumes such a turn only without an id, so there
  it goes without one, and only once.
- Wait 15 seconds for an answer, and longer for a request with pictures. Without one,
  try again after 1, 2, 4 and 8 seconds.
- Any answer of Ocean but `message_lookup_failed` is final, and so is every other
  `4xx`. Anything else counts as no answer.
- After the last try the web app waits until the connection or the person comes back.
  The others say that nobody can tell whether the turn runs.
- Once a program has its answer, a lost request for the result costs nothing. It asks
  again every 8 seconds at most: `ocean prompt` until Ocean has been away for five
  minutes, the courier hub and `oceanmesh` as long as the turn may take.

### When the daemon restarts during a turn

A daemon that starts looks at every turn with a `message_id` that the one before
it left unfinished, before it accepts requests. A turn that had ended keeps its
outcome. A turn that was cut off, by a crash or by a shutdown that did not wait
for it, ends as `interrupted`, and its caller decides how to go on. Ocean resumes
it, once, only when the caller sent `"on_restart": "resume"`. A program that does
not send the field therefore never gets a second turn that it did not start. What a
person wrote is different: with a `client_type` where a person writes, such as
`surface-web` or `tui`, a turn without `on_restart` is resumed once as well, as it is
without a `message_id`. `GET /health` reports `session_messages` of `5` or more when it
does; an older Ocean ends such a turn as `interrupted`:

- A resumed turn is one more turn in the same session, with the model, thinking
  level, turn limit and agent of the request. It is told that the daemon
  restarted, and to check what is already done before it repeats an action. The
  message stays `running`, with `attempt` `2` and the `turn_id` of the new turn.
  A turn that had not started yet starts with its own prompt.
- Nobody is there to answer a turn that was resumed with `resume`, so whatever needs
  an approval is denied at once. It never waits for a permission. `ocean prompt`
  says on stderr when that happened, and exits with 1 if it was started to allow
  those calls. What a person wrote asks that person, as before.
- `interrupted` with the reason `daemon_restarted` means that a restart ended the
  turn: it was not to be resumed, it had been resumed before, or it could not
  be resumed. That includes a request whose pictures had not reached the session
  yet, because Ocean does not save them anywhere else, and a turn whose agent is
  gone or whose connected device was removed. The daemon log says why, and so
  does the refusal when you send the work again under a new id.
- `interrupted` with the reason `unknown_outcome` means that Ocean cannot tell
  how far the turn got, such as when the session has a newer turn, or when the
  daemon was away for a day or more and finds no session. Check the session before
  you send the work again under a new id.
- A turn that was cancelled is never resumed. `POST /v1/requests/{id}/cancel`
  takes the `message_id` as well as the `turn_id`, also while the turn waits to
  be resumed. The reason is `cancelled`, or `by_ocean` when no caller had asked
  for it.

A cancel also stops the work beneath a message: what its turns have sent to other
sessions. `GET /health` reports `session_messages` of `4` or more when it does.
`POST /v1/messages/{id}/cancel` stops one message and answers like
`GET /v1/messages/{id}`. Repeated, or for a message that has ended, it changes
nothing. `POST /v1/messages/cancel` with `{"session_id": "<id>"}` stops all that a
session has running or waiting, and answers with the messages that it stopped, as
in the list. That includes its [jobs](SESSION_MESSAGES.md#jobs), whose `kind` is
`job`. `POST /v1/requests/{id}/cancel` stops the turn and does the same for its
session, but its jobs go on. For a message that [waits for a
provider](SESSION_MESSAGES.md#waiting-for-a-provider) it ends only that wait, and what the
message has sent goes on, also when the same cancel comes again. A message stays `running` until its turn has stopped.

A turn of the terminal, Zed or the Surface clients can send [helpers](SESSION_MESSAGES.md#helpers).
Its message is then `waiting`, without a result, until they have reported, and ends with
the text of its last turn. A turn that was sent without an id gets a message for this,
under its turn id. A turn of another client waits only for the answer to a question,
which comes only from an agent that [may ask](#answering-what-a-message-asks).

To be able to resume a turn, Ocean keeps its request until it is resumed or ends,
without the pictures, the `decision_token` and the `client_context`. It never stores
the request of a turn that it would not resume.

Send `on_restart` and `create_if_missing` only when `GET /health` reports
`session_messages` of `3` or more. The reply echoes `on_restart` when it was
honoured. A request with `on_restart` but no `message_id` is refused with `400`
`on_restart_requires_message_id`.

### Waiting for a turn and reading its result

A caller can wait for a turn that it sent with a `message_id`, and read how it
ended for 90 days, also after a daemon restart. Use this when `GET /health`
reports `session_messages` of `2` or more.

```text
GET /v1/messages/6f1c0c1e-8d0b-4b8e-9a51-0d6a6a0f7b11?after=a81f20c4d97be350&wait=30

200 { "ok": true,
      "id": "6f1c0c1e-8d0b-4b8e-9a51-0d6a6a0f7b11",
      "rev": "c07e51b2a3f4d680",    # send it as `after` to wait for the next change
      "state": "done",              # queued, running, waiting, done, failed, cancelled or interrupted
      "reason": null,               # why, when the turn is not done
      "session_id": "<id>",
      "turn_id": "<id>",
      "attempt": 1,                 # one more for each turn after a restart or a wait
      "from_label": "acp-zed",      # the client_type of the request
      "created_ms": 1797940800000,
      "started_ms": 1797940800000,
      "finished_ms": 1797940860412,
      "parent_id": null,            # the message that its sender worked on
      "deadline_ms": null,          # when it has to be finished
      "not_before_ms": null,        # until when it waits
      "cancel_ms": null,            # when it was asked to stop
      "question": null,             # what the turn asks, see below
      "permissions": [],            # this turn's part of GET /v1/permissions
      "result": {                   # null while the turn runs
        "text": "All tests pass now.\n",
        "error": null,              # the message of a failed turn
        "free_again_ms": 1798208400000,  # only when a limit stopped it: when to try again
        "truncated": false,
        "stop_reason": "completed",
        "model_rounds": 3,
        "usage": { "input": 1200, "output": 85, ... },
        "wall_ms": 60412 } }
```

- Without `after` the answer comes at once. With `after=<rev>&wait=<seconds>`
  (at most 55) it comes when the `rev` is another one, and otherwise when the
  time is up. The `rev` changes when the turn ends, is resumed after a restart or
  asks for a permission, when a permission is no longer pending, and when a question
  is asked or closed. Always send
  the `rev` of the last answer, so that a caller who can do nothing about it is
  held again. A daemon that shuts down answers held requests at once.
- Every state but `queued`, `running` and `waiting` is final. A turn that a program
  sends is never `queued`: a busy session answers `409` and a full daemon `429`.
  A turn is `running` until its session is
  free, so the session's next turn can be sent at once. The state is Ocean's own verdict: a turn
  that stopped at its round limit is `done` with `stop_reason` `max_turns`, and
  one that kept repeating the same step is `done` with `repeat`. What that means
  is up to the caller.
- `text` is all that the agent said in the turn. Of more than 32 KiB only the
  end is kept, and `truncated` is true. The session has the whole text.
- After a restart has resumed the turn, `text`, `usage`, `model_rounds` and
  `wall_ms` cover only the second turn. What the first one used is not in them.
- `error` is the message that `GET /v1/requests` shows. A provider's own error
  text is never saved, so after an hour or a restart `error` is only the kind of
  failure, such as `provider returned an error (status 429)`. `reason` is a short
  code, such as `provider_rejected`, and stays the same.
- `free_again_ms` is there when no route could serve the turn and at least one will
  be back when its limit ends (`session_messages` of `6` or more). A program decides itself whether to send the work
  again then. A person's chat in the terminal or the web app does it by itself, also when
  Ocean had woken it: its message is `waiting` with the reason `provider_limit`
  ([design](SESSION_MESSAGES.md#waiting-for-a-provider)).
- `result` is cleared 7 days after the turn. It is also null when Ocean stopped
  before it had saved the result. The session still has the text.
- After 90 days the message is removed, and its id would start a new turn. An
  unknown id answers `404` `message_not_found`, and so does the id of a refused
  turn. `503` `message_lookup_failed` means that Ocean could not read the
  message: ask again.

`GET /v1/messages?session=<id>&state=<state>&limit=<n>` lists messages, newest
first and at most 200, without `rev`, `question`, `permissions` and `result`. It
shows them as they are saved, so a turn can be final here a moment before its
session is free.
All three parameters are optional. Questions are in this list too, with the `kind`
`question` and the id of what asked as `parent_id`.

### Answering what a message asks

A turn that a program sends can stop and ask, if it runs as an `agent` whose
`agent.toml` lists the tool `session_ask`. Any other never does, so a program that
cannot answer has nothing to change. Use this when `GET /health` reports
`session_messages` of `7` or more.

The message is then `waiting` with the reason `question`, and its `question` is no
longer `null`:

```text
"question": { "id": "7be2...", "text": "Which configuration is in use?",
              "asked_ms": 1797940860412, "until_ms": 1798027260412 }

POST /v1/messages/7be2.../answer    { "text": "The second one." }

200 { "ok": true, "id": "7be2...", "answer": "The second one." }
```

- `POST` takes the id of the question, not that of the message. The first answer
  counts. Whoever sends another one, or the same one again after a lost reply, gets
  `200` with the first one.
- Ocean then goes on with the message in a new turn of the same session. It runs as
  the same agent on the same model, with the same `exact_model`, `thinking_level`,
  `max_turns` and `guidance`, and nobody can approve anything in it. `result`
  has the text of the last turn only.
- Nobody has to answer. After `until_ms`, which is 24 hours later, the agent is told
  that no answer came, and goes on without. An answer after that gets `409`
  `question_closed`, and so does one for a message that was cancelled meanwhile.
- `400` means that `text` is empty or has more than 32 KiB, and `404`
  `message_not_found` that there is no such question.

### Events of note

Beyond turn lifecycle deltas (`TurnStarted`, `AssistantTextDelta`,
`ToolCall*`, `TurnFinished`), two event families have surface-facing contracts:

- **`BrowserActivity { session_id, active }`** — emitted so the Chrome
  extension side panel can auto-focus while Ocean drives the browser and release
  afterward. Per OCEAN-77 the emission rule is contract-honest: every browser
  tool that performs a **live browser action** (a CDP round-trip to the running
  Chrome) emits `BrowserActivity { active: true }`. This includes the
  read-only-but-live tool `browser_list_tabs` (enumerates tabs over CDP). Four
  tools are **exempt** because they only touch what is in memory, with no CDP
  round-trip: `browser_captured_requests` and `browser_response_body` (the network
  capture), `browser_downloads` (the list of downloads) and
  `browser_enable_downloads` (where those that complete go). Source of truth:
  `crates/ocean-runtime/src/tools/browser/mod.rs` (module-level contract comment
  + `active_result`). `BrowserActivity` is session-bearing and obeys Invariant 5.
- **`Extension { extension, payload, scope }`** — the catch-all for council /
  extension events; its `scope`-based delivery is the Invariant 5 exception
  documented above.

## Persistent Rooms (OCEAN-65)

The **persistent `Room`** is Ocean's durable collaboration entity. A `Room`
owns a free-form id (`RoomKey`), a name, a participant roster, created/updated
timestamps, an append-only transcript, and an optional trigger policy. Its
lifecycle is namespaced under `/v1/rooms/persistent`. Source of truth:
`crates/ocean-core/src/lib.rs` (`Room`, `RoomKey`, `RoomParticipant`,
`RoomMessage`, `RoomTriggerPolicy`, `RoomTriggerEvent`, `evaluate_trigger_policy`)
and `crates/ocean-store` (`RoomReader` for every read, `RoomWriter` and its `RoomStore` trait for every change, `RoomStoreError`).

Routes (all registered by `room_routes()` in `crates/ocean-daemon/src/main.rs`; JSON routes use typed `{ ok, error }` bodies with 400 on a bad key and 404 on an unknown or soft-closed room; SSE is streaming; retry returns strict status codes). The table below is the COMPLETE room surface — one row per registered method and path, in the order `room_routes()` registers them — and it is executable, not descriptive: `router_contract_room_route_table_and_architecture_counts_are_in_parity` in `crates/ocean-daemon/src/main.rs` fails if the router registers a `/v1/rooms` route this table does not carry, if this table carries a row the router does not register (a wrong method is such a row), or if the rows fall out of registration order. `GET`/`PUT /v1/me`, the daemon owner identity, share the router group but are not room routes; `OCEAN_RUNTIME_OPERATOR_GUIDE.md` documents them beside the full daemon quick reference.

The **Auth** column names what a caller must present BEYOND reaching the daemon. `Loopback trust only` is the honest reading of most rows: the daemon is a local trust boundary with no HTTP authentication of its own (see `OCEAN_BIND` and the browser trust set in `OCEAN_RUNTIME_OPERATOR_GUIDE.md`), so on those routes reaching the socket IS the grant. Three global layers apply to every row and are not repeated per row: every request needs an allowlisted `Host` (421 `host_not_allowed`, `crates/ocean-daemon/src/host_guard.rs`); every non-GET/HEAD/OPTIONS request is refused when it carries a `Cookie` or a present `Origin`/`Referer` outside that trust set (403 `ambient_credential_rejected` / `foreign_origin_rejected`, `crates/ocean-daemon/src/cross_site_write.rs`), so a browser page cannot drive a roster-asserted write directly; and an absent `Origin` passes, so a write laundered through a surface proxy is that proxy's gate, not this table's. All of this describes the owner's port: the door for connected devices, port 4783, serves only the routes that `crates/ocean-daemon/src/devices/door.rs` names, those in `RULES` for every connected device and those in `SEND` for one with the `send` right, and the checks in that file replace both the loopback trust and the three layers, so a device's write carries its cookie and the door's own `Origin`, and a wrong `Host` is 403 `wrong_address`. `Roster-asserted <field>` means the caller NAMES an identity and the daemon checks that name against the live roster inside the same store guard as the write, refusing an Agent's or System's identity with a typed 403 — an assertion the room can refuse, not a credential the client holds. `X-Ocean-Operator` is the header-only operator key (`crates/ocean-daemon/src/room_operator.rs`): a cookie-bearing or foreign-origin request is refused on its shape before the value is compared, a wrong key is 403 `operator_credential_invalid`, and where the header is the only authority a missing header or an unconfigured key file is 503 (`operator_credential_missing` / `operator_identity_unavailable`) rather than a fall back to loopback trust. `+ decision_id` marks the operator mutations that also demand a replay-safe decision id (a replay with different content is a 409). `Daemon-held room bearer` marks the federation lanes: the room's Bedrock credential stays in this process and no client-supplied bearer is ever read. `Loopback trust only; per-reader room state` marks the four routes that read or replace state belonging to the local reader alone and never to the room — the read cursor (what this reader has read) and the per-room prefs (`{ muted }`, whether this reader wants the room's attention signals) — and the rule is by design: the operator key marks owner authority OVER the room (its agent bindings, resources, profile, roster retirement, run permissions and per-room agent settings), not a login for the reader's own view, so these routes carry no operator gate, no other member or federation peer ever sees the values (the store keeps them local, `ocean_core::RoomPrefs` is "owner-local; never federated"), and every first-party surface writes them without the key (the Surface web proxy lends the operator key only on `PUT /v1/me`, the run-permission decision and the agent-settings PUT, and with a turn as proof that a person waits). The daemon's `router_contract_operator_gates_match_the_room_route_table` test holds this column against the router: every row claiming `X-Ocean-Operator` as its only authority refuses a header-less request with 503 `operator_credential_missing`, no other row answers with that refusal, the rows marked per-reader are exactly those four, and the operator-ungated mutations are pinned as a list, so a new mutation lands here with its real auth rule or fails the test.

| Method | Path | Purpose | Auth |
| --- | --- | --- | --- |
| `GET` | `/v1/rooms/connection` | Read the operator-owned first team-service selection (configured origin and status; never a credential or token). | `X-Ocean-Operator` |
| `PUT` | `/v1/rooms/connection` | Set the first team-service origin `{ origin }` exactly once, guarded: refuses an already-configured connection, an existing federation, an invalid origin, and an unavailable service; activation happens at daemon restart, not here. | `X-Ocean-Operator` |
| `GET` | `/v1/rooms/agents/{package_id}/renewal` | What changed in one agent folder since each room approved it: files by name, tools asked for, grants a renewal keeps or drops, and the agent's `state` per room. | Loopback trust only |
| `POST` | `/v1/rooms/agents/{package_id}/renewal` | Approve the folder as it is now in those of `room_ids` whose agent stopped because it changed. Each room keeps its rights; a paused or revoked agent stays so, and one room's refusal does not stop the others. | `X-Ocean-Operator` + `expected_definition_digest` (409 `definition_digest_mismatch` when the folder changed again) |
| `GET` | `/v1/rooms/persistent` | List open rooms as one bounded page (`?limit=&cursor=`, with `next_cursor` and `has_more`), most recently updated first, plus per-room `read_states` and the additive owner-local `muted`. | Loopback trust only; the read-cursor principal is daemon-derived, never caller-supplied |
| `POST` | `/v1/rooms/persistent` | Create a room from `{ key, name, trigger_policy?, workspace_root? }`; a policy enabling `on_ci_failure` is refused (400 `trigger_policy_unwired`) and a `workspace_root` that does not resolve to an existing absolute directory is 400 `invalid_workspace_root`. | Loopback trust only |
| `GET` | `/v1/rooms/persistent/{key}` | Fetch one OPEN room: one bounded transcript page (from the first row on, or as the query of `/transcript` says) with `has_more`/`next_seq`/`prev_seq`, access projection, retirement aliases and `agent_owners`; a soft-closed room is 404. | Loopback trust only |
| `PATCH` | `/v1/rooms/persistent/{key}` | Update `{ name?, trigger_policy?, workspace_root? }` on the absent-vs-`null` contract (absent is unchanged, `null` clears the policy or unbinds the workspace); an unknown field is 400 `invalid_request`; open rooms only; create's CI refusal applies. | Loopback trust only |
| `GET` | `/v1/rooms/persistent/{key}/inspect` | Bounded identity read: room id and name, `closed`, the local owner member id and the capped alias projection; no transcript, workspace or credential data. | Loopback trust only |
| `POST` | `/v1/rooms/persistent/{key}/close` | Soft-close the room: suspend its agents, append its durable close marker, cancel its active turns and stop its federation task; the frozen room stays readable through `/snapshot` and `/transcript`. | `X-Ocean-Operator` when the header is present (a presented credential is never downgraded to the member lane; refusal is 403, an unconfigured key 503), otherwise roster-asserted `?actor_id=` (400 when absent, 403 `forged_closer` for an Agent or System identity) |
| `GET` | `/v1/rooms/persistent/{key}/agents` | List the room's durable agent bindings with the owner member, its eligibility, and each agent's `state` as it is now (`ready`, `folder_missing`, `folder_unreadable`, `changed`, `model_unavailable`, `suspended`, `revoked`). | Loopback trust only |
| `POST` | `/v1/rooms/persistent/{key}/agents` | Authorize one exact room member / package / digest binding with its activation, context, memory and capability-grant policies. | `X-Ocean-Operator` + `decision_id`; a missing header or unconfigured key is 503 |
| `POST` | `/v1/rooms/persistent/{key}/agents/bootstrap` | Atomically establish or verify the Local room owner plus the package-derived Agent roster tuple, authorizing no execution. | `X-Ocean-Operator`; a missing header or unconfigured key is 503 |
| `GET` | `/v1/rooms/persistent/{key}/agents/preview/{package_id}` | Non-authorizing preview of a package's digest, grantable and unavailable capabilities, any existing member or binding, and the grants that a new approval keeps (`kept_grants`). | Loopback trust only |
| `GET` | `/v1/rooms/persistent/{key}/agents/{agent_member_id}` | Inspect one binding (404 `agent_binding_not_found`). | Loopback trust only |
| `POST` | `/v1/rooms/persistent/{key}/agents/{agent_member_id}/reauthorize` | Approve the current full package digest and bump the authority generation; older-generation turns are cancelled. A right that the body does not name keeps its value. | `X-Ocean-Operator` + `decision_id` |
| `POST` | `/v1/rooms/persistent/{key}/agents/{agent_member_id}/suspend` | Suspend a binding and cancel its older-generation in-flight turns. | `X-Ocean-Operator` + `decision_id` |
| `POST` | `/v1/rooms/persistent/{key}/agents/{agent_member_id}/resume` | Resume a binding under a new authority generation. | `X-Ocean-Operator` + `decision_id` |
| `POST` | `/v1/rooms/persistent/{key}/agents/{agent_member_id}/revoke` | Terminally revoke a binding and cancel its in-flight turns. | `X-Ocean-Operator` + `decision_id` |
| `POST` | `/v1/rooms/persistent/{key}/agents/{agent_member_id}/invoke` | Queue one explicit turn for a bound agent from a durable same-room message (`{ invoked_by, message_seq, decision_token? }`); 202 with the admission, request and session ids. | Roster-asserted `invoked_by` — a local non-Agent, non-System participant or a federated `User` member — who authored `message_seq` (403 `invoke_membership_required` / `invoke_author_mismatch` / `invoke_message_not_found`); the binding must be admissible (409 `agent_binding_required`) |
| `POST` | `/v1/rooms/maintenance/run` | Run the store-wide retention and attachment-orphan sweep now and answer with its report. | `X-Ocean-Operator`; there is no room to be a member of, so a missing header or unconfigured key is 503 |
| `POST` | `/v1/rooms/persistent/{key}/participants` | Join: add one participant to the roster and append the `ParticipantJoined` marker. | Loopback trust only; a `human` join is always the daemon owner (body `id`/`display_name` ignored), `system` is refused (400 `forged_participant_kind`), and an `agent` must resolve to a folder agent whose `owner_id` is a Human already on the roster |
| `DELETE` | `/v1/rooms/persistent/{key}/participants/{participant_id}` | Leave: remove one participant and cancel the room requests the roster no longer admits. | Loopback trust only |
| `POST` | `/v1/rooms/persistent/{key}/participants/{participant_id}/retire` | Retire a placeholder human (`surface-operator`, `web-<16 hex>`) into a live member: moves the owner role and agent ownership, records an alias, appends an audit row. | `X-Ocean-Operator` + `decision_id` |
| `POST` | `/v1/rooms/persistent/{key}/attachments` | Upload one file as raw bytes (8 MiB cap, 413 `attachment_too_large`) with its metadata in the query, and a transcript marker in the same transaction. | Roster-asserted `?uploader_id=` (403 `forged_attachment_author` for an Agent or System identity; an off-roster id is refused by the store) |
| `GET` | `/v1/rooms/persistent/{key}/attachments` | List the room's attachments, metadata only; a soft-closed room is served as an audit read with `closed: true`. | Loopback trust only |
| `GET` | `/v1/rooms/persistent/{key}/attachments/{attachment_id}` | Download the verified bytes under a content type DERIVED from the bytes, never the declared one, with `nosniff` and `Content-Disposition: attachment`. | Loopback trust only |
| `DELETE` | `/v1/rooms/persistent/{key}/attachments/{attachment_id}` | Remove the row and then its bytes, recording in the transcript who removed it. | Roster-asserted `?actor_id=` (403 `forged_attachment_author`) |
| `GET` | `/v1/rooms/persistent/{key}/resources` | List safe contributed-folder grant projections without local roots. | Loopback trust only |
| `POST` | `/v1/rooms/persistent/{key}/resources` | Grant one validated local folder to room agents with generation-bound access. | `X-Ocean-Operator` + `decision_id` |
| `GET` | `/v1/rooms/persistent/{key}/resources/{resource_id}` | Read one safe grant projection with its effective expiry status (404 `resource_not_found`). | Loopback trust only |
| `DELETE` | `/v1/rooms/persistent/{key}/resources/{resource_id}` | Revoke one grant permanently and advance its generation. | `X-Ocean-Operator` + `decision_id` |
| `POST` | `/v1/rooms/persistent/{key}/resources/{resource_id}/suspend` | Suspend one grant. | `X-Ocean-Operator` + `decision_id` |
| `POST` | `/v1/rooms/persistent/{key}/resources/{resource_id}/resume` | Resume one suspended grant. | `X-Ocean-Operator` + `decision_id` |
| `POST` | `/v1/rooms/persistent/{key}/resources/{resource_id}/list` | Operator preview: a bounded confined listing through the named agent's current binding and per-call resource authority, audited. | `X-Ocean-Operator`; the body's `agent_member_id` must hold an active binding |
| `POST` | `/v1/rooms/persistent/{key}/resources/{resource_id}/read` | Operator preview: one bounded UTF-8 chunk through the same admitted read tool and resource authority, audited. | `X-Ocean-Operator`; the body's `agent_member_id` must hold an active binding |
| `POST` | `/v1/rooms/persistent/{key}/summarize` | Write the room's single `room-summary` artifact from the last summary and the chat messages after the one it reaches (`covers_seq`), in ONE bounded model turn. Ocean does the same on its own after 200 new messages in a room with an active `room_history` agent. | Roster-asserted `requested_by` (403 `forged_artifact_author` for an Agent or System identity, 403 off-roster); 429 `at_capacity` at the turn limit |
| `GET` | `/v1/rooms/persistent/{key}/profile` | Read the references-only room profile and this node's credential-slot status, never a credential value. | Loopback trust only |
| `PUT` | `/v1/rooms/persistent/{key}/profile` | Replace the room profile references with a replay-safe decision and a content-minimal audit row. | `X-Ocean-Operator` + `decision_id` |
| `POST` | `/v1/rooms/persistent/{key}/messages` | Append one chat message (`{ author_kind?, author_id?, body, thread_parent_seq?, message_id? }`), then evaluate the trigger policy against its @-mentions; in a federated room the daemon enqueues the post to its outbox and answers 202, with `thread_dropped: true` when it was a reply, because shared rooms have no threads yet, or 413 `message_too_large` when the other members could not read it. | Roster-asserted author: a `human` post is authored as the daemon owner (who must be on the roster), a `bot` post names `author_id` (403 `author_not_in_roster`); `agent` and `system` are daemon-only kinds (403 `forged_author_kind`); federated posts ride the daemon-held room bearer |
| `POST` | `/v1/rooms/persistent/{key}/invites` | Mint a federated invite `{ recipient_name?, ttl_minutes? }`, registering a Local room with Bedrock first. | Daemon-held room bearer; a Local room without a credential registers with `OCEAN_FEDERATION_OWNER_TOKEN` (503 `federation_unavailable` when unset), which then becomes that room's stored bearer; neither is ever surface-submitted |
| `POST` | `/v1/rooms/persistent/invites/redeem` | Redeem `{ code }` restart-safely and self-join the room its scope resolves to; raw access projection plus `room_key`. | The invite `code` IS the grant; the minted room bearer stays in the daemon |
| `POST` | `/v1/rooms/persistent/{key}/members/agents` | Register this daemon's safe local agent descriptors `{ agent_names }` with the room's federation peer. An agent folder that does not load answers 400 `agent_unresolved` with the reason. | Daemon-held room bearer (409 `federation_conflict` for a room without a credential, 403 `federation_forbidden` when revoked) |
| `GET` | `/v1/rooms/persistent/{key}/board` | The card board of a room, open or closed, and `last_seq`, the room's newest message, from where `/events?after_seq=` goes on. Reads only the messages that carry a card. | Loopback trust only |
| `GET` | `/v1/rooms/persistent/{key}/transcript` | Read one bounded transcript page, ascending: the rows after `?after_seq=N`, the newest ones before `?before_seq=N`, the newest of all with `?tail=true`, or one thread with `?thread=N`; `limit` bounds it, `next_seq` and `prev_seq` lead on and back, and queries that contradict each other are 400. A soft-closed room is served as an audit read. | Loopback trust only |
| `POST` | `/v1/rooms/persistent/{key}/artifacts` | Record what the room produced as a task, decision or note, with a System transcript line in the same transaction. | Roster-asserted `author_id` (403 `forged_artifact_author` for an Agent or System identity, 403 off-roster) |
| `GET` | `/v1/rooms/persistent/{key}/artifacts` | List the room's artifacts, most recently changed first. | Loopback trust only |
| `GET` | `/v1/rooms/persistent/{key}/artifacts/{artifact_id}` | Read one artifact: the cheap half of the compare-and-swap loop (404 `unknown_artifact`). | Loopback trust only |
| `POST` | `/v1/rooms/persistent/{key}/artifacts/{artifact_id}/amend` | Rewrite one artifact in place, or pin it for the room's agents (`pinned`), under `expected_version` compare-and-swap (409 `artifact_version_conflict`, never a silent merge). | Roster-asserted `author_id` (403 `forged_artifact_author`, 403 off-roster) |
| `GET` | `/v1/rooms/persistent/{key}/snapshot` | Hydrate the room: entity, roster, one bounded transcript page (query as for `/transcript`), `last_seq`/`next_seq`/`prev_seq`/`has_more`, access projection, aliases and `closed`; a soft-closed room is served as an audit read. | Loopback trust only |
| `GET` | `/v1/rooms/persistent/{key}/runs` | The room's recent agent work cards, oldest first, bounded. | Loopback trust only |
| `POST` | `/v1/rooms/persistent/{key}/runs/{run_id}/permission` | The owner's in-room approve or deny for a run's pending tool permission (`{ permission_id, tool?, decision, by_person? }`); anything but the run's current pending request is a 409, and so is an allow without `by_person` for a call that needs a person. | `X-Ocean-Operator`; a signed-in first-party Surface host may present the key on the owner's behalf (`room_operator.rs` module doc) |
| `GET` | `/v1/rooms/persistent/{key}/agents/{agent_id}/settings` | Per-room agent overrides (instructions overlay, model); local only, never federated. | Loopback trust only |
| `PUT` | `/v1/rooms/persistent/{key}/agents/{agent_id}/settings` | Replace the per-room agent overrides; empty fields clear them. | `X-Ocean-Operator`; a signed-in first-party Surface host may present the key on the owner's behalf |
| `GET` | `/v1/rooms/persistent/{key}/search` | Case-insensitive chat-message body search (`?q=&limit=`), newest first. | Loopback trust only |
| `GET` | `/v1/rooms/inbox` | Mentions of, and thread replies to, the local owner across the most recently active open rooms (`?limit=`). | Loopback trust only; "me" is daemon-derived |
| `GET` | `/v1/rooms/changes` | SSE for a client that keeps the room list: `ready` when no later change can be missed (load the list then), and `room_change` `{ key, last_seq, read_seq, room }` for each room that changes, at most once a second per room. `room` is the row as `GET /v1/rooms/persistent` has it, or `null` once the room left the list; `last_seq` and `read_seq` are its `read_states`. | Loopback trust only |
| `GET` | `/v1/rooms/persistent/{key}/prefs` | The local reader's per-room prefs `{ muted, archived, local_only }`; kept here, never federated. `local_only` keeps the room's agents and summary on models on the owner's own computers. | Loopback trust only; per-reader room state |
| `PUT` | `/v1/rooms/persistent/{key}/prefs` | Replace the local reader's per-room prefs (strict body, 400 `invalid_request`); the mute is this reader's attention setting, not a room setting other members see. | Loopback trust only; per-reader room state — by design no operator gate, like the read cursor; the Surface writes it without the key |
| `GET` | `/v1/rooms/persistent/{key}/events` | Merged SSE: the initial full `room_access` projection, then id-bearing `room_message` replay from `?after_seq=` or `Last-Event-ID`, plus the access, read-cursor and agent-run tails, and with `?list=true` also the events of `/v1/rooms/changes`; open non-`call:` rooms only. | Loopback trust only |
| `GET` | `/v1/rooms/persistent/{key}/read-cursor` | The daemon-owned read-cursor projection for a Local room, or the mirrored upstream cursor for a Live room; other access states are 409 `room_read_cursor_unsupported`. | Loopback trust only; per-reader room state; the Live mirror rides the daemon-held room bearer (403 `membership_revoked` from upstream) |
| `PATCH` | `/v1/rooms/persistent/{key}/read-cursor` | Advance the read cursor `{ read_seq }` monotonically and publish the `room_read_cursor` wake. | Loopback trust only; per-reader room state — by design no operator gate; same Live-room bearer rule as the read |
| `POST` | `/v1/rooms/persistent/{key}/outbox/retry` | Durably requeue one locally-authored federated event `{ client_event_id }` still awaiting Bedrock confirmation; 202, and no network call of its own. | Loopback trust only (403 `room_access_revoked` for a revoked room) |
| `POST` | `/v1/rooms/persistent/{key}/outbox/discard` | Delete one locally-authored federated event `{ client_event_id }` that was refused (`failed`); 200 with the access projection, 409 for a pending one, which may have been sent. | Loopback trust only |
| `POST` | `/v1/rooms/{room_id}/livekit-token` | Mint a LiveKit join token for web in-room voice and video. A `call:` id must name a server-authored room that still EXISTS and is open (404 otherwise); any other id is admitted with no store check, which is what lets a fresh surface room get a token before it is durable. | Subscribe by default; PUBLISH requires `X-Ocean-Publish-Token` or `Authorization: Bearer` matching `OCEAN_LIVEKIT_PUBLISH_TOKEN`, and fails closed when that secret is unset |

**Transcript** is a flat, append-only event log of `RoomMessage` entries, each
carrying author attribution (`author_id`, `author_kind`), a `kind`
(`Message` / `ParticipantJoined` / `ParticipantLeft` / `System`), a body, and a
store-assigned monotonic `seq` so clients can request `after_seq` tails.

**Trigger-policy evaluation** is the pure, I/O-free
`evaluate_trigger_policy(policy, event) -> TriggerDecision` in `ocean-core`. The
optional `RoomTriggerPolicy` gates each `RoomTriggerEvent` variant one-for-one:
`on_mention` ↔ `Mention`, `on_thread_reply` ↔ `ThreadReply`,
`on_component_event` ↔ `ComponentEvent`, `on_schedule` (cron) ↔ `Schedule`. An
absent policy (`None`) never convenes. A positive `TriggerDecision`
(`should_convene: true`, optional `target_participant`, human-readable `reason`)
is the seed for auto-convene; the daemon evaluates it at the transcript/
component-event wiring point.

**Access projection** is a typed, store-owned `RoomAccessProjection` (a struct, not a tagged variant) returned on room detail (`GET /v1/rooms/persistent/{key}`) and snapshot (`GET /v1/rooms/persistent/{key}/snapshot`). Access states are exact `local`, `connecting`, `live`, `recovering`, and `revoked`. `members` and `outbox` are skip-when-empty struct fields, not variant-confined fields. Outbox stays separate and never enters the confirmed transcript before Bedrock confirmation. Rooms without an access row (including the frozen soft-closed fixture) default exact `local`.

**Pending outbox** is durable per-room storage of locally-authored federated events awaiting Bedrock confirmation. `POST /v1/rooms/persistent/{key}/outbox/retry` accepts `{ "client_event_id": "<id>" }` and returns 202 on successful durable requeue, 403 revoked, 404 for an unknown room or item, 409 pending/local, 400 for malformed/non-object body, or sanitized store 500 on internal error. `POST .../outbox/discard` takes the same body and deletes a `failed` item for good, also in a revoked room; a `pending` one may have been sent and is a 409. Outbox durability lives in `ocean-store`; the routes own only HTTP validation, store lookup, and wake publication — they perform no network call themselves.

**Post ids.** A post may carry `message_id`, a UUID of the sender's own, when `GET /health` reports `room_messages` of `1` or more; an older daemon refuses the field. The id is unique in its room. The same id with the same text and thread is the same post: the answer has `repeated: true` and the first message (200) or the outbox (202), and nobody is woken again. The same id with anything else is 409 `message_id_conflict`. In a shared room the id becomes the `client_event_id`, and only the text counts.

**Federation bridge (S2 P2-B/P2-C).** `ocean-daemon::room_federation` owns one AppState-held supervisor with one cancellable task tree per open credentialed room. It subscribes to Bedrock's header-bearer room SSE from the store cursor, commits a safe roster before first ingest, maps authenticated message rows through the store's atomic `ingest_confirmed_event`, and publishes transcript/access hints only after commit. A duplicate publishes nothing; non-message rows advance only the access cursor. A message that is itself at fault, larger than 64 KB or not readable, becomes one System line ("A message from <time> could not be shown: <reason>.", with the time that the row gives) in the same transaction as the new cursor. That needs a row that names this room and its own number. A failed roster read, a locked database, a lost connection, another room's row or a number that goes back skips nothing: the room tries again, after a wait that grows to five minutes, and `rooms_behind` in `GET /health` lists it with `room`, `reason` (`relay_not_configured`, `relay_unreachable`, `roster_unavailable`, `unexpected_event`, `local_database`) and `since`. The sender periodically scans the durable Pending outbox and posts exact one-at-a-time producer tuples; a `201` is only remote-persistence acknowledgement and leaves transcript/outbox unchanged until ordered SSE confirms the full tuple. Transport/429/5xx preserve Pending, and the sender tries again after a wait of its own that grows to five minutes while the connection stays and the room receives; row/schema conflicts fail that row; auth/scope failures revoke the room with Pending cleanup before Revoked persists. No store guard crosses network I/O. Missing/invalid `OCEAN_FEDERATION_URL` moves open credentialed rooms to Recovering.

P2-C splits Local and federated intent authority at credential installation. Local messages retain immediate 201 append/trigger behavior; federated human posts ignore browser identity, and bound-agent replies use the opaque bound member id. Both allocate only a durable Pending outbox row, return/use 202, and await ordered SSE confirmation before transcript append or trigger claim. Mention ids resolve only against the current safe member projection. Confirmed claims require positive current User roster evidence and local mention policy; dispatch then revalidates a current safe locally-owned Agent roster member plus its private binding, while fallback-Human and Agent authors claim nothing. The claim journal commits before an unbounded nonblocking daemon dispatch channel, giving at-most-once local execution without P2-B-era backfill. Federated agent replies re-enter the outbox and local-only audit/failure rows are not appended.

The daemon-only control plane adds owner invite creation, idempotent `{code, redemption_id, token}` recovery plus bodyless self-join, and ordered safe-agent registration. `OCEAN_FEDERATION_OWNER_TOKEN` is used only to register a Local room and is never surface-submitted. Every pending redemption survives restart; existing rooms start first, then a concurrency-four worker attempts every listed triple once. Registration keys are domain-separated SHA-256 over stable instance/room/agent identity and cross only in the daemon-to-Bedrock agent batch alongside the allowlisted public description/model/skill-count/subagent-name fields. Bearers cross only in daemon-authenticated Bedrock requests. Neither bearer nor registration key enters a surface request, projection, transcript, log, or error; local paths/tools/provider credentials and permission posture never cross Bedrock.

**Merged SSE** (`GET /v1/rooms/persistent/{key}/events`) delivers both `room_access` and `room_message` frames on a single stream. The initial frame is a full `room_access` projection (no `event.id`) reflecting the committed access state; `room_message` replay follows via `Last-Event-ID` (numeric or 400, wins over `after_seq`). Each open stream has one task. After a change is saved, a hint reaches only the streams of its room; it carries no content, and the task rereads SQLite, also after hints that it missed. `room_read_cursor` and `room_agent_run` frames follow the same way. With `list=true` the `ready` and `room_change` events of `GET /v1/rooms/changes` come on the same stream, also before the first `room_access`, so that a browser needs one connection for a room and the list. A stream stays open after its room is closed and gets no message after the marker. Message gap recovery pages ascending; access dedup compares the full projection. Unknown/closed rooms return 404; `call:` rooms return the typed unsupported rejection.

## Implementation Anchors

Runtime side:

- `crates/ocean-agent-sdk/src/lib.rs`: `AgentSessionCreateRequest`,
  `AgentSessionCreateResponse`, `AgentTurnEvent::session_id`.
- `crates/ocean-agent/src/lib.rs`: session creation and workspace binding.
- `crates/ocean-daemon/src/main.rs`: `POST /v1/agent/sessions`, surface turn
  guard, and scoped SSE filtering.

Surface side:

- `../ocean-surface/crates/ocean-surface-ui/src/daemon.rs`: shared
  web/extension/Tauri daemon client, scoped event URL, and
  create-session-before-turn flow.
- `../ocean-surface/crates/ocean-tauri/src/lib.rs`: native shell composition
  around the shared Surface UI.
- `../ocean-surface/crates/ocean-surface-proxy/src/main.rs`: forwards
  `POST /v1/agent/sessions` and preserves `?session_id=...` on SSE.

## Legacy Notes

Older docs may discuss TUI rooms, tmux layouts, or room guidance. Treat those as
TUI/runtime reference material unless they explicitly point back to this
contract. Archived client implementation plans are not current architecture.

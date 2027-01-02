# ocean-daemon — HTTP Daemon

## Voice STT upstream core (#1783)

`voice_speech.rs` owns typed, sanitized STT provider errors, provider/local-kind
selection, duration-scaled request timeouts, multipart builders, and the
injectable-URL `transcribe`/shared `stt_post` path. `POST /v1/voice/stt`
supplies `XAI_STT_URL` for xAI and falls back to OpenAI (`transcribe_openai`)
via `resolve_openai_realtime_api_key()`. Verify with
`cargo test --locked -p ocean-daemon --bin ocean-daemon voice_speech`.


## Purpose

This crate owns the long-running Ocean HTTP service on `:4780`, including API routes, SSE event streaming, daemon runtime authority, and client-facing turn orchestration.

## Ownership

- **Scope:** `crates/ocean-daemon/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Primary responsibilities:** daemon API, health endpoints, turn/event routes, runtime wiring, permission boundary enforcement

- `build.rs` embeds the full `OCEAN_BUILD_REVISION` (falling back to local
  `git rev-parse HEAD`, then `unknown`) and optional `OCEAN_RELEASE_VERSION`.
  `/health` exposes these as `revision` and nullable `release`, while retaining
  `version` and the legacy short `rev` for existing readers.

- `GET /v1/models` exposes qualified xAI ids in `models` and `routes`. Verify
  auth-file readiness, folder-agent selection, and the streamed tool round
  trip with `cargo test --locked -p ocean-daemon --bin ocean-daemon xai_`.

## Trusted project commands (#725, #726)

`GET /v1/agent/project-commands?cwd=...` resolves current operator grants off
the async executor and returns metadata, canonical root and diagnostics only.
Explicit `AgentTurnRequest.project_command` expands against fresh grants/templates
before user-turn admission or persistence, retaining the canonical resolved cwd.
Invalid/stale intent fails closed; plain slash-looking prompts remain ordinary
text. Named-agent, permission, model and session policies still apply. TUI
invocation remains deferred; catalog metadata grants no execution authority.
Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon project_compat_command`
and `cargo test --locked -p ocean-daemon --bin ocean-daemon router_contract`.

## Device actions (#526)

`src/device_actions/` and `src/device_actions.rs` run agreed actions on other
machines over SSH. The reference for a person is `../../docs/DEVICE_ACTIONS.md`.

- `registry.rs` takes daemon-owned `devices.toml` whole or not at all. A
  `RegistryError` names the device, the action and the broken rule, never a value
  from the file. The pure half of a run lives here too: argument rules, the fixed
  argv with the requester that Ocean fills in, and `read_output`, which passes on
  only the declared fields of an answer.
  `merged` puts the machines that joined through `/connect` into the same registry, under
  their names and with `status`. A table of the file with such a name may only add actions,
  and one without `host` and without a joined machine is an error, so a removed machine
  does not come back. Everything that needs the registry calls `DeviceRegistry::of`.
- `joined.rs` is what a machine has to show before `devices/machine.rs` keeps it, and the
  call that has its gate clean up.
- `ssh.rs` starts ssh with fixed options and one device's settings: one identity
  through `-o IdentityFile=`, which unlike `-i` has no fallback to a person's own
  keys, and one host key in a known-hosts file that Ocean writes. Every remote word
  is quoted. An `Err` means that no action ran. If ssh ends without an exit code,
  its login line decides between "nothing ran" and "nobody knows". `check_limits`
  sends a harmless command that no gate allows before the first action after a start
  or an edit, and daily; only a clear refusal after a login by key passes. A
  connection that breaks before the answer is `connection_lost`, not a failed check.
- `device_actions.rs` authorizes, reserves, runs and records one attempt, for a Room
  agent (`Caller::Room`), for a chat of the owner (`Caller::Chat`) or for
  `POST /v1/devices/{device}/actions/{action}` (`Caller::Owner`: reading actions
  only). The device hears the package name or `owner`; the ledger keeps the member ID,
  or the chat's ID. Only a Room agent's attempt gets a Room line.
- `chat.rs` offers every action of the file to a chat, the first 40 at most. Who gets
  it is `harness_profile::machines`: the `machines` field of the client that sent the
  turn, not of the chat it runs in, and the turn's decision token; a turn that Ocean
  starts itself gets none. A chat needs no grant, so `authorize` loads the file again
  right before ssh and wants the action and its machine unchanged.
- An action that writes asks through `explicit_permission_preview`, so in every
  approval mode, for a Room as well as for a chat. `DeviceToolBinding::prepare` is the
  one place that decides whether a call can run at all; the question and the run both
  begin there. `execute` refuses a change with `not_asked` unless the same input was
  asked about.
- What a machine prints on stderr reaches only the daemon log. Nothing a machine
  says reaches the ledger or a Room.
- Binding projections always include `device_action_grants` (empty or effective
  registry-backed operator grants). Package previews publish the same additive
  list as eligible declarations only; the nested binding retains held grants.
  Neither includes a host, account, host key, identity path or argv. The
  daemon-generated `room_wire_fixtures` test pins empty and populated responses in
  `tests/fixtures/room-wire/`.
- The audit payload (#601) has only the input kind, up to 16 checked ASCII argument
  names and an omission flag (1136 serialized bytes at most). A reason is attached
  only at dispatch and serialized only for attempts that were sent.
- Every attempt is reserved after `check_limits` and before the action is sent (#602),
  in the durable ledger and in `uses.rs`: one small file per machine and action, which
  all callers share. An attempt that did not run gives its use back and starts no
  cooldown. `open_since` is the start of a change whose end nobody saw, also after a
  crash. It blocks nothing for good: the next question shows it, and `reserve` accepts
  the call only if every question showed the value that is stored now. Without an
  absolute Ocean state path both files are in the daemon's config folder.
- A stopped turn drops the whole call. `AttemptGuard` then records what may have
  happened: `not_known_whether_it_ran` for a writing action from the moment its ssh
  starts, with or without a login.
- Tests put a script in the place of ssh (`ssh::fake::FakeSsh`). None may contact a
  machine. Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon device_`.

## Connected devices

`src/devices.rs` owns the devices that may use Ocean: `list.rs` the saved list,
`joining.rs` the one-time code and the owner's yes, `door.rs` the port they come
through, `tailnet.rs` the way to that port, `web.rs` the web app and the Connect
page that the door serves, `web/bundle.rs` how the app is packed, `alerts.rs` the
alerts of a device that is locked, `routes.rs` the
owner's routes. `machine.rs` lets a machine join that Ocean acts on over SSH, with the
door's routes for it in `machine/routes.rs`; what is done with it afterwards belongs to Device actions. Both use paths under `/v1/devices` and the folder `devices/` in the
state folder: `devices.json`, `devices.lock` and `alert-key.pk8` belong here, `known_hosts/` to device
actions. `keys/<id>` is the key of a joined machine; other files there were made by hand and
are never touched.

- `devices/devices.json` in the state folder is read for every question and
  changed only under `devices.lock`, because all Oceans of one user share it.
  A file that cannot be read whole, or that has a newer `version`, connects
  nobody and is never written over. Entries of another `kind` and unknown fields
  are saved as they were.
- The list has only the SHA-256 of a device's secret. The number that a device
  shows is told to that device alone. Never put it in a log, an event, an error
  or an answer to the owner.
- The code and the waiting request are only in memory. They use `Instant`; the
  dates in the file use the wall clock.
- `Devices::remove` first takes the entry out of the list and then cancels the
  device's token. It holds the lock that `Devices::check` takes, so no request
  can get a token in between.
- `GET /v1/devices/access` shows the name that opening the door makes public, before
  the owner agrees to it. It must not change anything.
- A refusal that the owner reads has a sentence (`ApiError::saying`), which the
  terminal shows as it is.
- The door is a listener of its own on `127.0.0.1:4783`. Only the owner opens it,
  with `POST /v1/devices/access`. A start opens it again only if
  `device-door.json` in the config directory says that it was open. That file is
  not in the state folder: another Ocean of the same user would open the door too.
  It is removed once Tailscale no longer leads to this Ocean's door. Without it,
  turning access off changes nothing, because the port can be another Ocean's.
  With it, turning access off always takes the way in Tailscale away, also if this
  door could not open because another program has the port. That program can be
  another Ocean, which then says `on` until access is turned on there again. It
  can also be one that must not be reachable from the network, so do not leave
  the way there.
- It serves `daemon_routes` behind its own checks, without the layers of the
  owner's port. A route is closed to devices until `RULES` names it, for every
  device, or `SEND`, for one with the `send` right. Before you add one, look for a
  secret in its answer. `/v1/messages` stays closed: the results are for the programs
  that sent the work, and the app reads the session. A route that starts work or says something to an agent
  belongs in `SEND`, because that is as much as a shell on this computer. `GET /v1/agents/{name}` is left out
  because an agent's file can hold keys for its programs.
- A `GET` that is no route of the daemon, and `/`, gets a file of `web.rs` after
  the first check alone. A device opens these before it is connected, so nothing
  private may be in them. A request is looked up among the loaded files and never
  becomes a path on the disk.
- `build.rs` puts the app from the folder `OCEAN_WEB_BUNDLE` inside the program,
  and stops if anything in it is wrong; without the variable there is no app.
  `packaging/build-web-bundle.sh` makes the folder. The door packs `OCEAN_WEB_DIR`
  with the same code. `web_app` in `/health` says whether there is an app.
  `bundle.rs` is compiled into `build.rs` too, so it can use nothing but `flate2`.
- Each of these answers has one content security policy. It lets run what the door
  serves as a file and, by its hash, each script inside `index.html`, and nothing
  that an agent wrote. Do not add an inline script to `connect.html`, an outside
  address to `script-src`, or `'unsafe-inline'` for scripts.
- `connect.js` sends the code only when the person taps, because a link preview
  opens the page too, and it goes on only to a page of the same address.
- A handler sees no cookie, owner key, `Tailscale-*` or `X-Forwarded-*` header of
  a device. It gets the `DeviceCaller` extension, which no request on the owner's
  port has.
- A device answers any waiting call without its turn's secret
  (`DecisionProof::Device`), as the operator decided on 2026-12-23. `by_person`
  holds for it as for every screen. The deny reason of a device without `send` is
  dropped, because the agent reads it.
- What a device sends has the `client_type` `surface-web`, whatever its body says.
  `TurnSubmission` sets it on the parsed request, after the message id is checked
  against the body.
- A turn that a device sent runs with a watch on `Devices::gone` that cancels it.
  Its id is in `DurableSessionTurn.device` and `PendingContinuation.device`, and in
  the saved request of a message. `turn_continuation::admit`, which every turn that
  goes on after a restart passes, looks it up: the turn gets the same watch, or is
  refused if the device is gone. A repeated `message_id` starts nothing, so it does
  not change whose turn it is. Text that a device adds to a running turn, and its room messages, are not
  marked and go on.
- What a device has open ends when the device is removed, when its time is over
  and when the door closes.
- `tailnet.rs` changes port 4783 in Tailscale and no other, and only if nothing
  else has it. Tests use the fake `Tailnet` in `door/tests.rs`. Never run
  `tailscale` in a test.
- `alerts.rs` sends an empty push when a question has waited ten seconds. What waits is
  `running::questions`, the same entries as in `GET /v1/running`, and
  `AgentRuntime::somebody_needed` wakes it, which changes with each `Notification`
  hook. Do not add a second way to find out. It runs only while the door is open, and
  all devices share one pause of a minute. Nothing about the work may go into a push:
  the page that it wakes (`public/sw.js` of the web app) asks for it. `endpoint()` names
  the only addresses that Ocean calls, and is asked again before each call. An endpoint
  is as good as a secret: no answer and no log may have it. A damaged
  `alert-key.pk8` stays, because a new key ends every subscription. Tests put a fake
  `Push` in `Devices`; none may call a real push service.
- `machine/join.sh` and `machine/gate.sh` are the product: people read them before they
  paste. Keep them short, POSIX sh, free of `eval`, and clean under `shellcheck -s sh`. The
  door puts the gate and its own address into the script (`script_for`). In the script only
  the last line runs anything, nothing is written before the y, and every end but a
  connection takes back what was written; it does that with the gate's own `leave`, which
  leaves all other bytes of `authorized_keys` alone.
- A code is for a phone or for a machine (`Attempt::machine`). After the yes a machine is
  `Pending` in memory. `Key` deletes its file when it is dropped, so every way out but
  `kept` leaves no key. `Devices::checked` saves the machine only if nobody has stopped it
  meanwhile. The list keeps the hash of the machine's secret, so that a script that asks
  late still hears how it ended and does not take its line away.
- The routes under `/v1/devices/machine` are open to whoever has the address in
  `X-Forwarded-For` that Tailscale's `whois` calls the owner's or tagged. Never take the
  address from a body. The tests run the real scripts in a real terminal with a temporary
  home; no test may read the real `~/.ssh`, start a real ssh connection or `tailscale`.
- `OceanEvent::DeviceChange` goes out live on `/v1/events`. Do not save it: an
  older Ocean could not read it.

Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon devices::` and
`node --test src/devices/connect.test.mjs`. After a change of the policy or of the
app's `index.html`, open the built app in a real browser: its console must name no
blocked script of Ocean.

## Debug adapter snapshots (OMP IDE04)

`debug_adapter.rs` owns the execution-tier `POST /v1/debug/launch` and
`POST /v1/debug/attach` operations, advertised as `POST /v1/debug/{operation}`
in `GET /` and the [operator guide](../../docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md#http-api-quick-reference).
Both require the existing `X-Ocean-Operator` authority and a daemon bound to
loopback with valid `OCEAN_DAP_PROFILES` at startup. Set that variable to a JSON
array of up to eight profiles. Each profile fixes an operation, absolute adapter
executable and working directory, optional adapter process arguments, and the
adapter's launch or attach arguments in `target`. For example, a locally
installed LLDB adapter can be configured with a profile of this form:

```json
[
  {
    "name": "demo-launch",
    "adapter_id": "lldb",
    "operation": "launch",
    "executable": "/absolute/path/to/lldb-dap",
    "cwd": "/absolute/path/to/demo",
    "target": {"program": "/absolute/path/to/demo/app", "stopOnEntry": true}
  }
]
```

POST `{"profile":"demo-launch"}` to `/v1/debug/launch` with the operator header
to request a DAP stack snapshot at the first stop. Use an explicitly configured
`attach` profile for an adapter-specific target expected to stop on attach.
Choose profiles for targets you control. Adapter installation and configuration
are manual, and the adapter starts with a cleared environment. Request bodies
accept only the profile name. Each call uses one stdio adapter, with one
debug session per daemon, a five-second request deadline, a 30-second session
deadline, and short disconnect and reap handling. A dropped caller or daemon
shutdown cancels the session. After HTTP intake stops, shutdown waits up to
three seconds for adapter teardown to release the session slot. Disconnect asks
the adapter to terminate launched targets or detach from attached targets. On
Unix, cleanup signals the owned process group before reaping the adapter, even
if the leader has already exited. Linux and macOS detect leader exit without
reaping it, including when helpers still hold the output pipes open. Target
cleanup outside that group depends on the adapter.

The response carries the DAP stack body and three separate capped streams
for debuggee stdout, debuggee stderr, and adapter stderr. This API is intended
for direct operator clients. It has no Room, model-tool, or Surface relay
integration. Verify with
`cargo test --locked -p ocean-daemon --bin ocean-daemon debug_adapter::tests:: -- --test-threads=1`.
The Unix HTTP fixtures use Python to exchange fixture messages and simulate an
adapter helper surviving leader exit. They never launch or attach to a debug
target.

## Local Contracts

- `/metrics` samples open-room access states and pending/failed outbox depths
  through `room_metrics_projection` on a blocking worker. Keep transcript reads
  off this path and count failed samples without reporting false zeros.

- `src/model_load.rs` owns authenticated local-only `POST /v1/models/load`:
  requires `X-Ocean-Operator` before provider I/O and rejects malformed listing IDs or running
  model entries with 502 (empty arrays remain valid). Listed `ollama/<id>`
  preloading, not model selection or agent tooling. `mesh/<id>@<peer>` resolves
  only through `ocean_providers::mesh_peers` (404 for unknown/malformed, 400
  without `/v1`, no bearer) and `start()` first probes the peer's `/api/tags`:
  any failed probe, including unreachable, is the Ollama-only 400. Mesh
  admission accepts ids from `/v1/models` or the probe's native tag names
  (aliases discovery routes). Reuses
  `model_pull::safe_error` for bounded redacted diagnostics. A process-wide
  per-Ollama-root `Slot`, keyed by the parsed `/api/generate` URL (including
  default-port and dot-segment normalization), rejects overlapping valid loads with 409 naming the
  in-flight model, before `/api/ps`; the preload task owns the guard through
  success or failure, including an immediate discovery refresh of that source and every configured
  source resolving to the same normalized Ollama root, so local and mesh
  `/v1/models` entries reflect running models without cache expiry. Log the
  preload outcome only after all refresh attempts finish. Refreshes deduplicate
  by discovery cache key and run at most four concurrently. Distinct roots
  remain independent. Discovery's test
  endpoint has a holdable `GenerateStub`; verify with
  `cargo test -p ocean-daemon model_load` and the `router_contract` filter.

- Local model discovery fixtures model both native Ollama/oMLX metadata and
  OpenAI-only relays. Keep the Qwen4 Studio fixtures pinned to the reported
  `oQ4e` quantization and 1M serving context; validate them with the focused
  `local_model_discovery` and model-catalog tests.

- `AgentEvent::NativeUsage` is internal accounting, intentionally filtered from
  SSE; Agent includes the latest CLI snapshot in failed-turn token figures.

- After supervised turn drain, close subprocess plugin admission and await
  direct-child exit receipts through `AgentRuntime::shutdown_plugins`.

- `PUT /v1/rooms/persistent/{key}/prefs` accepts `{"archived":true}` or
  `{"archived":false}` and retains the mute value in archive-only requests.
  The persistent room list includes both archive states by default and accepts
  `?archived=false` or `?archived=true`. Archive toggles only owner-local prefs.
  Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon room_archive`.

- `POST /v1/rooms/persistent/{key}/messages` accepts an `agent` author only for
  a federated room, with the Room operator header, the room's explicit
  `agent_mention_convening` opt-in, and a current locally owned binding. The
  federation mutation rechecks all authority under its serialized store guard
  before allocating the agent-origin outbox row. Local agent claims and all
  `system` claims retain the forgery refusal; human posts remain owner-authored.
  Verify with the daemon filters `operator_agent_enqueue_requires_opt_in` and
  `g3_local_post_enforces_author`.

- A turn that names an agent runs as that agent or not at all.
  `turn_agent::resolve_turn_agent` resolves the name once for every caller, before
  a session, message row, request or event exists. A folder that is missing or
  does not load answers 400 `named_agent_unavailable` with the reason, and a wrong
  name also lists the installed agents. A blank name means no agent.
  `/v1/prompt`, `/v1/requests` and `/v1/agent/voice` run no agent: they take their
  body as `PlainTurn`, which refuses a named one. A new route that starts turns
  resolves the agent or takes `PlainTurn`. Verify with the `turn_agent` test filter.
- For every named folder-agent turn through `/v1/agent/turns`, `resolve_turn_agent`
  reads `instructions.md` anew and `agent_turn` passes `resolved.instructions_layer`
  through `PromptControl::with_agent_instructions`, without prepending it to the
  user prompt. Agent rebuilds its system prompt every turn and appends one copy
  with unchanged rules text and the existing folder-agent sentinel frame. This
  layer stays out of persisted transcripts and applies on the first turn, after
  rollover and after compaction; file edits replace the next turn's layer.
  Non-agent turns pass no layer. Persistent-room convene in `persistent_rooms.rs`
  intentionally keeps `compose_folder_agent_prompt` in the user-prompt path,
  together with admitted package skills and room settings. Keep Agent's
  `strip_folder_agent_block` for legacy transcript display. The shared delivery
  regression is `cargo test --locked -p ocean-agent --lib folder_agent_instructions_are_system_context_not_user_text`.
- Restart continuation (#943, #987): after building `AppState`, startup
  schedules `turn_continuation::take_up` in the background: first the turns with
  a row in `session_messages`, then `continue_after_restart` for the sessions
  whose interrupted turn has none. A turn with a row is never continued by its
  session's owed record; `SessionMessages::open` clears that. Nothing is taken up
  once shutdown began, and what is left stays saved for the next start. Each owed
  session queues on `turn_limiter` and holds the session operation lease from the
  interrupted-marker and owed-record recheck through durable admission.
  Admission uses the marker cwd and the current model, permission and named-agent
  policy. An `exact_model` turn is continued on the model its marker stores, and
  again as an exact-model turn. Admission stamps `TURN_ORIGIN_CONTINUATION` so an
  interrupted continuation is settled without scheduling another. Room work cards
  are excluded, and so are wakes: `SessionMessages::open` plans another wake instead
  (`wakes.rs`). The continuation quotes the original request as fenced context. Its
  client, `ocean-daemon-restart`, is a wake in `ocean_core::clients`, so the chat
  keeps its name, client text and tools, except structural edits and the owner's
  machines: they need the decision token of a turn the person sent.
  When admission refuses, for example because the named agent or the model is
  gone, the interrupted turn ends as failed with the reason, in its session and as
  a `turn_finished` event; any other refusal only clears the matching owed record.
  Only admitted continuations emit session-scoped `ocean.turn_continued`. Verify
  with the daemon binary's `turn_continuation`, `interrupted_turn` and
  `interrupted_exact_model_turn` test filters, and `cargo test --locked -p
  ocean-daemon --test soak_faults a_restart_and_a_report`.
- Startup holds the primary listener before runtime/store initialization or any
  restart sweep. Exclusive file custody inside the resolved session store lasts
  until process exit (including runtime teardown), so distinct config roots or
  bind addresses cannot reconcile live shared work. Contenders fail without
  modifying session records. Agent recovery precedes intake, isolates/logs
  per-session errors, and leaves Room/Observatory sweeps authoritative. Verify
  `cargo test --locked -p ocean-daemon --test startup_bind`: occupied listeners
  and shared-store symlinks reject a competing child without changing live bytes.

- Longhouse convene requires an explicit nonempty `models` list and validates every id against the live ready-model catalog before starting a council. There is no fallback council.

- `/v1/models` includes Grok Build, Cursor and Antigravity CLI models/routes plus additive `native_cli_status` metadata (`signed in`, `not signed in`, `out of credit`, `no answer`, `CLI unavailable`; only the first is ready) and `native_cli_sandbox` (`{"grok": "enabled"}`; a provider absent there runs unrestricted, and AgentsWorld starts `grok/*` factory turns only when it says `enabled`). `native_cli_abilities` says per provider what the installed version can do (`version`, `resume`, `step_limit`, `effort`, `tool_server`, `many_messages`, `asks_first`); a provider is absent until a thread has read its help, which the list never waits for. The isolated HTTP test `model_catalog_reports_grok_out_of_credit` covers an exhausted Grok Build balance. Safe bounded CLI status probes run on the existing blocking catalog worker. Antigravity readiness may run only the bounded `agy login --status` probe, and no provider auth files are imported. For signed-in Antigravity discovery the blocking catalog worker may run only bounded, cached `agy models`. Discovered qualified IDs appear in the picker and in valid-ID errors. Native Cursor/Antigravity turns require skip-all; sandboxed Grok asks one `native_cli` decision per launch; all native turns reject Room contexts. Isolated smoke validation must use a fresh HOME/config/database, neutral cwd and a non-4780 port; never restart the operated daemon.

- `/v1/models` also carries `agent_fallback: true`: this daemon enforces an agent package's `fallback` allowlist (#952). AgentsWorld runs Foreman only through a daemon that reports it, since an older build ignores the key and could run a turn on a model the package forbids. `exact_model: true` beside it says that this daemon honors `AgentTurnRequest::exact_model`; admission refuses such a turn when its `role` is unknown (`unknown_model_role`), its `model_id` is blank (`model_unavailable`), or its provider replaced the model with another (`model_retired`, which names the successor).

- Structural edits are offered on token-bound Surface turns that advertise
  preview support. The shared Surface
  UI displays the runtime-owned preview and requires a click on its permission
  card. Apply asks for a decision in every mode, scoped to the offered preview.
  Verify the gate with `cargo test --locked -p ocean-daemon --bin ocean-daemon structural_edits_require_the_surface_permission_ui`.
- `saved_notes.rs` serves `GET /v1/memory?q=`, which needs no key, and `POST /v1/memory`
  and `POST /v1/memory/{id}/forget`, which need the owner's. A store that cannot be read
  is a 500, never an empty list. A `cwd` that is no folder is refused, because its note
  would count in every project, and one whose disk does not answer with a 503.
  `save_memory` looks at it, never the route itself: an async thread that waits for a dead
  disk is lost. `POST /v1/memory/outcome` needs the owner's key as well:
  it alone lets others have what a job learned, so a job must not be able to send it. It
  answers 409 `session_busy` and changes nothing while the job's chat works, and the same
  outcome again changes nothing. Connected devices get none of the four. Validate with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon saved_notes`.
- `hooks.rs` serves `GET /v1/hooks`: the hooks, the mistakes in their settings and the last runs, all from `AgentRuntime::hooks`. It is readable without the owner's key, so it must never carry a command, an argument or the output of a hook. Validate with `cargo test --locked -p ocean-daemon --test step_hooks`.
- `tool_servers.rs` serves `GET /v1/mcp/servers`, the read-only list of tool servers (MCP) with state, reason, next try and tool names, and the `settings_problems` of their part of `ocean.toml`. The state lives in `ocean_mcp::McpServers` behind `AgentRuntime::tool_servers`; the daemon holds none. It must never carry a command, the value of a variable or header, or more of an address than its host. The other `/v1/mcp` routes (reload, test, login, logout) need the owner's key, checked before `ocean.toml` is read or anything starts. They hold no state either: a sign-in lives in `McpServers`. Validate with `cargo test --locked -p ocean-daemon --bin ocean-daemon tool_servers`.
- A tool with an `explicit_permission_preview` needs a person who saw that
  preview, in every approval mode. `check_explicit` marks the question
  `person_required`, always under a new permission id, and denies it when nobody
  answers within `PERSON_ANSWER_LIMIT`; that denial emits the ordinary
  `PermissionDecision`. `resolve_permission_waiter` answers 409 `needs_person` to
  an Allow without `by_person` and to every AllowSession, and leaves the question
  waiting; a Deny is always taken. Only the card of such a question carries the
  call's `details` in a room. This stops automatic and blind answers, not a
  program that claims to be a person. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon -- always_ask_call needs_a_person passes_an_always_ask`.
- "Always allow" is kept in `always_allowed.rs`, one list for the permission
  policy of each run, with the device that said it. The policy returns a plain
  Allow to the runtime, so the runtime's own list stays empty, and room authority
  is still checked on every call. The device is looked up at each use: removing it
  ends the answer. `check_explicit` never uses the list. Manual mode and the
  launches of a native CLI do not fill it, and the decision event then says a plain
  allow.
- `browser_boxes.rs` serves operator watch and take-over of leased browser computers: `GET /v1/browser/boxes` (read like `GET /v1/sessions`, so it carries the watch link `vnc_view_url` and never the control link `vnc_url`; empty for the local backend) and `POST`/`DELETE /v1/browser/boxes/{session_id}/takeover` (operator mutations: `X-Ocean-Operator`, fail-closed through `room_operator`, unknown session `404 browser_box_not_found`). `POST` alone returns `vnc_url` and is idempotent: a takeover ends `[browser] takeover_ttl_secs` (default 120) after the last `POST` and is dropped lazily on the next tool call or listing, so no timer exists for it. Heartbeats use the refresh form, body `{"refresh": true}`, which only extends a running takeover and answers `409 takeover_lapsed` otherwise; any other non-empty body is `400 invalid_takeover_body`. A takeover stops tool calls that start, or are still waiting for the browser, while it runs; an action already running in the browser finishes. The state lives in the one `BrowserProvider` from `AgentRuntime::browser()`; the daemon holds none. Daemon shutdown reaps plugins first and then calls the bounded `shutdown_browsers`. `/v1/browser/screencast` and `/v1/browser/input` attach to the shared-profile Chrome only while agents use it (`BrowserProvider::is_shared`); with `backend = "remote"` or `local_mode = "per_session"` they answer `no-browser`. Validate with `cargo test --locked -p ocean-daemon --bin ocean-daemon browser_boxes` and the `router_contract` filter.
- Boxes have an `id` and a `kind` (`desktop` or `phone`). The takeover routes take the box `id`: the session id for the desktop box, `phone:<session_id>` for the session's phone (leased by the `phone_*` tools). Each box has its own takeover with the same rules, including the refresh form and `409 takeover_lapsed` (a phone heartbeat must never start a takeover); the desktop one is shared by the `browser_*` and `desktop_*` tools. The listing is still built field by field and must never carry `vnc_url` for either kind; `BrowserBox` has no control link for either.
- The room board endpoint folds the messages of `RoomReader::room_cards` on a blocking worker, outside the lock of the rooms, and never reads the rest of the room. Its `last_seq` is where a client follows `/events`; the board carries its write clocks, so the client goes on folding (`ocean_board::Board::apply`). It uses the same read authority as the transcript and introduces no board write route.
- Legacy `/v1/prompt` and `/v1/requests` capture a fresh internal registration
  UUID and arm a registry-only terminal guard before advisory preparation.
  Caller request IDs can be reused; normal completion, orphan cleanup and async
  handle attachment compare registration identity under the registry write lock.
  A superseded handler cannot finalize, emit terminal events for, or replace the
  handle of a newer registration. Capture the armed guard before spawning and
  disarm after checked result recording (including an ignored superseded result).
  Cancellation retains its terminal precedence; no agent-bus events are invented.
  Existing Room/agent completion adapters retain their separate contracts.
  Both routes are deprecated, and `legacy_prompt_calls_total` in `/health` counts
  their calls. They go once it stays at zero, so add no caller.
- A positive OCEAN_PROMPT_TIMEOUT_SECS bounds the legacy synchronous prompt execution and returns HTTP 408, reporting and persisting the request's completed checkpointed `model_rounds` rather than zero; cancelled persistent Room turns read and persist the same checkpointed delta under their session lease. Unset or invalid values retain the existing unbounded handler behavior.
- Agent turn intake reserves concurrency capacity before moving admission to a daemon-owned task. A disconnected caller can lose the ACK while the admitted turn continues.
- `session_messages.rs` lets that caller send the turn again. With a
  `message_id`, `agent_turn` looks the id up before it needs a turn slot and
  holds a per-id lock through admission, so a repeat gets the first answer. The
  id is also the id of its first turn. The row is written under the session lease
  before `DurableTurnGuard` records the turn, and settled under the same lease
  through `DurableTurnGuard::finish_message` or its abandoned path. The guard shares
  that lease until the end of the turn is saved: a turn that was dropped or panicked
  still has there what it said and did, and no other turn comes in between. Admission
  refuses only before the session file records the turn, and a refusal deletes the
  row, or ends it when the turn was to be resumed. While that is not saved, the
  next daemon could still run the turn, so the answer is `message_lookup_failed`.
  Failed writes stay in memory, are retried after 1 to 60 seconds and count as
  `message_writes_pending` in `/health`.
  A row whose admission unwound is settled as failed when `RunningMessage` is
  dropped. `message_not_saved` promises that nothing ran; an id that cannot be
  looked up answers `message_lookup_failed` instead.
  A turn with a row never runs twice, except that a restart resumes it once. A
  message that waited for a provider gets a new turn, which repeats nothing.
  `after_restart` is the one place that decides this, from the row and the
  session file: before intake for every row a dead daemon left `running`, and
  again under the session lease just before the turn is admitted. It resumes only
  a turn that was certainly cut off or never started. The saved request is the
  right to do so: only a turn that `goes_on` has one (sent with `on_restart:
  "resume"`, or without `on_restart` by a client where a person writes), and resuming
  uses it up in the same update that gives the row its new turn id. It names the
  config folder of its daemon, so a daemon on a copy of `rooms.db` resumes
  nothing. A turn resumed for a program has no caller, so its permission policy is
  `unattended` and denies what would raise a prompt, whatever was always allowed.
  What a person wrote can still ask. A cancel saves `cancel_ms`
  before it signals the turn. A turn that ends cancelled without it while the
  daemon shuts down leaves its row `running` for the next start.
  The final state is saved in one update with the turn's result, which
  `GET /v1/messages/{id}` returns. A result holds at most 32 KiB of text and
  never a provider's error body (`PromptResponse::saved_failure`); the live
  message comes from the request list while that has it. A request held with
  `after` and `wait` listens to one `Notify` and reads again, and never polls.
  The permission hook of the turn notifies, and so does dropping the settled
  `RunningMessage`, which the turn task does last: a caller finds the request list
  final and the session free. Until then `SessionMessages::unfinished` has the
  message, and every read shows it as `running`, whoever woke the caller. The same
  map tells a cancel which turn to stop. A turn without a `message_id` has no row:
  it is cancelled without waiting for the table, and the rows of its session are
  stopped beside it. Resuming a row notifies as well.
  Whatever else changes a `rev` has to do the same.
  `SessionMessages::enqueue` saves work that Ocean itself gives to a session as
  `queued`. No route does that; `helpers.rs` does. `message_dispatcher.rs` is the one task that starts
  it, through `turn_continuation::admit` like a resumed turn: with the lease and the
  slot in hand, unattended, and only on a model that is there. A tool list saved with the
  message travels in `MessageClaim`, never in a request, and is the strict list of every
  turn of it.
  `start_ready` starts what waited for a provider first, then the wakes (`wakes.rs`), then
  new work. `Blocked::seat` is the one way to a session and a slot, so nothing starts twice:
  not while the session has a lease or an owed continuation, and it asks for the session
  before it takes a slot, because a slot that is given back wakes the dispatcher at once.
  Only what waited can have a slot that programs leave to people.
  The dispatcher sleeps on `SessionMessages::news`, on the nearest time in the table
  and, only while a message waits for one, on `AgentRuntime::session_freed` and
  `TurnLimiter::freed`; both have this one listener. Whatever else can make a
  message startable has to wake it, and a pass that changes nothing must not. It
  never sleeps longer than 30 s toward a moment of the clock (the timer stands still
  while the computer sleeps), and looks every 30 s while a message waits for a provider.
  Every stop is saved for the whole tree by the store. Where that is saved,
  `pass_on` hands the running ones to the dispatcher, because the caller may be
  gone. `POST /v1/requests/{id}/cancel` stops the whole session but its jobs. While no turn
  of that id runs, `stop_resting` ends the wait of the message for a provider, changes
  nothing if a cancel has ended that before, and else stops the message with all beneath it. Removing a
  connected device stops only the message that its running turn works on, and the jobs
  that its turns started. Results go after 7 days and
  rows after 90 (`clean_up_daily`). The Surface proxy does not forward these
  routes.
  `docs/SESSION_MESSAGES.md` has the design of the whole system and marks what is built; a test here
  compares its marks with the code. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon session_messages` and
  `cargo test --locked -p ocean-daemon --test soak_faults message_id`.
- `startup.rs` validates the optional login hub URL and bearer key alongside
  mesh peers. Startup diagnostics redact malformed hub settings. The
  supervised launcher loads both hub settings, and `OCEAN_BIND` and
  `OCEAN_ALLOWED_HOSTS` for a hub, from `~/.config/ocean-rs/mesh.env`
  with the shared loader; already-set values win, and the key loads only from
  an owner-only (not group/other-readable) file. Operator setup lives in
  `../../docs/OPERATIONS.md#login-hub`; verify the launcher with
  `python3 -m unittest ops/test_install_ocean_daemon.py -k LauncherEnvFileContract`
  from `platform/ocean-os`.
- `provider_auth.rs` owns operator-only provider login/status/cancel/logout.
  `hub_relay.rs` owns `POST /v1/hub/model-stream` (the login hub, #970): it
  relays one `HubStreamRequest`. The caller names a provider and a model;
  `ocean_providers::lent_selection` looks them up in the hub's own table, and
  `ocean_agent::lend` sends the request with the hub's own logins. The caller's
  `base_url` and `api` are never read. Another machine needs a key from
  `ocean_providers::HubKeys` (`ocean hub key`), which opens this route alone; the
  operator key counts only for a request made on this computer. Answers are ndjson
  events; 401 `hub_key_required` with a message that says how to make a key, before the
  body is read; 422 for a model that is not lent and 409 without a login, both as a
  `HubRefusal` with a `message`, so that the borrower's turn can move on. A
  provider's refusal is a 502 `HubRefusal` (`ocean-protocol`), which says what it
  means and whether waiting helps; a hub
  that shuts down answers 503 `hub_shutting_down`. A reply that the provider or
  the shutdown cuts off is cut off for the client too, so the round retry sees
  what it would see without a hub. A client disconnect cancels the upstream call; no request context or credential
  is logged. The route takes bodies up to 10 MiB (`MAX_BODY_BYTES`), since a chat
  that fills a 1,000,000-token window is larger than Axum's 2 MiB default. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon hub_relay` and
  `cargo test --locked -p ocean-daemon --test login_hub`.
  Serialize start, cancel, and logout under an independent per-provider
  operation lease through cancel/bind/register or removal. Retain each attempt's
  OAuth publication fence even when an HTTP future drops; revoke and settle it
  before replacement/logout. Logout retains its operation lease in an owned task through local credential removal and bounded remote revocation even if the HTTP waiter drops. The response exposes `remote_revocation` and a fixed message so local sign-out never implies confirmed remote revocation.
  Status runs custody/native reads off Tokio workers and projects the shared
  runtime resolver's token-free origin separately from stored OAuth facts.
  Login rows expose ready, resting, or rejected status from the provider health
  file. A rejected credential has no reset time and stays rejected until it
  answers or is replaced.
  Login failure logs and responses contain only fixed classifications/provider
  identifiers; never log callback descriptions or arbitrary error chains.

- An implicit project (`ocean_agent::git_project`) is listed after the registered ones and never starts Git: `git_dirty` stays null and `worktrees` empty. It has no extension scope, `PATCH` refuses it with 409, and a turn that names it is scoped by its folder alone. So is a turn with an id that no registered project has: the id of an implicit project changes with its `origin`, and clients keep the old one.
- A route that names a folder of a person, a chat or a project reads there only inside `ocean_spawn::folder::read_in`, or `read_about` when it depends on more than the folder, and starts a program there only with `start_in`: an async thread that waits for a disk that does not answer is lost, there are only as many as processors, and a blocking one would hold up the end of the daemon. It answers 503 with `the disk with this folder does not answer` (`filesystem::no_answer`) or `folder_does_not_answer`; a list leaves out what it could not hear, and the advisory routes for skills go on with the user's own and name the problem. `tests/dead_disk.rs` asks them all beside a mount whose program is stopped: add a new route there. It needs `bindfs`, which `daemon` in CI installs, and says loudly when it did not run.
- Project listing owns every running and queued git-enrichment task until response completion; dropping the request aborts the batch. Preserve page order and a maximum of four concurrent enrichments. Status, worktree and common-directory git calls each have a 1.5-second deadline and kill their direct child on cancellation; stdout caps are 256 KiB for status/worktrees and 64 KiB for common directories, with stderr discarded. Failed status lookups retain null dirty state; failed worktree discovery retains an empty worktree list. A folder whose disk does not answer (`folders_now`) gets no git call at all: starting one there never comes back, and takes a thread of the daemon with it. Verify `project_registry::enrichment_tests::` and `projects_list` filters in the daemon test binary.
- Startup resolves `OCEAN_BIND`, one address or several with commas, once to parsed socket addresses before runtime/database/service construction: trim surrounding whitespace, default unset/empty values to `127.0.0.1:4780`, and reject malformed nonempty input. `main` consumes them without re-reading or re-parsing the environment. `listeners.rs` takes them before any store opens and serves them, with `[::1]` beside `127.0.0.1`. Only the first has to be there; a later one that this computer does not have yet is looked for every five seconds. Verify `cargo test --locked -p ocean-daemon --bin ocean-daemon listeners` and `cargo test --locked -p ocean-daemon --bin ocean-daemon startup::tests:: -- --test-threads=1`.
- Daemon health is `GET /health`, not `/v1/health`. Its `clients` is
  `ocean_core::clients::VERSION`, the level of client names this daemon knows.
- `startup::load_settings` reads `ocean.toml` once at the start, and later code
  takes the values from `runtime.settings()`. Only project grants and approvals,
  the `[[mcp.server]]` entries and the hooks are read again, for each turn. `/health`
  lists what is not in effect as `settings_problems`: that of the start, but for the
  tool servers and the hooks that of the last turn. Verify with
  `cargo test --locked -p ocean-daemon --test settings_problems`.
- `main` first calls `ocean_runtime::tools::delete_guard::run_if_guard()`: the
  delete guard's programs are this executable under the names `rm`, `unlink`,
  `mv`, `find` and `rsync`. Nothing may run before that call, and a process
  started under one of those names or from a guard folder, also through a link,
  must never become a daemon.
  `startup::install_delete_guard` installs the guard before the runtime is
  built; `/health` reports `delete_guard` without paths.
  Verify with `cargo test --locked -p ocean-daemon --test delete_guard`, on
  macOS with both `/bin/bash` and Homebrew bash. Every test there that runs a
  command uses a new temporary `HOME` and first checks that it is not the
  account's home. Never name `/`, a parent of the home folder, the real home or
  a mounted disk in a command; test those through `rules::decide`.
- `jobs.rs` keeps the commands that outlive their calls: `ocean_runtime::jobs` runs
  them, `ocean-store/src/jobs.rs` has their rows, and
  [`SESSION_MESSAGES.md`](../../docs/SESSION_MESSAGES.md#jobs) says what people are
  promised. It also has `GET /v1/jobs`, `/v1/jobs/{n}/output` and `/v1/jobs/{n}/stop`,
  which are closed to devices and which the Surface proxy does not forward. Rules:
  - `Whose` says who gets the result: the waiting call, the chat or nobody. It changes
    only under its lock, where the watching thread also looks at it, so an end is seen
    to exactly once.
  - A row in `jobs` exists before the command starts. Without one the command runs
    without a job; it is never refused because a disk is full.
  - A result of a call goes away only after `JobHost::saved` has seen it in the session
    file. An owed one is `carried` there, also one that the tool `jobs` returned, and
    `seen` once an answer of a model is saved after it. `Jobs::adopt` settles what a killed
    daemon left, before intake, and asks the session file whether a call has its result.
  - Dropping the call kills the command, except while the daemon shuts down.
  - Never hold the lock of the store while a thread waits or sleeps: every message and
    every command needs it.
  - Which clients have jobs is the field `jobs` in `ocean_core::clients`. Another client
    of a person hears of the jobs of its chat and starts none (`JobHost::runs_commands`).
    A turn from a connected device gets the tools of `surface-web`, unchanged: they are
    the first part of what a provider caches. `end_with_devices` kills its jobs when the
    device is gone.
  - `jobs/waits.rs` has the jobs without a command, for `wait_for` and for a command that
    only sleeps. Their rows, limits, notes, wakes and stops are those of jobs: build no
    second one. `Job::wait` holds what the next daemon needs, `Running::wait` ends one.
    A chat that no wake would follow must never end its turn for a wait (`is_woken_later`),
    so its call holds. Look first and ask for the time then, or what happened while no
    daemon ran is lost. `jobs/waits/looks.rs` has what looks and how often: at a disk on a
    thread that a dead one may keep, at an address like `web_fetch`, and at GitHub.
    `lists_waits` keeps an agent from waiting for what its own tools could not ask for, by
    both of its limits, `tools` and `capabilities`. No chat has `web_fetch`, so waiting for
    an address asks a person (`WaitForTool::permission_for`).
  - `github/checks.rs` has the checks of a commit. `Checks` is one for all chats, because
    nothing may ask about one commit twice in 30 seconds; it never gives an answer from
    before the call, because somebody may just have started the checks again. Only `gh` is
    asked, without `[github] use_gh`, so the tool needs permission. Test with the stand-in
    `Gh`, never with GitHub: `--bin ocean-daemon github::checks`.
  - `main` handles every role of this program before the async runtime starts.
  Verify with `--bin ocean-daemon jobs::` and `--test jobs`, which kills real daemons.
- `helpers.rs` has the tools `session_send`, `session_list` and `session_cancel` and what
  sessions read of each other. `ocean-store/src/helpers.rs` has the rules of the rows, and
  [`SESSION_MESSAGES.md`](../../docs/SESSION_MESSAGES.md#helpers) those for people.
  - `SendingTurn` is what the daemon knows about the turn. No argument of a tool may say
    who sends.
    Its `model` is the qualified route: the bare name of the global model can belong to
    another provider and login.
  - `TurnMessage` holds the row of the running turn. A turn without one gets it in the
    transaction that saves its first task, and `take` at its end waits for a send in
    progress, so no task is saved that a stop does not find.
  - `session_send` is one of the tools that a model has from the start, and its description
    names the installed agents. Every request of a chat pays for it, so keep it short.
  - `receiver` chooses the model: of the agent, of the role `helper`, of the sender.
  - `tools_for` is the only place that makes the list of a helper. `MessageClaim::helper`
    makes `agent_turn_admission` call `PromptControl::reading_only` for its first turn, a
    resume and a wake alike. A saved list names the shell `READING_SHELL`, which an Ocean
    without that rule does not know, so it gives none.
  - `may_leave` keeps the work of a chat that stays on its owner's computers there, and
    `SessionMessages::enqueue` saves the mark with the task, so that every turn of the
    helper has it. `silent` hides what a helper with the mark says from a chat that has
    lost it. The mark of a helper never follows from its own model.
  - The turns of a helper have the origin of a continuation, because an older Ocean goes on
    with any other interrupted turn by itself, with all tools of the agent.
  - A note shares `NEWS_BYTES` by `fair_limit`, and `shortened` says how much is missing. It
    says which task a result is about, because the chat may no longer have sent it in its
    history.
  - Everything that another session wrote goes through `block`.
  - A note (`session_send` with `note`) starts nothing. `TurnJobs::news` (`jobs/notes.rs`) hands the
    unread ones to the turn, between two tool calls and when its next turn begins, as `kind="note"`
    blocks, and marks them read; `clean_up_daily` deletes those unread for `NOTE_DAYS`.
    A note to a session that is neither a helper nor the sender asks a person first: `SendTool::explicit_permission_preview` (`helpers/notes.rs::note_preview`) gives the runtime a preview, so `check_explicit` applies (one use, person only, asked in skip-all mode, denied where nobody can answer). A relationship that cannot be read asks. An id that no session on this daemon has (`AgentRuntime::session_detail_optional`) is refused with no question and no row; one whose session cannot be read asks, and is refused after an allow.
  Verify with `--bin ocean-daemon helpers::` and `--test helpers`, which kills real daemons.
- `questions.rs` lets a task ask whoever gave it: `session_ask`, the answer by
  `session_send` with `reply_to` or `POST /v1/messages/{id}/answer`, and what both sides
  read. `ocean-store/src/questions.rs` has the rules of the rows, and
  [`SESSION_MESSAGES.md`](../../docs/SESSION_MESSAGES.md#questions) those for people.
  - `may_ask` says which turns have the tool: one with a message that no person sent, whose
    agent lists it. `tools_for` leaves it to a helper whose sender lacks it.
  - The answer is the result of the question, so tries, wakes and restarts are those of
    `wakes.rs`. Add no second way to reach a session.
  - Asking saves the settings of a program's message, which has none before, so that the
    wake with the answer can go on with it (`begin_task`): all of `SendingTurn::request`
    but its text and pictures, on the model that the turn ran on.
  Verify with `--bin ocean-daemon questions::`.
- `wakes.rs` starts a turn in an idle chat when a job or a helper of it has ended.
  `ocean-store/src/wakes.rs` plans the wakes, and
  [`SESSION_MESSAGES.md`](../../docs/SESSION_MESSAGES.md#wakes) has the rules for people.
  - What a chat is owed, and when, is in its rows (`reply_*`). A try is counted before it
    begins and plans the next one, so nothing has to be written when it fails.
  - `may_wake` is the only place that decides against a wake. Then `let_rest` leaves the
    results to the next turn. A refused admission leaves the planned tries alone. The
    table names no chat whose turn runs or waits for a provider, so that no try is lost.
    But what a person typed into the session of a helper holds no task up while it waits:
    the wake of the task takes its place.
  - A wake of a person's chat waits for a provider like the person's turns, on a row that
    is marked `woken`. The turn that goes on is the same wake: it is neither counted nor
    announced again (`TurnProvenance::goes_on`). One of a helper never waits.
  - Only a saved stop counts as the person's (`stopped_chats`): the session file says
    `cancelled` for a shutdown as well.
  - If a message of its session waits, a wake goes on with that (`Start::Woken`). Else it
    is one because Ocean started it (`held_lease`) under the name `ocean-wake`. A refused admission puts it back (`Outcome::PutBack`). Its origin is `TURN_ORIGIN_WAKE`, and `RequestStatus.wake` is set.
    Its message starts with `ocean_core::wake::MARKER`, and every screen and every rule
    about what a person typed tells it by that.
  - A session with a waiting message that has settings of its own wakes by `begin_task`, on
    those, as the client that they name, and unattended. What stands in its way ends the
    task. A wake of the chat itself leaves such a message alone.
  - The session file counts the wakes in a row (`DurableSessionTurn::wakes`), at admission.
    Never count them by the text of messages: a `Stop` hook writes some too.
  - A web client names its model with every turn and never pins the session, so admission
    keeps one that the session would not choose by itself (`DurableSessionTurn::model`)
    for the wake. `Session::set_model` clears it: a later pin wins.
  - It has no decision token, like a continuation: its questions wait for the person,
    and `check_explicit` denies.
  Verify with `--bin ocean-daemon wakes::`.
- `walls.rs` makes the recording wall of the factory's commands when `[walls]` asks for
  it, and counts what it saw from the one `log stream` of this daemon into
  `walls/<config folder>/record.json` in the state folder. The guard's folder and what
  its programs write stay open (`delete_guard::needs`). It stops only after the drain,
  because turns still run commands then. Time counts as recorded once the stream has
  lived for a while, and never while it fails. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon walls::` and `--test jobs a_wall`;
  the macOS half of that one needs a machine of GitHub.
- `undo.rs` opens the undo store in `undo` below the state folder, ends the calls
  that a stopped daemon left open, cleans the store once a day and gives the last
  calls time to be written at shutdown. Without a store, turns run unrecorded.
  It also owns `GET /v1/sessions/{id}/changes` and `POST /v1/sessions/{id}/undo`
  (`{turns, digest?}`). An undo needs the session's lease, which a turn gives
  back a moment after its client sees it end. So it waits `TURN_END` for it before
  a chat that works gets 409. It goes on when the client hangs up. A folder whose disk
  does not answer gets 503. A 500 never carries the cause. Verify with
  `cargo test --locked -p ocean-daemon --test undo_recording` and `--bin ocean-daemon undo`.
- `copies.rs` copies Ocean's data every 15 minutes and for `--copy-now`, through
  `ocean_store::snapshot`. `claim_data` runs before anything is written, the
  daemon's own log too: it takes the lock on the data and refuses a newer database
  and an unfinished restore. `problems` in `/health` has short codes, never a path
  or a name, and only reads flags: a copy can take minutes, and the watchdog ends
  a daemon whose `/health` waits. Verify with
  `cargo test --locked -p ocean-daemon --test copies`, which restores a real
  daemon's data in the middle of a turn, and `--bin ocean-daemon copies`.
- `storage.rs` looks at the disk 20 seconds after the start and then every hour, in
  `spawn_blocking` with a break after each folder, and keeps the last result for
  `GET /v1/status` (`status.rs`). When everything that `ocean_store::storage` calls
  `limited` needs more than `[storage] limit_gb`, it shortens the age for all of it,
  step by step. It deletes only through the clean-up of each part (`Jobs::clean_up_read`,
  `UndoStore::shorten`, `snapshot::remove_before`, ...), which knows what may never
  go; a new part needs such a function. The undo record is packed once at the end of a
  look, because Git frees nothing that an earlier pack has just written. The build of
  the updater goes first, under the updater's own lock and only with Cargo's
  `CACHEDIR.TAG`. A full disk has no room for the lock, and then no update can take it
  either, so the first files go without it, and it is taken as soon as there is room. A build that stays, because an update holds the
  lock or for an error, counts as free, so that nothing else goes for it. Without a usable `[storage]` nothing is deleted. `status::problems` is the one list of codes, for `/health` too.
  Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon storage` and
  `--test status`.
- `usage.rs` saves a row for each request to a model in `usage.db`, through
  `ocean_store::UsageDatabase`. One thread writes every 250 ms, and prices the rows.
  Senders never wait: a full queue or a failed save loses rows and counts them in
  `usage_rows_lost` of `/health`, and `problems` has `usage-not-saved` until a save
  works. The file never stops the start of the daemon. Every caller of
  `stream_simple` sets `StreamOptions::meter`, so a new one names its
  `ocean_core::usage::Purpose`. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon usage` and
  `--test usage_rows`.
- `usage/routes.rs` serves `GET /v1/usage` and `GET /v1/limits`; raise `usage::LEVEL`
  (`usage_rows` in `/health`) when a client has to know that they answer more. The
  door keeps both closed to connected devices. `usage/programs.rs` asks `agy` and
  `grok` what is left of their plans: only when a client asks for the limits, at most
  every five minutes, for 15 seconds at most, and without passing on what they print.
  A test uses a stand-in, never the real program.
- `people.rs` decides whether a person waits for a turn: the client's row says
  `person`, and the request is `Proven` by a connected device or the owner's key.
  Never decide it by the name alone, or by a `decision_token`, which every program
  sends. `turn_limiter.rs` gives such a turn one of the slots that programs leave,
  the `TurnPermit` remembers for whom it is, and `agent_turn_admission` passes that
  on with `PromptControl::with_person`. A new route that takes a slot uses
  `try_acquire_owned`, a program's, unless it has that proof. Verify with
  `cargo test --locked -p ocean-daemon --test people_first` and
  `--bin ocean-daemon turn_limiter`.
- `room_connection.rs` owns operator-only `GET/PUT /v1/rooms/connection`.
  First setup accepts one bounded, canonical service origin through the existing
  federation URL validator; strict object bodies reject duplicate/unknown fields.
  The store atomically refuses existing federation history, credentials or pending
  invitations, and never replaces a saved origin. A configured client, invalid
  startup configuration or existing owner token also refuses initialization.
  Saving requires an explicit daemon restart and does not claim connectivity.
  Startup preserves legacy environment configuration; a saved origin pins the
  destination and a conflicting environment origin fails closed. No membership,
  token, live-task, provider or Bedrock-schema mutation belongs to this route.
  An unconfigured invite redemption refuses before creating pending authority;
  configured-but-offline redemption keeps its existing durable retry behavior.
  Verify `cargo test --locked -p ocean-daemon room_connection -- --test-threads=1`
  and the store connection/migration fixtures, with isolated auth/config paths.
- `windows_skill_file.rs` supplies Windows Room-package no-follow opens.
  Accept only absolute local-drive paths; retain directory handles and open each
  component relative to its parent, refusing every reparse point and alternate
  stream. Do not weaken this to final-component checks or resolve-then-reopen.
  Native fixtures live in `tests/windows_file_security.rs` and include the actual
  sources, including operator-key load and header authority; run `cargo test --locked --release -p ocean-daemon --test windows_file_security`
  on Windows. Room package capture also enumerates UTF-16 names through retained
  directory handles with a bounded aligned buffer, strict name decoding and an
  explicit entry limit. Enumerated children use exact names without case folding;
  package maps retain their common digest and byte/depth/entry ceilings. No path
  is reopened after enumeration to acquire directory authority. Attachments and
  scoped resource files remain separate unsupported Windows paths.
- `identity.rs` owns credential-free `GET /v1/identity`: resolve strict top-level
  `member.toml` in the daemon config directory at request time, then validated
  `OCEAN_MEMBER_ID`, otherwise explicit null identity. Malformed/duplicate/
  unknown/nested file fields fall back without rewriting the file; never infer
  identity from the process user. The projection is local configuration, not
  caller authentication or permission to bypass Room/operator authority.
  `cargo test -p ocean-daemon identity::` covers the resolver and directly
  checks the member ID character set and display-name character limit and controls.
- `host.rs` owns credential-free `GET /v1/host`: one sample of the daemon's own machine for the TUI FLOW rail, `{ok, available, hostname, cores, load1, load5, load15, mem_total_kb, mem_available_kb, swap_total_kb, swap_free_kb}`, read from `/proc/loadavg`, `/proc/meminfo` and `/proc/sys/kernel/hostname` at request time. Without `/proc` it answers `available: false` with every number `null` and never estimates. It holds no state and reports nothing about a session or process. Narrow test: `cargo test -p ocean-daemon host::tests`.
- `provider_wait.rs` lets a person's chat wait when no provider can serve it, also a turn
  with which Ocean woke it, and owns
  `POST /v1/requests/{id}/start`. The turn ends for good. `begin` turns its message
  into a `waiting` row before clients hear of the end, and gives a turn without a row
  one. `look` tells the dispatcher what may go on: at its time, early when a route no
  longer rests, when the clock was set back, or when its device is gone. `look` also
  tells clients every change (`ocean.turn_waiting`) from what they were `told` last, so
  nothing else has to. Change a waiting row only with its admission lock
  (`claim_provider_wait`), because the turn that begins has read it before. The next
  turn has a new id and goes through `agent_turn_admission` like any other, but
  `PromptControl::going_on_after` makes it ask the unanswered round without a new
  message. That holds only while the turn that stopped is the last one of the
  session: `claim_wait` checks it under the lease, and every admitted turn and every
  undo ends the wait (`replace_wait`). The end of a wait is no stop: what the message has
  sent goes on, and the message is open until that has ended. A row can wait for both, and
  then it waits for the provider first. `Wait` in the saved request bounds the repeats and
  keeps the deadline that the message came with;
  a row that is started without it would be asked without end. Which clients wait is
  `Client::waits` in `ocean-core`: set it only for one that shows the wait and can
  stop it. Verify with `cargo test --locked -p ocean-daemon provider_wait` and
  `--bin ocean-daemon session_messages`.
- `running.rs` owns `GET /v1/running` and `POST /v1/running/seen`: one entry per
  request that did not end and per chat that waits for a provider, joined with the session index, and what needs a
  person (`question`, `failed`, `stuck`, `plan_empty`). Both say which turns are wakes, also while they wait; a
  helper never needs a person. `waits` is what chats wait for with `wait_for`, from the rows of jobs. It keeps no clock and no
  table of its own: `AgentRuntime::turn_signs` says when a turn was last heard and
  whether that counts as silent, and `session_overview` which last turns ended
  badly. A chat counts as failed for seven days, if it is a person's
  (`classify_session`) and no turn runs or waits in it. Only the ids that a person has seen
  are saved, in `needs-you-seen.json` in the config directory; each save drops
  those of entries that are over. An id holds the kind, the chat, the turn and
  which question, silence or ending it is, so a new one appears again. Connected
  devices may read the list. So `text` names the tool of a question and nothing
  else of the call, and an entry has no field that another of their routes would
  refuse. `questions` is the part of the list that alerts a locked device. The Observatory snapshot takes its `attention` from the same list, as
  ids and fixed codes; a title must never get there. Verify with
  `cargo test --locked -p ocean-daemon running` and
  `cargo test --locked -p ocean-daemon --bin ocean-daemon the_snapshot_never_carries`.
- `chat_titles.rs` announces each new title of a chat as the event
  `ocean.session_title_changed`, whether a person, the `title` of a turn or a small
  model gave it. Which title wins is `ocean-agent`'s rule. The event goes to the
  two client buses only: the Observatory adapter drops it, and no log line may
  repeat a title. Verify with `cargo test --locked -p ocean-daemon --test chat_titles`.
- `host_sessions.rs` owns read-only `GET /v1/host-sessions`: the Claude Code,
  Codex and Pi sessions under the user's home folder, last changed first, at
  most 500 counted after filtering. Files are ordered by their own time, not by
  Codex's dated folders, because a continued session stays in its old folder.
  The folder is the last `relocatedCwd` in the file, else its first `cwd`, and
  never comes from a folder name: Claude Code moves a session's file along with
  the session and opens it again only from the new folder or another worktree of
  the same repository. The title is the user's last name for the session, else
  the program's, else the first typed words. Names and moves are appended as a
  session goes on, so both ends of a file are searched for them. A session with
  files in two folders is listed once, from the file that changed last. A file
  is read again only when its size or time changed. AgentsWorld's folders,
  helper sessions and `claude -p` runs are skipped, and so is a session whose id
  would need quoting in a shell. Codex compresses sessions after about a week
  (`.jsonl.zst`); those are not listed. Titles are private: keep them out of
  logs, errors and the Observatory, and do not derive `Debug` on a type that
  holds one. Only a request made on this computer gets an answer; others get 403
  `not_this_computer`. `host_guard::asked_on_this_computer` decides that, for
  the extension changes too, and names the front that it cannot tell apart.
  `cargo test --locked -p ocean-daemon host_sessions` runs the unit tests and
  the real daemon.
- `GET /v1/models` adds lowercase `tier` to every `routes[]` and
  `picker[].models[]` entry, including account and discovery rows.
  `model_picker::route_entry` projects the provider's `ModelRoute::tier()`
  (`featured`, `standard`, `legacy`, `internal`) after selection. Tiers never
  filter the full catalog or change picker overrides, readiness, `current`
  or legacy `models`. Older clients can ignore the field. Verify with
  `cargo test -p ocean-daemon model_catalog` and `cargo test -p ocean-daemon model_picker`.
- `model_picker.rs` builds the additive `/v1/models` `picker`: the one model
  menu every client renders (TUI, Surface, AgentsWorld). Only ready routes,
  minus local routes whose endpoint answered without them
  (`ocean_providers::local_route_listed`); within a cloud provider an older
  version of a model line is hidden when a newer one is offered; one entry per
  id and per (provider, label) pair. Identical names across providers remain
  selectable under separate headings, including Kimi and Moonshot. Use
  `model_display_label` for ChatGPT and Antigravity discovery, preserving
  effort selection. Groups use `[{group, models}]`, Local first.
  `model_picker` unit tests directly cover local classification, known group
  order and display names, and the unknown-provider fallback. The
  current default is always kept. `OCEAN_PICKER_SHOW` (route ids) keeps older
  versions and `OCEAN_PICKER_HIDE` (route ids or `provider/*`) hides routes;
  hidden routes stay selectable by id. Antigravity's per-effort `agy` ids
  (`gemini-4-neon-high`) collapse to one route whose `effort_levels` name the
  listed efforts; the native CLI encoder swaps the suffix for the turn's
  thinking level. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon -- model_picker antigravity model_catalog_`.
- `/v1/models` preserves current/id/provider/label/readiness/provenance, exposes
  each credentialed provider's token-free login labels and readiness in
  `provider_accounts`, and additively exposes provider-owned `effort_levels` (an empty list is
  authoritative: that route sends no effort parameter). The hosted rows of `routes` and `picker`
  carry `facts` from the table in `ocean-providers`: context window, reply length, picture and
  cache support, and the API's list price (`null` when none is known). Local rows keep `local`,
  which says what their server serves and the price that a gateway lists; the route fixture verifies
  canonical metadata and ordering without performing inference. Legacy `models`
  stays intact. The discovered-model round-trip fixture checks the exact
  top-level field names. Additive `routes` and `current.route` carry provider-qualified
  selections. Session creation/config accept both legacy ids and qualified
  catalog routes, persist the wire model/provider pair, and reconstruct the
  qualified route for resumed turns through `SessionModelConfig::model_spec`.
- `GET /v1/models` awaits borrowed Claude CLI file renewal before computing
  model, route, and provider account readiness using the same provider environment. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon tests::model_catalog_renews_expired_borrowed_claude_login -- --exact`.
- `model_catalog.rs` projects the provider health table after merging discovery and
  account catalogs, before building the picker.
- For #1105, `local_model_discovery::catalog_twins` matches advertised Ollama
  and mesh routes on a normalized serving root and digest, falling back to
  canonical Ollama names when either digest is missing. Keep different
  configured contexts and quantizations separate. `model_catalog` prefers
  direct routes, merges serving state across all three projections, and keeps
  the mesh route as an alias. Legacy bare IDs must still round-trip. Keep
  discovery and `discovered_route_ids` unfiltered for saved mesh selections.
  Verify with `cargo test -p ocean-daemon model_catalog` and
  `cargo test -p ocean-daemon local_model_discovery`.
- `model_pull.rs` resolves configured Ollama and named mesh sources, probing
  each native `/api/tags` before returning the endpoint and its discovery
  source. It owns the `POST /v1/models/pull` and status
  `GET /v1/models/pull/{id}` routes beside model selection. One job runs per
  server, and the others wait in line for it (`waits_behind`). A download without a new
  byte for a minute is asked for again, because Ollama's progress lines go on without
  one. `DELETE` on the status path cancels. Final states are retained in memory for one
  hour. The state names stay those that older terminals can read.
  `GET /v1/models?pull_peers=true` returns verified Ollama peer names in
  configuration order, including peers with empty inventories. Pull status
  includes the effective `context_tokens` once a copy is underway. Optional
  `context` (`max` or tokens) makes a `<base>:long-context` copy through
  `/api/create` for tool-capable models below the target, reusing a name only
  for the same Modelfile `FROM` weights and otherwise numbering `-2`, `-3`. The
  copy tests live in `tests/model_pull/copy.rs`. The whole job ends by
  calling `LocalModelDiscovery::refresh_now`, which bypasses listing freshness
  with the background fetch budget and normal cache ordering. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon model_pull` and
  `cargo test --locked -p ocean-daemon --bin ocean-daemon local_model_discovery::refresh_tests`.
- `local_model_discovery.rs` adds the models a configured local or
  OpenAI-compatible endpoint serves (`ocean_providers::local_model_sources`)
  to `/v1/models` as `<provider>/<wire id>` routes, plus legacy entries only
  for bare ids that resolve back to that endpoint. Ollama backends are
  narrowed to models whose `/api/show` capabilities include `tools`; a
  backend with no capability endpoint lists what it serves. A successful or
  cached capability lookup makes another model’s 404 conclusive for the
  current refresh, but only Ollama's 404 naming that model as not found
  (`model '<id>' not found` with the exact id asked about, either quote, in
  its `error` or `error.message`). Any other 404 (a gateway whose backend for
  that model has no `/api/show`, or a proxy's own not-found) means no
  capability information: once the endpoint is decided, the model is listed
  unverified (neither routed nor refused), lends and borrows no tools verdict
  through its weights on verified and unverified refreshes alike, and its own
  tag is not promoted beside a routed model. An unverified refresh with that
  answer moves a model the older listing routed or refused to unverified too.
  The listing still verifies, for mesh and non-mesh sources alike. Ids are
  matched exactly: an unverified model is often not an Ollama one, so
  `foo:latest` is not taken to be `foo`. Other statuses, such as 401 or 403,
  still leave the refresh unverified. A 404 body cut off mid-read is a failed
  lookup; one longer than about 4 KiB is not Ollama's short answer and reads
  as no capability information. Recheck both kinds on the next
  refresh; a later answer that the model lacks tools refuses it. Native
  `/api/tags` digests travel with the cached discovery snapshot so the picker
  can group Ollama aliases while selection still recognizes every served tag.
  `/api/show` supplies the backend's served quantization for picker labels;
  digest changes invalidate cached show metadata, and a still-matching digest
  can carry one alias's reported quantization to its sibling tags. Preserve
  show-reported quantization and context for every model with metadata, even
  when only a tool-capable sibling makes those shared weights picker-visible.
  `/v1/models` attaches the same `local` metadata to `models`, `routes`, and
  grouped `picker` entries for Ollama, llama.cpp, mesh, and OpenAI-compatible
  routes. `local.endpoint` is the mesh peer name or `local` for non-mesh routes;
  hosted entries omit `local`. Verify with the `model_catalog::tests` filter. The existing discovery budget
  covers serving-state probes, including a fresh `/api/ps` per Ollama refresh.
  Unknown load state is null. Tool capability and reachability still determine
  readiness. Use `cargo test --locked -p ocean-daemon --bin ocean-daemon local_model_discovery::tests`
  for the serving-state fixtures.
  Discovery is cached, time-bounded and advisory: a dead endpoint adds nothing and never
  fails the listing. A mesh peer (`OCEAN_MESH_PEERS`) is the exception to
  expiry: its last good listing is kept while it is unreachable and its
  routes report `ready: false`, so the picker shows the peer's models as
  unavailable instead of dropping them; a peer never reached lists nothing.
  Unreachable means the listing has not answered for 60 s (`OFFLINE_AFTER`):
  a busy peer whose capability lookups run past the refresh budget, or whose
  listing misses a refresh while it loads a model, keeps its last good
  listing and stays ready. The last good listing is served only for models the
  endpoint still lists: after a refresh whose lookups do not all complete,
  a model missing from that `/v1/models` answer stops routing, and routes
  again once it is listed again. On a mesh peer, a model the latest unverified
  answer proved calls tools, by its own lookup, routes too, so one failing
  lookup cannot hide the rest from a daemon started since or a model added
  since (local endpoints keep serving nothing until a verified listing).
  An answer that proved nothing serves nothing, and a model the verified
  listing found without tools stays refused until its weights change. While
  no lookup on an endpoint has answered, four models are asked at once, and
  each that fails lets one more be asked, eight in all; once one answers, every model still unknown is asked, eight at
  a time in a sliding window, each answer kept as it lands. A lookup that fails
  fast is asked once more after the rest, once anything has answered; one that
  timed out is not. Only every asked model's latest lookup saying there is no
  capability endpoint lists the endpoint unfiltered (four, for a gateway
  without `/api/show`): that listing routes models whose tools are unknown, so
  a failure beside a not-found answer is no proof, and the endpoint is asked
  again on the next refresh. A rate limit (429) or
  timeout (408) on `/api/show` is a failed lookup, not a missing endpoint. A listed
  model neither routed nor found without tools (its lookup did not complete,
  or only the weights it shares are known) is `unverified` on
  `DiscoveredLocalModels`: not routed, yet neither a selection, a bare id nor
  the picker refuses it. A mesh peer with a listing is refreshed in the
  background (one refresh per peer at a time, 10 s per request, 20 s per
  refresh) and its listing is served at once, so the picker never waits on
  a peer reached through a relay; a peer that misses the inline budget on
  its first ask is retried the same way. A running daemon re-lists its mesh
  peers on a 10 s timer (`keep_mesh_peers_warm`), so a picker read after a
  quiet minute reports a peer as it is rather than unavailable. `/metrics` reports each configured peer from the discovery cache, without asking it (`ocean_mesh_peer_up`, `ocean_mesh_peer_models`, `ocean_mesh_peer_last_answer_age_seconds`, labelled by peer name only), and the log warns once when a peer is silent past the 60 s offline window (counted from the first ask for a peer that never answered) and says when it answers again. Local endpoints refresh inline. Capabilities are cached per endpoint, model id and listed `created`
  stamp and current `/api/tags` digest, so a refresh asks `/api/show` only about
  models it has not seen or whose tag now points at different weights.
  Startup rejects malformed `OCEAN_MESH_PEERS` entries. `POST /v1/model` and session-config `PATCH` refuse a
  selection whose endpoint answered and does not serve it; with no usable
  listing they resolve as before. Session-config PATCH checks the catalog pair
  it persists, not the ambient routing of a bare hosted id. Issue #695's
  isolated loopback fixture verifies the successful config projection (no
  `ok` field), local refusal without mutation, and a served-local pin with
  disposable auth paths and only the stub catalog configured. The model-catalog
  round-trip and unavailable-endpoint fixtures run in separate test processes
  with disposable homes, auth paths, and discovery caches (#740), so closed
  loopback ports and process-global routing cannot contaminate the assertions.
  Verify those fixtures with `cargo test --locked -p ocean-daemon --bin ocean-daemon tests::model_catalog_`.
  Verify the session fixture with
  `cargo test --locked -p ocean-daemon tests::session_config_http_keeps_a_hosted_bare_id_selectable_beside_a_local_pin`.
- ChatGPT-plan choices are account-specific: query public `/v1/models` with
  the `openai-chatgpt` bearer token, preserve the response's listed order and
  `display_name`, and expose only `models[]` entries with
  `visibility:"list"` as provider-qualified routes. These routes may use
  dynamically listed slugs that are absent from the bundled catalog. Failure
  to fetch leaves bundled ChatGPT routes unready; a stored credential alone
  never proves model entitlement.
- Restart the daemon only by specific PID; do not use blind `pkill` sweeps.
- HTTP turn routes must resolve effective cwd from client cwd/project metadata and must never fall back to daemon process cwd.
- Do not bypass runtime permission gates from daemon route code.
- `host_guard.rs` checks every presented Host and absolute-form URI authority
  before CORS or dispatch. Preserve loopback, the actual bind IP (all IP literals
  for an unspecified bind), configured origin hosts, and `OCEAN_ALLOWED_HOSTS`;
  foreign names return fixed-shape 421 `host_not_allowed`. Startup rejects any
  malformed configured host and logs the effective allowlist once.
  Configured-origin IPv4/IPv6 hosts match parsed IP identity on any port,
  including an IP-preserving forwarder. Origin-derived grants never admit
  neighboring addresses, DNS aliases or forwarding headers as replacement
  authority; the existing bind/loopback rules still apply.
- `cross_site_write.rs` rejects Cookie-bearing writes and any present foreign,
  opaque, or unreadable Origin/Referer before dispatch with fixed 403 codes.
  `cors.rs` owns the shared `BrowserOrigins` trust set and pure authority
  normalization. Native callers and the authenticated Surface proxy retain
  origin-less, cookie-less writes; trusted loopback, Tauri, extension, and
  configured origins remain accepted. These guards do not authenticate callers
  or replace route/runtime permission checks; public proxy login remains owned
  by Surface. DNS-based daemon consumers must configure their upstream host.
- `cors_allowed_methods()` advertises every method in `banner_routes()` (GET,
  POST, PUT, PATCH, DELETE plus OPTIONS) so the cross-origin Tauri webview can
  send each one; `router_contract_preflight_admits_every_served_method` derives
  the served set and fails when a new method is not added. Advertising a method
  never widens trusted origins or skips route authority.
- Global approval policy is exposed at `GET/POST /v1/settings/permissions` with
  manual, automatic (default), and skip-all modes; the legacy yolo endpoint
  remains a compatibility adapter and request-wire `yolo` remains inert.
  `yolo_settings::PermissionPolicyInputs` captures `OCEAN_CONFIG_DIR` and
  `OCEAN_YOLO` once per request; handlers are thin wrappers over it.
  Direct and Room turns of an agent take theirs from `turn_permission_mode`:
  `yolo = false` in `agent.toml` caps the turn at automatic, and no agent setting
  raises it.
- Test isolation for process env: unit tests share one process environment,
  so a test that writes `OCEAN_CONFIG_DIR`, `OCEAN_YOLO`, `OCEAN_MODEL` or any
  other variable the daemon reads at request time holds the single
  `crate::tests::PROCESS_ENV_LOCK` (`process_env_guard[_async]()`, historical
  alias `AUTO_CONVENE_ENV_LOCK`, never both in one test) for its whole body and
  declares a `TestEnvRestore` after the guard so the restore runs before the
  lock is released. Prefer resolving policy through an explicit-input seam
  (`PermissionPolicyInputs::explicit`) so the test needs no process env at
  all; `permission_settings_handlers_resolve_from_process_env` is the one
  env-touching proof that the handlers still read the real environment.
- Test ordering for room turns: `spawn_room_agent_turn` settles the request
  registry `Completed` when the runtime prompt returns, then drains its run
  watcher, then commits the reply (transcript row for Local rooms, outbox row
  for federated rooms) and settles the work card `Done`. The registry state
  promises nothing about the reply row, so a fixture that observed
  `Completed` must await the row itself: watch the room
  (`state.rooms.wakes().watch(&room)`) before the invoke, reread SQLite on every hint under a deadline
  (`await_pending_outbox_row` in `main.rs` tests), or poll the row with a
  deadline as the `p2c_` fixtures do. Never read the row right after the
  registry poll, and never fix this with a sleep.
- [`src/calls.rs`](src/calls.rs) owns `DaemonTurnRunner`, reservations and leases,
  including admission, finish, fallback handoff and live task setup. Keep
  `AppState.call_sessions`, `BusSink`, persistence retries, routing and
  characterization tests in `main.rs`.
- `src/calls.rs` owns the three `POST /v1/calls/{demo,place,webhook}` adapters,
  `PlaceCallRequest` and `webhook_action_to_event`. Preserve transcript order,
  number validation before SIP configuration, response envelopes and signature
  verification before handoff. Run
  `cargo test --locked -p ocean-daemon <filter>` separately for `call_demo_`,
  `call_place_`, `room_started_on_`, `room_finished_on_` and `router_contract_`.
- Call-room admission reserves a generation-tagged lease before outbound dialing
  or inbound tap setup. Concurrent/redelivered `room_started` events cannot
  publish another `CallStarted` or attach another tap. Task teardown releases
  only its own generation; unavailable feature/config paths retain ownership
  until `room_finished`. The live sink persists the orchestrator's start without
  republishing the already-announced lifecycle event. Verify with
  `cargo test --locked -p ocean-daemon call_session_ -- --test-threads=1` and the
  same command with `--features livekit-tap` before the test filter. Run `call_runner_` and
  `router_contract_` separately. Check both livekit-tap and deepgram-stt builds.
- Spoken turns (`leo-voice`, `call-voice`) that pick no model use `[roles] voice`,
  then the global model. A request `model_id`, role, named agent or session pin
  wins. A voice model that can't resolve is left out here, because the
  runtime fails a turn whose agent model is missing.
  Verify with `cargo test --locked -p ocean-daemon voice_role`.
- A `call-voice` turn is admitted through `DurableTurnGuard` like every other, so a
  failed one leaves its message in the chat. Its origin, `call`, keeps a restart from
  continuing it: nobody is on the line any more, and it would run with tools.
- `call-voice` turns are always `HarnessProfile::Voice`, `yolo: false`, and
  `PromptControl::without_tools()`, regardless of global or persisted YOLO.
  Verify with `cargo test --locked -p ocean-daemon call_runner_`.
- `POST /v1/voice/stt` remains the credential-owning batch transcription seam
  for every first-party surface. Browser `application/octet-stream` retains the
  historical WebM multipart metadata; `audio/wav`/`audio/x-wav`/`audio/wave`
  selects bounded native WAV metadata for TUI dictation. Unknown content types
  fail soft to WebM for wire compatibility; no client receives the xAI key.
  The route carries a route-specific `DefaultBodyLimit` of
  `voice_speech::MAX_STT_AUDIO_BYTES` (12 MiB) so a 5-minute 16 kHz mono WAV
  (~9.6 MB) is accepted; larger bodies return `413 Payload Too Large`.
- `src/voice_speech.rs` classifies STT request, transport, HTTP status and
  malformed-success errors. Only transport/timeout failures and 5xx warrant
  fallback. Deferred request-builder failures stay local request errors;
  successful JSON must be valid UTF-8. HTTP errors are classified directly from
  the status without reading or forwarding raw provider bodies, and
  `sanitize_upstream_error` strips credentials, links, headers, and opaque
  tokens from local transport/parse details before Unicode-safe truncation.
  Its OpenAI multipart client (`transcribe_openai`) uses `whisper-1`, English
  and JSON with format-specific MIME metadata.
- `POST /v1/voice/stt` is xAI-first with an OpenAI (`whisper-1`) fallback via
  `voice_speech::transcribe_with_fallback`, bounded auth-file credential lookups
  (`startup::resolve_*_stt_key_bounded`), and a shared 95s/55s timeout deadline.
  xAI (`transcribe`) is tried when `XAI_API_KEY` / auth.json `xai` resolves;
  OpenAI is used when xAI has no key or fails with a transport/timeout error or
  5xx. Other xAI errors (4xx, request, malformed) return 502 prefixed `xAI: `
  without calling OpenAI. The OpenAI key comes only from
  `ocean_providers::resolve_openai_realtime_api_key` (dedicated voice credential);
  the route must never read the agent `openai` provider block. Responses: `200
  {"text"}`, `503` naming both credential sources when neither key exists (checked
  before the empty-body `400`), `502 {"error"}` on failure (`xAI: ...`,
  `OpenAI: ...`, or `xAI: ...; OpenAI: ...` when both ran). The answering provider
  is logged as `tracing::info!(provider = "xai"|"openai", "voice stt answered")`;
  fallback and failures log at `warn`. `startup::stt_readiness` and `/health`
  `stt` recognize both xAI (`xai-batch`/`xai`) and OpenAI Realtime
  (`openai-batch`/`openai`) while keeping Deepgram-only not ready. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon voice` and `stt_readiness`.
- `POST /v1/voice/tts` walks the `[voice.tts]` providers via
  `voice_speech::speak`: `local` (any server answering the OpenAI-style
  `POST /v1/audio/speech`) and/or `xai`; no table means xAI alone. It moves on
  after a transport error, timeout, 5xx or a local reply that is not audio, and
  stops at a 4xx. The caller's `voice` is an xAI name and never goes to the local
  server. `x-ocean-tts-provider` and `/health` `tts` name the provider; `/health`
  does not call the local server. The call lane still speaks through xAI only.
  Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon voice_tts`.
- `POST /v1/voice/realtime/client-secret` resolves only the dedicated Realtime
  voice credential (`OCEAN_OPENAI_REALTIME_API_KEY`,
  `OPENAI_REALTIME_API_KEY`, or auth-file `openai-realtime.api_key`). It must
  never inherit the agent `openai` API-key block or `openai-codex` OAuth.
- `POST /v1/voice/realtime/session` accepts the client-secret fields plus
  `offer_sdp`, walks `OCEAN_VOICE_REALTIME_PROVIDERS` (default
  `["codex-plan","openai-api"]`) with optional `OCEAN_VOICE_REALTIME_CODEX_ACCOUNT`
  resolved via `ocean-providers::provider_accounts`, relays assistant
  `thread/realtime/transcript/{delta,done}` into the session handoff path, and
  falls back to `openai-api` on `AuthOrLimit` or unavailable Codex binary.
  Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon voice_realtime`.
- The daemon default Realtime model is `gpt-realtime-2.1`; preserve that exact
  ID in the upstream `session.model` body unless a surface explicitly supplies
  a compatible per-request override.
- Realtime `purpose: "planner"` is pre-session and propose-only: validate the
  project, registered or implicit, plus canonical live worktree before credential resolution,
  advertise only bounded read-only workspace inspection tools plus
  `propose_handoff`, and mutate only through the existing session/message/turn
  routes after an explicit Surface click.
- Realtime `purpose: "conversation"` may advertise bounded read-only
  `list_workspace` / `read_workspace_file` tools only when the daemon resolves
  the supplied session's persisted `workspace_root`/`cwd` back to a registered project
  or live linked worktree. Return that canonical root with the secret for frozen
  Surface fulfillment; never accept a browser/model-nominated conversation root,
  and keep project-less/session-less conversations on render + handoff only.

- `POST /v1/ocean-buddy/events` is the deliberately narrow first Buddy ingress: it accepts only a typed mocked `attached` lifecycle event, carries attachment metadata but no image bytes, performs no camera/session/tool work, and returns a typed Watch result card. Watch approval remains in the Watch-to-iPhone adapter flow.
- Product `AgentTurnRequest::require_named_agent` defaults false. Opt-in admission
  also requires a name and a nonempty tool policy; reject declared subprocess
  capabilities until their strict process admission is defined.
  Refuse with fixed codes before session/lifecycle/request publication. Capture
  instructions/model/tool policy once and pass the exact tool ceiling to Agent;
  removal/editing after admission never substitutes the surface defaults. Final
  zero-match refusal belongs to Agent tool assembly. This flag requires a
  supporting daemon and is not member authentication, a grant, confinement,
  operator-context isolation or revocation.
- Capture a named agent's model fallback policy with its resolved profile and
  carry it into Agent for direct turns and admitted persistent Room turns.
- Session behavior lives in `ocean-agent`; route changes must not create a separate session model.
- `extension_lifecycle.rs` is the metadata-only Stage A lifecycle authority: it owns deterministic source adaptation, synchronous registered-project classification, globally ordered non-blocking publication, bounded correlation, request-scoped exactly-once terminal authority, cleanup, and boot-local count/byte retention. `main.rs` wires only the nine ratified authoritative producers; `session_stopped` remains schema-only. This boundary must not gain process launch, transport, registry mutation, routes, persistence, Observatory coupling, or content-bearing fields.
- `extension_registry.rs` and its private `src/extension_registry/` child are the sole coherent extension registry authority. Shared-lock reads preserve the three A0 schema shapes, strict fourth-file service authority, descriptor/reparse-safe artifacts, digests and inspect/doctor behavior. The A3a writer owns local acquisition, mutations, journaled four-file publication/recovery, retention and exact grant confirmation; startup recovery and the change routes are its only callers. `main` awaits `start_extension_host`, which runs `recover_at_startup` before it creates and starts the supervisor, so an interrupted change is finished or undone before anything reads the registry. A failed recovery logs one fixed code and never stops the daemon, and a config folder without extensions gains no files. Strict `stage-a-publication.json` is created only by complete journaled or atomic absent-root publication; marked missing companions fail incomplete, unmarked A0 absence remains the sole empty upgrade form. The child contract owns the writer, the change routes and narrow fixtures. Independent A3a acceptance and later A3b/A4/A5 authority remain separate.
- `GET /v1/extensions` and `GET /v1/extensions/{id}/status` are credential-free
  reads that start and probe nothing. List reads one coherent generation and
  names its `state_revision`; status reads only the supervisor's in-memory
  cache. List, inspect and doctor add that cached status as `runtime`, filtered
  by package, and `projects`: each registered project with a setting of its own.
  Only list answers a registry held by a writer with 503
  `extension_state_busy` and `retryable: true`; inspect and doctor keep their
  accepted error answers.
- `POST /v1/extensions/install`, `POST /v1/extensions/{id}/trust`, `/enable`,
  `/disable` and `/update`, and `DELETE /v1/extensions/{id}` are the only routes
  that change extensions, and only a terminal on this machine may use them: they
  need the operator key, a loopback peer, a loopback `Host` and no mark of a
  relaying proxy. A plain TCP forward leaves none, so behind one only the key
  decides. `main` serves the router with `into_make_service_with_connect_info`
  for that; without a known peer they refuse. After a commit the answer waits
  for the supervisor: 200 when its services are as committed and a removed
  package's files are gone, otherwise 202. `AppState::extension_changes` tracks
  every change. A client that hangs up does not end one, and
  `stop_extension_host` waits up to 10 s for them while it stops the services.
- Recursive package hashing keeps its 64 KiB read buffer on the heap. Preserve
  the frozen digest encoding, descriptor traversal, and byte/count/depth limits.
  The Unix small-stack regression isolates its worker in a bounded subprocess:
  depth 64 completes a full snapshot and depth 65 retains the existing refusal.
  This reader repair adds no later-stage registry or supervisor authority.
- Unix registry entry admission checks type with descriptor-relative
  `fstatat(AT_SYMLINK_NOFOLLOW)` before opening, admits only regular files or
  directories, adds `O_NOCTTY`, and verifies the opened device/inode against the
  captured identity before returning a handle. State JSON remains regular-only.
  The precheck and open are separate syscalls: concurrent substitutions can be
  opened before identity refusal; this does not prove zero device side effects.
  Issue #44 owns this two-file reader/devlog repair and synthetic type/replacement
  fixtures. That entry admission repair preserves digest/schema/lock/platform
  behavior and adds no registry writer, marker creation, journal or routes.
- `extension_service.rs` is the Stage A2a–A2b macOS/Linux supervisor: exact acknowledged native services, strict hello/ready stdio, immutable activation scope/epoch and replay floor, bounded replay/live data plus coalesced prioritized controls, and a fixed-size delivered-sequence ACK ledger. Ready/reset/replay attach shares one cancellation-aware deadline and drains legal child frames concurrently; event ACK eligibility begins only after a successful complete write, with an exact in-flight ACK buffered but non-authoritative until then. Caller-owned frame-prefix storage makes fragmented child frames lossless across `select!` cancellation. At the full live ACK window, event dequeue pauses while child frames receive a bounded prioritized drain opportunity; only a genuinely undrained window fails the connection. Heartbeat timeout begins only after a successful ping write. Restart/backoff/circuit history survives scope-only epoch changes and resets only on disable→enable, any other recorded package reset except a disable that leaves another scope on, trusted digest change, stable-health reset, or daemon restart. It preserves A2a's descriptor/file-id-bound executable and assigned roots, `env_clear` plus explicit ordinary/`env:` secret bindings, typed post-ready failure causes, bounded structurally redacted stderr counters, descriptor-relative temp cleanup accounting and retry ownership, retained-leader generation-safe group cleanup, and one immediate bounded exceptional-authority retry in the managed production task. Exceptional cleanup aborts/bounds stderr collection before returning authority; the managed owner retains a still-failed process/temp root for later reconciliation or shutdown, and supervisor shutdown executes cleanup ownership instead of abort-detaching it. Project reconciliation is checked and must complete epoch/filter/reap work before success. `extension_service_unsupported.rs` reprojects common validated authority on project changes, remains non-probing `unsupported_platform`, and opens no secret, assigned root, or process. Neither supervisor owns registry mutation, routes, durable replay, package acquisition, or child-originated commands.
- One task runs every supervisor pass from one queue, for project and registry
  changes alike. A pass reports the registry revision it read, also when nothing
  is enabled there, and replaces only services whose own descriptor or package
  generation changed: a change to one package never restarts another.
  `reconcile_registry` brings the services to a committed revision and answers
  for one package. It records that package's reset (disable, trust, update or
  remove) before it queues, so disable and enable without a pass in between
  still end the old activation. The change routes call it after every commit, and
  after a refusal that shows a registry which no pass has read yet.
- Every wait of the supervisor has a limit, so no service and no change can block
  it for good. A pass waits up to `RECONCILE_TIMEOUT` for a registry that a change
  holds, and up to `STOP_TIMEOUT` for a service that it asked to stop. A service
  that takes longer stays owned, makes its package incomplete, and is not waited
  for again. Services listen to a child of the supervisor's cancellation, so a
  shutdown reaches them while a pass waits; `shutdown` waits up to
  `SUPERVISOR_SHUTDOWN_TIMEOUT` for the supervisor.
- `spawn_service` must not use `pre_exec` on macOS. With it, std forks and waits on
  a status pipe that a service started at the same moment can inherit, and that
  start then blocks its thread for the other service's whole life.
- A service owns its package from its spawn until its `CleanupProof` is
  `Proven`. A task that died, or a cleanup that never succeeds, keeps the package
  refused for update and remove until the daemon restarts. A pass counts from
  before its registry read until it ends. The registry writer reads both facts
  as one `ServiceActivity` snapshot while it holds the exclusive lock, and
  refuses a running pass with `reconciliation_in_progress`; a package that is
  stopped then stays stopped until the writer is done.
- Product turns and legacy/call turns (legacy requests pin a session id before
  admission) take the shared non-blocking session operation lease before
  `TurnStarted`, invalidation, or request registration and retain it through
  persistence plus terminal publication. `POST /v1/agent/turns` threads
  `AgentTurnRequest::max_turns` into `PromptRequest::max_turns` and publishes
  `stop_reason` and `model_rounds` on `AgentTurnEvent::TurnFinished`.
  `AgentRuntime::prompt_with_lease`
  saves the session's terminal outcome, including `max_turns` and
  `last_turn_model_rounds`, before the
  daemon publishes completion. Verify with
  `cargo test --locked -p ocean-daemon --test agent_turn_max_turns`; `--test native_step_limit`
  does it with a script in the place of `grok`, and `--test native_conversation` runs a chat
  that goes on with one conversation of it. The registry's exact terminal
  transition is authoritative for the agent-rail `TurnFinished`: a cancel race
  must publish `Cancelled` with no failure error even when the runtime result
  was res-derived as failed or completed, and an orphan guard that settles a
  cancelling task must emit the matching cancelled terminal frame rather than
  leaving the agent rail open. Repeated settlement of an already-terminal
  cancelled request must not refire the terminal callback or emit another frame.
  Durable-room turns wait on the same
  lane after their durable queued footprint and before request registration, so
  a committed trigger is never dropped. An ordinary product turn registers its
  request, mints terminal authority, and constructs/captures the orphan guard
  before lifecycle admission; abort-before-first-poll therefore still settles
  exactly one terminal fact. The configured turn permit pool is clamped below
  terminal-authority capacity. A turn that still gets no authority runs and
  logs one warning: it publishes no turn, tool or permission fact, and a new
  session is announced through `ExplicitSessionCreated` without the turn's ids.
  Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon lifecycle_bookkeeping`.
  Explicit project identity must match the resolved workspace/session scope;
  mismatches fail before lifecycle publication. Every
  mutation path emits a scoped agent-rail lifecycle event or
  `ocean.session_changed` invalidation while leased, making synchronized
  snapshots replay-safe even if execution aborts.
- `POST /v1/sessions/{id}/compact` takes a turn permit from the shared limiter
  (429 at capacity), rejects a busy session lease immediately with 409, emits a
  session-scoped replay fence while holding the lease, and delegates model work
  to `AgentRuntime::compact_session_with_lease`. Successful/no-op responses
  include the lease-protected visible transcript snapshot plus that fence.
  `GET /v1/sessions/{id}/sync` (`session_sync.rs`) is refresh-only, returns the
  same bounded public snapshot/fence, and rejects a busy lease with 409. With
  `?limit=` it adds `window`, the session of the same moment as
  `GET /v1/sessions/{id}?limit=` shows it. With `&running=true` the 409 has it
  too, and a fence taken before the read, so that a client can open a chat in the
  middle of a turn. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon session_sync`.
  Only genuine absence maps
  to 404; unreadable/internal errors are sanitized 500s and provider failures
  remain `200 ok:false`. No model compaction logic belongs in the daemon.
- `POST /v1/agent/sessions` accepts an optional catalog model and persists that
  model/provider atomically with the new session at `config_revision: 1` before
  returning or publishing `SessionCreated`; unknown model ids fail 400 without
  creating a session. This is the first-turn pin path, not a create→PATCH pair.
- Session create and session-config `PATCH` resolve the requested model through
  `resolve_session_model`: the static catalog for a bare id or the exact id of a
  `model_routes` row, else the configured endpoints through
  `ocean_providers::discovered_bare_model` and then the catalog. A server may
  list `openai/<model>` as its own id, also one that the model table knows as
  off the menu, retired or spelled another way; such a pin is a 400 naming the
  server's qualified id, never a move to the hosted provider. `GET /v1/models`
  lists a discovered model with a bare `id` (`<name>`, or `<name>@<peer>` on a
  mesh peer), so a client that sends it back is not refused. A bare id is
  pinned only as the local route `resolve_model_selection` already gives it in
  the daemon's environment, because a turn carrying the same bare `model_id`
  runs there; discovery can veto that route (the endpoint answered and does
  not serve the model) but a missing listing cannot. A bare id that routes
  elsewhere or nowhere while a configured endpoint serves it is a 400 naming
  that endpoint's qualified ids. Every create rejection logs a warning and
  carries its reason in the additive response `error` field (absent on
  success). Narrow test:
  `cargo test -p ocean-daemon --bin ocean-daemon -- session_create_and_config_accept`.
- `GET /v1/agent/sessions/{id}` preserves the runtime's optional-session result:
  absence returns 404; runtime-reported read/parse failures return a fixed 500
  `internal server error`, without storage paths or error text. Keep successful
  session/turn/active-request projections and the existing workspace-scope guard
  unchanged; this mapping adds no storage mutation or new session authority.
- Session-config RPC v1 is `GET/PATCH /v1/agent/sessions/{id}/config`;
  PATCH accepts strict model-only JSON (malformed or extra-key bodies return
  exact `400 {"ok":false,"error":"invalid_request"}`), persists the catalog
  model/provider pair plus a monotonic legacy-default-zero `config_revision`,
  returns that revision from GET/PATCH and synchronized snapshots, and emits it
  on exactly one session-scoped `SessionConfigChanged`.
  Model metadata does not mutate transcript history, so this route must not also
  emit the generic `ocean.session_changed` sync invalidation. Permission state
  is read-only and `permission_mode.env_override` is a boolean
  presence flag. Only
  absent sessions map to 404; corrupt/internal reads and writes return sanitized
  500s. The same route reads and changes the session goal: `goal` is always in
  the response (`null` when there is none) and must be the only key of its
  PATCH. It takes the session lease like every other write (409 while a turn
  runs), leaves the model and `config_revision` alone, answers 403 for a session
  a Room has ever used, and announces a real change as the scoped extension event
  `ocean.session_goal_changed` with the status, never the text. Verify
  `cargo test --locked -p ocean-daemon --bin ocean-daemon session_config_goal`.
  `model_source` comes from ocean-agent's persisted `config_revision`
  authority; model/global comparison is used only for revision-zero inherited
  or legacy records. Turn selection is explicit model > resolved role > named-agent model >
  session pin > global; an explicitly named unresolved role stops at global,
  and `TurnStarted` announces the model passed to execution before any separately
  announced provider reroute.
- `GET /v1/agent/history/search` is a bounded adapter over ocean-agent's persisted display-transcript search (default 20, clamp 1..50); it performs no provider or embedding calls and allows at most two concurrent scans.
- `GET /v1/sessions` and `GET /v1/agent/sessions` page one list, which
  ocean-agent keeps in its session index. `under=<folder>` scopes either to the
  sessions that ran in a folder or beneath it, compared by path component. A page
  whose `cursor` names a session of the list continues the list its first page was
  cut from; every other page looks through the store for changed files first.
  `GET /v1/sessions/{id}` returns the whole record, raw messages included, unless
  the query names a window: `limit` for the newest messages, `before` a cursor for
  the ones before it, `from` a cursor to read a window again from where it began.
  A windowed answer leaves `messages` empty and adds `transcript_start`,
  `has_older` and `components` (what is still on screen but was drawn earlier).
  A tool result in it names its call by `call`, a place in `tool_context`, and
  entries with the role `notice` stand between the messages.
  An unreadable cursor is a 400. Session files are read on the blocking pool.
  Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon session_detail_http`
  and `cargo test --locked -p ocean-daemon --bin ocean-daemon session_lists_can_be_scoped`.
- `session_inspect.rs` serves `GET /v1/agent/rules`, `POST /v1/agent/rules/trust`
  (owner key; writes the project's grant), `GET /v1/sessions/{id}/diff`,
  `POST /v1/sessions/{id}/handoff` and `GET /v1/agent/handoff` (the newest one of
  a workspace, or null). They need no session lease and never change the session.
  A refused handover is a 403 for a room session and a 409 otherwise.
- `session_diff.rs` compares a session's folder with the commit the session
  started at, or with the one that commit shares with `HEAD` once the session has
  moved to another branch. The session record (`AgentRuntime::session_work`) says
  which files its edit tools wrote, also when the messages with those edits are
  gone; of the others, those last written before the session are left out and
  counted. Where Git cannot compare, the edits that are still stored are shown,
  with the number of those that are not. It only reads:
  Git runs without optional locks, external diffs, text conversion or a file
  monitor, for at most ten seconds in all. A file whose name may hold credentials
  is listed without its content, and whatever a size limit leaves out is said in
  the answer. Verify both with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon session_inspect` and
  `cargo test --locked -p ocean-daemon --bin ocean-daemon session_diff`.
- Session messages and tasks are core; see the Work Guidance in `platform/ocean-os/AGENTS.md`. Roles, joins, retries, budgets and graphs are not. The subagent metadata of folder agents starts nothing.
- Slack Socket Mode, API/credential access, reconnects, replies, files, and real Canvas delivery are `ocean-slack` extension concerns. Private `slack_canvas_fulfillment.rs` is only the temporary typed host ingress/readback, runtime lookup, scoped-event, and lifecycle-enforcement compatibility seam; do not grow it into a second Slack transport authority.
- `component_interaction.rs` is a leaf HTTP fulfillment adapter over the runtime-owned `COMPONENT_WAIT_REGISTRY`: preserve exact key scoping, remove-before-send semantics, poison/error responses, and runtime ownership of wait registration, timeout, and ordinary cleanup.
- `model_roles.rs` owns once-at-startup fail-open `[roles]` loading and pure turn/advisor alias precedence only. Keep `AppState`, warning call sites, provider routing/readiness, persisted model selection, and advisor execution in their existing owners; do not trim or validate role strings during extraction. Run `cargo test -p ocean-daemon model_roles` for turn precedence and empty session pin behavior.
- Post-turn advisor execution is best-effort and isolated from the completed main turn: preserve activation/alias precedence, use only the dedicated fixed two-permit `AppState` limiter with immediate fail-open saturation, hold its owned permit across the provider call, and keep the call under a fixed 30-second timeout. A turn of a helper has none, because nobody reads along. Advisor Extension payloads retain `note`/`severity`/`model` and carry the authoritative originating `turn_id`; logs and Prometheus labels must never contain prompt, response, or note content, and metrics labels remain fixed-cardinality outcomes only.
- Terminal request settlement publishes the failure cause under `error`,
  `last_event.error`, and the legacy `message` in `GET /v1/requests`. The prompt
  stderr transcript stays separate. Successful and cancelled requests omit
  the error field. Session detail projects the latest retained terminal error
  only when no turn is active, while durable session storage retains the
  body-free classification. The loopback GLM fixture covers exhausted 429s,
  the configured total ceiling, byte-idle stalls, and body-decode and
  missing-terminal failures after a tool round. Run
  `cargo test --locked -p ocean-daemon --test terminal_provider_error`.
- Durable terminal session reads (#830) merge the latest settled marker into
  bounded, deduplicated `finished_requests` only when its registry entry is absent,
  never ahead of live bridge/steering settlement. With no registry match, its
  terminal status supplies session state. SDK turns and `active_turn` share one
  registry snapshot, withholding terminal status until bridge/steering settlement;
  persisted `failed`/`cancelled` maps to cancellation. SDK turns
  use the marker's request id, prompt and start/finish times, replacing only the
  accepted-user transcript checkpoint or appending one pre-transcript turn.
  Interrupted turns fail with fixed `daemon_restarted` context; markerless and
  unfinished successor admissions are not inferred to be interrupted. Only a
  `user` entry with text or images begins an SDK turn (`begins_turn`); one with
  neither is a runtime note inside a turn. Verify
  `cargo test --locked -p ocean-daemon --bin ocean-daemon turns_from_detail`
  and the same command with the `durable_session_detail` filter.
- `request_control.rs` owns the private request/permission registry records, status-only snapshots, registration/handle mechanics, waiter cancellation, and bounded status transitions. Keep `AppState`, permission policy/orchestration, decision-token verification, HTTP/event mapping, GC scheduling, active-turn projection, and shutdown draining in composition; preserve sender/handle ownership and drop registry locks before signaling or awaiting.
- `recall_registry.rs` owns only the private in-memory `title_id -> RecallVote` store, first-cast tally construction, distinct-voter casting, poison recovery, and named-tally removal. Keep UUID/live-title validation, persisted title and daemon-held Revoker authority, carried-outcome execution, HTTP mapping, and successful-only cleanup ordering in composition. Preserve the existing memory-only, unbounded retention of abandoned tallies during behavior-neutral extraction.
- `calls.rs` owns the LiveKit room token handler and its two authorization gates. Check trimmed IDs and open `call:` rooms before configuration. Other rooms skip the existence check. Only the operator secret grants publish. Keep the shared environment guard and characterization tests in `main.rs`.
- `rooms.rs` owns `Rooms`, the only way to the room database: one writer behind a
  lock and, beside it, up to 16 readers with a connection each. `read` lends a
  `RoomReader`, which has nothing that changes a room, in one transaction: all it
  reads is from one moment, and what a finished `write` saved is in it. `write`
  lends the `RoomWriter`. Reads wait for nobody, so a check and the change that it
  guards belong in one `write`, also when the change is a file and not a row, as in
  the orphan GC. Never call either from inside a closure. Both may block; they give
  the other tasks of their thread away first (`block_in_place`), so no caller needs
  `spawn_blocking` for them. No closure touches a folder: a disk that does not answer
  would keep the writer or a reader for good. Read which folder it is and ask outside,
  with `look_in_time` of `ocean_spawn::folder`, as `turn_folders` and `resolve_turn_cwd`
  in `room_resources.rs` do for a turn. No answer refuses with `folder_does_not_answer`,
  which the room reads as one sentence, and never leaves a turn or a request waiting.
  A database in memory has one connection for both. A
  call over 100 ms writes one log line with the place in the code that made it, and
  `/metrics` has the times (`ocean_room_database_*_seconds`).
- `room_wakes.rs` owns the hints that a room has changed (`rooms.wakes()`). Send one
  only after `write` has returned: `message`, `access` (also for an agent's work
  card) or `cursor`; `listing` for what only the room list shows. A watcher gets the
  hints of its own room, first watches and then reads, and reads again when it missed
  some. Whoever works for all rooms follows `changes()`, which names each changed
  room and cannot fall behind, or `messages()`, which names only rooms with a new
  message: the summaries follow it, because a shared room has a heartbeat and each
  pass costs a request to a model. Every change of a row of the room list needs a hint,
  because `GET /v1/rooms/changes` (`persistent_rooms/changes.rs`; the same events come
  on a room's `/events?list=true`) is all that the web app hears after it loaded the
  list.
- `persistent_rooms.rs` owns durable-room lifecycle/paging and Local/federated message, invite/redeem and agent-registration adapters. Keep AppState, startup, route composition and call persistence/retries in composition. Local triggers persist the caller row and publish wakes before generation-bound admission, durable allow audit, convene footprint and spawn; confirmed federated claims revalidate current roster/credential and private binding before at-most-once dispatch. Replies use exact-generation local writes or the outbox, with daemon-minted generation-scoped session attribution. Preserve one concrete store, poison recovery, no store guard across await/event/spawn, ordinary three-state permission authority and closed-room audit replay. Local HTTP authors must be exact Human roster members; non-roster, whitespace variants and client-claimed Agent/System kinds fail closed without write. The message wire rejects caller `session_id`; admitted replies thread under the resolved root, with stale-parent degradation to top-level.
- The room audit writer scan includes every top-level ocean-store source,
  including `room_mail_drafts.rs` (which writes no transcript audit types).
  Verify with `cargo test --locked -p ocean-daemon persistent_rooms::tests::every_store_audit_writer_has_a_render_rule`.
- `room_mail_dispatch.rs` is the daemon-only mail send seam. It registers no
  model tool or route. Connector sending is disabled by default, requires a
  configured transport, and delegates exact-version/current-authority,
  duplicate and mailbox-wide UTC-day quota reservation to `ocean-store` before
  provider I/O. Only affirmative provider confirmation marks delivery;
  ambiguous outcomes remain reserved and cannot be retried.
- Team-platform P2: Local human joins and posts use the persisted daemon owner from GET/PUT /v1/me; client human ids/names are ignored, and the owner must be on the roster. The owner id resolves from the team member id with the same precedence and strict parsing as `GET /v1/identity` (#41): `<runtime config dir>/member.toml` (`member_id`, optional `display_name`), then `OCEAN_MEMBER_ID`; only when neither names anyone does it fall back to `OCEAN_OWNER_NAME`/`USER`. The seeded owner id is that member id exactly as `GET /v1/identity` reports it, except each `@` becomes `-` because `@` starts a room mention (`ec@kingmaker` → `ec-kingmaker`; case and length kept; mapping owned by `ocean_store::owner_participant_id_for_member`). The member id only seeds a fresh install: an owner id already persisted in rooms.db is never re-keyed (a login-derived owner keeps its id and roster rows when `member.toml` appears or changes; moving it would be a separate explicit migration). `member.toml` is read before the store guard is taken. Federated posts retain their credential-owned human member.
- Owner rename federation (#781): after the local `PUT /v1/me` commit, `me_put` calls `FederationSupervisor::propagate_owner_rename`, one `PATCH /api/v1/operators/self {"display_name"}` per distinct bearer behind a non-revoked credentialed room (Bedrock renames the operator and every active human room member in one transaction), then mirrors an accepted name into the stored roster row of the credential's local human member in each open room. A network error, 5xx, 429 or 404 (older Bedrock) keeps the local rename and records an in-memory pending rename per bearer that each room epoch re-sends before its first roster fetch (none does when all rooms of the bearer are closed); any other status (400, 401, 403) is logged and not retried. Pending renames do not survive a restart; the next `PUT /v1/me` re-sends. Pinned by `owner_rename_*` in `room_federation.rs` and `me_put_renames_the_owner_in_the_federated_room_snapshot`.
- `room_federation.rs` owns the restart-safe outbound Bedrock room client and AppState-owned `FederationSupervisor`: strict origin-only client construction, header-bearer SSE receive/reconnect, roster/presence projection, durable Pending sender scans, stable producer/control admission, owner bootstrap, idempotent redemption/self-join recovery, safe-agent registration, status/revoke policy, and post-commit wakes/dispatch hints. SQL remains `ocean-store`; HTTP handlers and local agent execution remain `persistent_rooms.rs`. Keep exactly one task tree per room, serialize stop/join before the next epoch, start the existing credentials of open rooms before the bounded-concurrency all-row recovery worker, select sender Notify + bounded periodic durable scan + cancellation, let a message that cannot be sent wait on its own (up to five minutes) while the connection stays, and never hold a closure of `Rooms` across network I/O or `.await`. POST 201 never mutates transcript/outbox; ordered SSE is the only ingest/removal rail, apart from the owner's discard of a `Failed` row. Presence follows the authenticated SSE lease, not merely the access-state label. Bearers, registration keys, and invite codes (except intentional invite success) never enter logs/errors/debug output or surface projections. Successful local invite redemption additively returns the daemon-authoritative `room_key` beside the existing access projection so clients never trust an editable deep-link path as room authority. The roster `MembersEnvelope` stays `deny_unknown_fields` but explicitly accepts and ignores Bedrock's `caller_member_ids` (and `WireMember` its `operator_id`); any new Bedrock roster field must be added the same way, or every receiver epoch fails after `hello` and the room never leaves `recovering` (`roster_with_caller_member_ids_reaches_live`).
- `room_federation/reading.rs` alone decides that a message of a shared room is damaged (`Damage`), from the bytes of one complete event and before any other read. Only a row that names this room and its own number (`Event::row`) can be stepped past; the store writes the System line and the new position in one transaction (`step_past_damaged_event`). Every other failure (roster, local database, connection, another room's row, a number that goes back) is a `Trouble` and leaves the room where it is. Do not give `Damage` a source that can fail for another reason, and do not make `MessagePayload` refuse unknown fields: a newer Ocean's healthy message would be lost. `room_federation/behind.rs` owns the wait (up to five minutes, short again only after a connection that was of use, ended early by `wake_sender`), one warning per room and reason, and the list `rooms_behind` in `/health`. Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon room_federation::`.
- A post in a room may carry `message_id`; `room_messages` in `/health` is the level of that. Local rooms keep it in `room_message_ids`, shared rooms use it as `client_event_id`. Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon persistent_rooms::tests::posts`.
- Invite redemption initializes newly created rooms with owner-local
  `on_mention` and `on_thread_reply` wakes enabled, matching Surface-created
  rooms. Invite responses need not carry a policy. Existing room policies
  (including absent or explicitly disabled policies) are preserved on redeem
  and recovery; other wake sources remain off by default. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon p2c_redeem_`.
  The fresh-store regression resolves a remote human's top-level named mention
  and proves a local agent dispatch without any policy PATCH or thread reply.
- Federated read-cursor GET/PATCH and epoch refreshes take one per-room operation lock before credential/generation/mirror snapshots. Upstream SSE cursor values are only coalesced invalidation hints; authenticated GET supplies the current nullable value. Refresh is an epoch-owned, cancelled/joined worker, including during authenticated snapshot catch-up; denial returns to the room owner rather than calling a self-joining public revoke path. Epoch revocation revalidates generation/credential under the stable gate and store guard before closing or mutating authority. Revalidate credential identity, generation and stable/epoch admission before mirror commit; keep store guards out of network awaits. PATCH accepts explicit higher `changed:false` no-ops and empty-room `clamped:true, changed:false` null responses while rejecting unflagged mismatches.
- Durable room failure logs carry only a fixed error code and correlation IDs; never copy response/stderr, prompt, tool, body or credential text into that durable stream.
- Persistent-room artifact HTTP create/amend classify the roster author kind and perform the write under one store guard. Agent/System authors remain daemon-only; unreadable roster/store state fails closed.
- Persistent-room Agent joins reject unresolved folder definitions. Executable turns capture one immutable package/profile snapshot and validate persisted generation/owner authority before request visibility or convene footprint; a valid data-only definition remains resolved. Room execution requires a usable canonical cwd and admits only its scoped capabilities. Underlying permission-mode, YOLO and decision-token gates are preserved within the new Room admission boundary.
- Persistent-room detail and snapshot responses expose only the bounded public participant-alias projection `{from,to,retired_at}` (including `[]` when absent) and `aliases_truncated` so clients can distinguish a complete list. `GET /v1/rooms/persistent/{key}/inspect` is a read-only, bounded identity view of room id/name, local owner member id, and aliases with the same completeness flag; it excludes transcript, workspace, and store internals. Store membership writes remain the authority that permanently refuses a retired `from_id`.
- Persistent-room mention tokens use the canonical participant-id alphabet:
  alphanumeric, `-`, `_`, and `.`. The parser trims trailing periods before
  deduplicating ids and preserves dots within ids. Keep parser, roster lookup,
  folder-agent resolution, Surface completion, and federated outbox mention ids aligned.
  Shared-room outbox writers resolve exact roster member IDs first, then unique
  agent display names (registration uses the package name); duplicate aliases
  collapse to one canonical member ID and ambiguous names are ignored. The
  message body is unchanged; confirmed federation dispatch retains its existing
  admission rules (#688).
- `GET /v1/rooms/persistent/{key}/events` is the open, non-call persistent-room merged SSE tail: it bootstraps full `room_access` and JS-safe decimal-string `room_read_cursor` projections without `event.id`, preserves id-bearing `room_message` replay via `Last-Event-ID` (numeric or 400; wins over `after_seq`), then follows the hints of its room in one task per stream (`persistent_rooms/events.rs`). Hints carry no content; one read of SQLite answers all hints that wait, and missed ones. The read cursor uses the daemon Local principal or the credential-owned federated human principal, sends nothing for unsupported/transient projections rather than emitting false clears, and is deduplicated as the unified `{room_id,read_seq}` wire body. Message gap recovery pages ascending; access dedup compares the full projection. Unknown/closed rooms return 404, `call:` rooms return the typed unsupported rejection, and the stream uses the shared 3-second keepalive plus shutdown wrapper. Every non-call production transcript writer must publish only after its allocating transaction commits. The task must select the closed end of its client so that a disconnected client releases state and watcher without a new hint. A stream stays open after its room is closed: it gets the marker, still the end of an agent's work, and nothing else.
- Every read of a room's transcript (`GET /v1/rooms/persistent/{key}`, `/transcript`, `/snapshot`) takes one `TranscriptQuery`: rows after `after_seq`, the newest rows before `before_seq`, the newest of all with `tail=true`, or one `thread` by its root. Rows are always ascending; `next_seq` leads on after the page and `prev_seq` before it, each `null` at its end. Two of them that contradict each other are a 400, never a silent choice. Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon a_room_opens_at_its_newest_rows`.
- Room wire fixtures: `tests/fixtures/room-wire/*.json` are the daemon's own answers on the room routes the Surface decodes (`GET /v1/me`, create, join, the open response, whole and at its newest rows, the 404 body, both pages of a forward transcript read, the page before the newest rows, one thread, both rooms-list pages with `read_states`/`next_cursor`/`muted`, read-cursor GET and PATCH, attachment upload and list, agent settings, agent bindings, invite mint and redeem against the disposable Bedrock, every `RoomAccessState` projection, and the merged `/events` tail grouped by event name with one `room_agent_run` frame per `RoomAgentRunState`). `persistent_rooms::tests::wire_fixtures::room_wire_fixtures_match_the_daemon_serializers` drives the real `room_routes()` router over a disposable store, rewrites only the run's clock readings under the timestamp keys and the one server-minted attachment id, and fails when a committed file differs from the live serialization or nothing generates a committed file any more. Regenerate with `OCEAN_UPDATE_WIRE_FIXTURES=1 cargo test -p ocean-daemon room_wire_fixtures` (never by hand) and land a wire change together with the regenerated files and a green `cargo test -p ocean-surface-ui wire_fixtures` from `apps/ocean-surface`, whose production decoders read these files; a field the Surface never decodes may still change without a Surface change. This replaces the hand-vendored snapshots of legacy ocean-surface#225/#233.
- Room agent work cards (team-platform P3): `room_agent_runs.rs` owns `RunTracker`, which `spawn_room_agent_turn` starts in `Queued` after admission, the session lease and request registration and before it spawns the turn task, so the card is durable before the start returns `Ok` (a resumed answer settles its parked run `Done` on that `Ok`, and restart recovery reads the card as the successor; a task aborted before it settles fails the card through the turn finalizer), folds the turn's own runtime events from its `PromptControl` event sink into (`TurnStart`/deltas/`ToolExecutionEnd` → `Thinking`, `ToolExecutionStart` → `RunningTool{label}` + tool count + written paths; room turns have no product SSE bridge onto the agent bus), drains that watcher before the terminal write, and ends `Done{summary, reply_seq}`, `Failed{reason}`, or `Cancelled` — the card projects the request's authoritative terminal state, so a request the registry settled `Cancelled` (owner cancel, including a late success the cancel won) while its admission is still current ends `Cancelled`; an admission that lost authority ends `Failed{room_request_authority_changed}`. Each change is an ocean-store `put_room_agent_run_from_turn` followed by an access hint: the turn's write never rewrites a run another writer already closed (the tracker adopts that row and stops) and always keeps the stored answer claim, so a late progress line or finish from an asking turn cannot reopen a claimed or settled answer; the room event stream emits recent runs on connect and every changed run as a `room_agent_run` frame (dedup by full projection). `GET /v1/rooms/persistent/{key}/runs` lists the last 50. `RunTracker::start` stamps the card's `request_id` with the request `spawn_room_agent_turn` registered for the turn (the id the invoke response returns and `POST /v1/requests/{id}/cancel` accepts; auto-convene, thread-reply and federated dispatch turns carry their own registered id) — never a fresh id and never the decision token; both projections carry it, and rows stored before the field decode it as absent. Startup marks every non-terminal run `Failed` (restart interruption). Runs are owner-local and never cross federation; tool args, outputs, and diffs stay in the agent session, except the details of a call that needs a person, while it waits.
- Room model selection uses a routable admission-snapshot override, otherwise the admitted package model, then the runtime's existing global fallback. Check overrides with the runtime resolver, not picker membership or provider readiness; explicit per-turn `model_id` keeps priority and no global selection is changed.
- Run admission and `room_ask` parking propagate work-card store failures. No successor is admitted before its card commits; a failed park returns a tool error without ending the turn or retaining an in-memory parked state. The already-posted question remains in the append-only transcript. Progress-only projections remain best-effort.
- Room agents in the conversation (team-platform P4): Local-room turns get two turn-bound tools from `room_tools.rs` through the opaque `AgentRuntime::admit_room_turn_tools` rail after the unchanged ambient capability intersection — `room_post_update` (posts into the run's thread and sets the card summary; at most 12 per run) and `room_ask` (posts the question, parks the run in `AwaitingReply`, and terminates the turn). `room_post_message` resumes parked runs: a human reply whose `thread_parent_seq` matches a parked run's thread root first claims the run with the store's durable compare-and-swap (`answer_seq`; a concurrent reply that loses the claim is ignored), then convenes the same (room, agent) session once, sharing the per-row `convened`/`admitted` sets, and only an admitted successor closes the run `Done`. A refused admission releases the claim and leaves the run parked for the next reply. The claim is an `AnswerClaim` guard held across the admission awaits: settled explicitly with the admission outcome, or, when that work ends mid-way, settled on drop from durable evidence exactly like the startup sweep. The work goes on without the posting request (`convene`), because a second try of the same message wakes nobody. Parked runs survive restart; the startup sweep settles an outstanding claim from durable evidence (a successor run triggered by that answer closes it, otherwise the claim is released) and never replays the ambiguous dispatch. Every room turn's permission waiters are bound to a per-run decision token held only in `room_agent_runs.rs` memory; `DaemonPermissionPolicy.wait_hook` mirrors each wait onto the card (`AwaitingPermission` + `pending_permission { permission_id, tool_label }`, and `details` only for a call that needs a person, never other raw args), and `POST /v1/rooms/persistent/{key}/runs/{run_id}/permission` resolves it through `resolve_permission_waiter`, the same authority as `/v1/permissions/{id}/decision`. The body must name the exact pending request (`permission_id`, plus the card's `tool` when the client has it); a missing id is 400, and anything but the run's current pending request — stale, already decided, another tool, or nothing pending — is 409 without touching any waiter, so a retried Allow/AllowSession never applies to a later request. Per-room agent overrides (`GET/PUT .../agents/{agent_id}/settings`: instructions overlay ≤4000 chars, model alias) are local only; membership is the local roster in Local rooms and, in federated rooms, a bound agent member the credential's local human owns and is eligible for (Live or Recovering room; `room_agent_authority::federated_owned_agent_member`; other members 404 `agent_not_in_room`), captured immutably in the admitted turn, revalidated before registration, and applied from that capture. Both mutation routes require the existing explicit operator header before lookup; by the operator's 2026-10-08 decision a first-party surface the operator is signed into attaches the operator key for exactly these routes and `PUT /v1/me` (web proxy: logged-in session only; Tauri: native shell; see the request-authority manifest below and `apps/ocean-surface/AGENTS.md`); the daemon gate itself is unchanged.
- Room attention (team-platform P6, owner-local, never federated, no Bedrock changes): `GET .../{key}/search?q=&limit=` returns `kind == message` rows whose body contains the trimmed `q` (≥2 chars else 400 `query_too_short`; ≤200 chars else 400 `query_too_long`; ASCII case-insensitive; default 20, clamp 1..=50) newest first in the transcript `RoomMessage` shape; unknown/closed rooms 404 via `room_store_error_response`. `GET /v1/rooms/inbox?limit=` (outside `/v1/rooms/persistent/{key}` so a room keyed `inbox` stays reachable; default 30, clamp 1..=100) fans out over at most 50 most recently active (`updated_at`) open rooms selected with SQL LIMIT, reads only each roster and newest 500 transcript rows, and yields `{room_id, room_name, reason, author_name, message}` newest first (`author_name` from the room roster, then the federated member projection, else the raw author id): `mention` when another author's chat message @-mentions "me" per `parse_mentions`, else `reply` when another author's thread reply sits under a root "me" wrote. "Me" is the daemon owner participant id in Local rooms and the access projection's `local_member_id` in federated rooms (rooms without one are skipped). `GET/PUT .../{key}/prefs` reads/replaces `RoomPrefs { muted }` (strict body, 400 `invalid_request`), and the room list adds an additive per-room `"muted"` beside the unchanged `Room` fields. Per-reader room state routes are loopback-trust by design: `GET/PATCH .../read-cursor` and `GET/PUT .../prefs` carry no operator gate because they hold the local reader's own view (what was read, whether the room is muted for them), never room state another member or a federation peer sees; the operator key marks owner authority over the room (agent bindings, resources, profile, retirement, run permissions, per-room agent settings), not a login for that view, and every first-party surface writes both without the key (the Surface proxy lends it only on the three owner routes below). `router_contract_operator_gates_match_the_room_route_table` pins the rule: the contract table's `X-Ocean-Operator` rows refuse a header-less request with 503 `operator_credential_missing`, no other row answers with that refusal, the per-reader rows are exactly these four, and the operator-ungated mutations are a pinned list, so a new ungated mutation fails until it is classified there and in the table.
- `POST /v1/rooms/persistent/{key}/outbox/retry` is the strict retry adapter: accepts `{ "client_event_id": "<id>" }`, returns 202 on durable requeue, 403 revoked, 404 for an unknown room or item, 409 pending/local, 400 for malformed or non-object body, or sanitized store 500 on internal error. `POST .../outbox/discard` takes the same body and deletes the `Failed` row: 200, also in a revoked room, and 409 for a pending row, which may have been sent. No network or provider calls; the adapters own only HTTP validation, store lookup, and wake publication (a retry also ends the room's wait).
- `longhouse_preparation.rs` owns the switch for skill hints and the directory-scoped prepare/inspect/workflow HTTP request/projection adapters; its state projection carries no runtime execution handle. Preserve Axum methods/default envelopes (`sops` stays, empty), PR #292 exact-token evidence and redaction, and all three fail-open lanes. Route composition and librarian query/fetch stay in `main.rs`. Each of these looks at the disk through `ocean_agent::skills::choose`; a turn never does (`ocean_agent::skills::hint`). Main starts `ocean_agent::skills::keep_ready`, which looks once a minute.
- `longhouse_topics.rs` owns only the detached scripted demo producer and read-only topic list/detail HTTP adapters over the existing `AppState::{agent_events,longhouse}` handles. Preserve the immediate acknowledgement, exact 17-event/delay/content/ID/tally sequence, projection-before-publication with no lock across publish/await, demo skip-on-poison/live-publication asymmetry, list/detail poison recovery, and exact UUID/error/envelope behavior. Keep `longhouse_routes()`, `AppState`, startup's one registry shared with runtime extensions, HTTP/SSE composition, and every title/escrow/revoker/recall/breach/board control path in `main.rs`; do not add a helper, registry, service seam, or broader governance authority here.
- `longhouse_governance_control.rs` owns only the exact 13-definition claim/revoke/recall/breach/board HTTP adapter boundary. Revoke/recall/breach/board have no caller-authentication extractor: Host/browser-write guards and CORS are the current deployment posture, not authentication. Recall deduplicates caller-supplied voter UUIDs and omitted/zero threshold clamps to one; accepted live-title breach reports accrue persisted strikes, while a post-close report returns 200 with zero strikes rather than 409; board state is an in-memory projection whose poisoned second lock can skip mutation while still publishing and returning success. Preserve these characterized behaviors without endorsing them; keep `AppState`, route composition, Revoker/recall construction, and title storage in composition.
- `longhouse_convene.rs` owns only the real convene HTTP handler, its request type, and the federation parser: ready-model admission against `known_models_with_readiness` (audit-grade rosters, never silent fallback), the awaited `ocean_longhouse::convene` council over the production provider wire with the `SystemClock`, registry-first projection (`ingest` before `bus.emit`, std Mutex guard dropped before any await), the durable firekeeper grant plus `bind_decision` into `AppState.titles`, and one-time raw-token delivery in the direct HTTP response only — the token and durable title id never appear on any bus frame, event, or projection. `converged` reflects grant success (grant failure maps a converged council to `converged: false`); grant-success/bind-failure still delivers the token. The deterministic characterization (`convene_converged_council_grants_binds_and_delivers_the_raw_token`) uses only the production GLM configuration seam (`OCEAN_GLM_BASE_URL` + `OCEAN_GLM_API_KEY`) against a loopback OpenAI-compatible endpoint; do not add a resolver, clock, or handle seam. Keep `longhouse_routes()`, both convene mounts, `AppState`, startup registry/title construction, and SSE/bus policy in `main.rs`; council/quorum/title algorithms remain in `ocean-longhouse`.
- `bus.rs::ToolOutputBus` carries `tool_call_chunk` apart from the agent bus, so that
  a chatty command cannot push out an event there: only for readers with
  `session_id` and `live_output=1`, not for `?all=1`, without an SSE id, without
  replay, and only when no other event waits. The flag keeps the pieces from clients
  that would show them in place of the result. A reader that joins first gets the
  `tool_call_started` of each running call again, with its last 16 KiB; so register a
  call before its start goes out, forget it before its result does, and forget all
  calls of a turn when its bridge ends. A lag on this bus is ignored, because the
  next piece replaces the text and the result has everything. Verify with
  `cargo test --locked -p ocean-daemon --test live_output` and
  `--bin ocean-daemon bus::tests`.
- Agent SSE replay is globally bounded by both 2,048 events and 32 MiB of serialized event payload. Oldest envelopes evict until both limits hold; an individually oversized event remains live but is not replay-retained. Empty, non-UTF-8, malformed, foreign-session, unknown, or evicted `Last-Event-ID`, and live broadcast lag, emit the existing `event:error` frame with a typed `AgentReplayGap` body and `reset_required:true`; never silently attach live-only after an unavailable anchor. Gap bounds are filtered to the requested session and remain diagnostic opaque UUIDs. Preserve full live delivery and first-party error-frame compatibility.
- A failed admitted agent turn must retain a fixed failure code in daemon
  logs with turn, request and session correlation. The one-shot SSE error frame
  and an `ok=false` summary alone are insufficient postmortem evidence. Never log
  prompt, response, tool output, credentials, or authorization material.
  `turn_log.rs` writes this line for every turn that has a result, whichever
  route started it. A turn whose task panicked leaves a warning with the same
  code instead. A voice answer that runs out of time leaves only the warning of
  its call.
- `daemon_log.rs` owns the output of a daemon that writes to a file:
  `<state_dir>/logs/daemon.log`, for the owner only, 20 MB and five full files.
  Full files are copied and then emptied, never renamed, because child processes
  keep writing to the same open file. Of the files the daemon was given, only one
  named `*.log` may be emptied. Under `OCEAN_UNSUPERVISED` the given file becomes
  private and stays in use.
- `watchdog.rs` ends a hanging daemon with code 75. Every doubt must keep the
  daemon running: no answer yet, a computer that slept or is overloaded, a
  supervisor that does not confirm this process and its restart, three restarts
  within an hour, or a report that cannot be saved. `/health` must never wait
  without a limit or panic, because a missing answer now ends the daemon.
  Nothing drops the turns then, nor in `force_exit`, so both kill the commands
  that turns wait for.
  Verify all three with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon -- daemon_log:: turn_log:: watchdog::`
  and `cargo test --locked -p ocean-daemon --test daemon_log`.
- Build provenance must follow normal branch commits and linked worktrees: `build.rs` watches Git `HEAD`, its resolved symbolic branch ref, and `packed-refs`; `/health` and `/ready` must report the exact main-built revision after deployment.
- `AgentEvent::TurnCheckpoint` and `RequestMeasured` are internal persistence signals consumed by `ocean-agent`; daemon bridges must filter them rather than exposing transcript deltas or the make-up of a prompt on SSE.
- `POST /v1/agent/sessions/{id}/steer` accepts `text` and an optional UUID
  `expected_turn_id` from the turn ACK or events (MP07). `agent_turn` registers
  that ID with its inbox before spawn and closes the inbox before `TurnFinished`.
  Calls with only `text` target the current inbox. The route returns `202
  {steer_id}` on enqueue, `409 no_active_turn` for missing, mismatched, or
  closed targets, `429 steering_full` at the queue limit, `400` for blank text,
  and `413` over 32 KiB. The existing cross-site write guard applies. The
  Observatory and legacy mirror carry no steering text.
- Steer outcome ledger (#148): `AppState::steering_outcomes` holds its lock
  through enqueue and records the exact accepting inbox's turn ID. The bridge
  records deliveries before relaying `steering_delivered`. After the inbox closes
  and the bridge drains, the turn task settles pending entries as dropped before
  the terminal request transition. `GET /v1/sessions/{id}` exposes bounded
  terminal `steering` records (oldest first) and `finished_requests` (newest
  first) for reconciliation by steer ID and turn ID. A restart loses the
  in-memory steering ledger and older finished IDs; the latest durable terminal
  marker still projects its finished ID. Clients treat a missing record as unresolved.
  (PR #129 reconciliation: the desktop candidate's #148 daemon variant — client-minted
  steer ids with `steer_for_turn` admission, per-turn receipt snapshots on the session
  detail, and the typed 503 `session_snapshot_changed` churn guard — was an
  independent solution of #148 and is superseded by this #156 ledger; do not
  reintroduce or blend the two designs.)
- The Track-0 projection routes (`GET /v1/rooms`, detail, snapshot, events) are retired. Preserve `/v1/rooms/persistent/*` and `/v1/rooms/{room_id}/livekit-token`; these are separate durable-collaboration and media contracts.
- The explicit method/path set in `app_router`, `banner_routes()`, and the operator-guide HTTP quick reference must remain identical. The room-route table in `docs/OCEAN_ECOSYSTEM_CONTRACT.md` must list exactly the `/v1/rooms` registrations of `room_routes()`, each once, in registration order, with a source-backed purpose and auth rule per row, and `docs/ARCHITECTURE.md`'s two route counts must equal the router's; `router_contract_room_route_table_and_architecture_counts_are_in_parity` pins both, so a room route is added or changed together with its table row and the counts. The table's Auth column is behaviour too: `router_contract_operator_gates_match_the_room_route_table` drives every `/v1/rooms` mutation through the router without the operator header and holds each row's operator claim against the answer, pinning the operator-ungated mutations (`OPERATOR_UNGATED_ROOM_MUTATIONS`) and the per-reader rows (`PER_READER_ROOM_STATE_ROUTES`). Preserve Axum's default 404/405 fallback and the global layer order: HTTP tracing outside Host allowlist outside CORS outside browser-write guard outside route dispatch.
- `github.rs` owns exactly five public, read-only `GET /v1/repo/github/{project_id}/*` projections: pulls, one pull, full-head-SHA checks, reviews, and commits. Resolve only the workspace-root `origin` of a project, registered or implicit; accept only exact GitHub remote forms; never send credentials or `Authorization`; and add no aggregate or write route. With `[github] use_gh = true`, and only then, `github/gh.rs` asks `gh api` instead of the REST origin: GET only, through `ocean_spawn` under the same request deadline, with the owner's stored login and without `GH_TOKEN`. Preserve route-owned sanitized extractor errors, two-phase byte/field/vector bounds, Link-only pagination, full-SHA Moka singleflight caches (256 entries/60s), pinned GitHub headers, and bounded kill-on-drop git stdout handling.
- `POST /v1/longhouse/inspect` is a read-only projection of the exact ordinary preparation ranking: preserve the shared request/cwd roots/cache/cap/exact-token scorer/tie-break path, path-redacted compact response, raw-prompt/session/cwd/body non-echo (only contributing prompt terms and the additive `exact_name_phrase` flag are returned), and separation from turn execution, capabilities, models, and automatic prompt injection.
- `ocean_agent::harness_profile` owns the effective per-turn profile gates applied to `PromptControl`: hashline edits, artifact spill, code intelligence, and Minimizer M2c `command_output_minimization`. Memory remains globally registered, and stream rules / rich context remain unavailable rather than logged-only profile claims. Which profile a client has is its row in `ocean_core::clients`; admission looks up the client the turn runs as (`clients::turn_client`), so a wake gets the tools of the chat it arrives in. `Factory`, `Cli`, and `Tui` enable `command_output_minimization` by default (respecting operator kill-switch `OCEAN_COMMAND_MINIMIZATION=0`/`false`/`off`), while `Web`, `Voice`, and `Acp` leave it off unless explicitly opted in. Preserve the unknown/missing → `Cli` fallback. The Ocean Surface hosts (`surface-web`, `surface-extension`, `surface-tauri`) run one shared Leptos/WASM UI and share the Web profile. Any further external surface classification is a cross-repository policy decision.
- `observatory_auth.rs` owns the typed Axum auth-state/extractor seam: accept `Authorization: Bearer` or the `Authorization-Observer` compatibility cookie, never query credentials, and map every credential failure to 401. Startup loads the secure secret, atomically mints the private boot-bound `.ocean/observatory-token` (mode 0600 on Unix, protected owner-only DACL on Windows), mounts typed extension state, and rotates the token file every ten minutes; no public token-creation route exists, the daemon never emits `Set-Cookie`, and the signing secret is never distributed. Observer tokens are stateless bearers replayable within scope until expiry or daemon restart; their nonce provides issuance uniqueness, not one-time consumption. Any compatibility-cookie issuance and its `Secure`/`HttpOnly`/`SameSite=Strict`/scoped-Path attributes belong to the authenticated Ocean Surface proxy.
- `observatory_adapter.rs` owns the one-way bridge from the runtime `AgentTurnEvent` stream to redacted Observatory facts: content-bearing variants (text/thinking deltas, tool chunks, component/canvas/extension payloads) return `None`, tool args/output bodies and free-text errors/titles/paths are stripped by construction, and reroute/error reasons are classified to fixed codes. `begin_boot` runs before any turn can start: the restart interruption sweep (unfinished turns close as canceled), the one rewrite of the file (`compact`), and `DaemonStarted`. Nothing ever ends a chat, so `SessionCreated` is admitted as already `finished`, and a client that follows the events counts it like one that takes a snapshot. Startup then spawns the append pump off `AgentEventBus::subscribe_with_full_replay`; graceful shutdown appends `DaemonStopping`. Pump lag is `warn!`-loud because the pump is the durability path.
- `observatory.rs` owns the read-only Observatory data routes (`GET /v1/observatory/snapshot|events|replay`) behind the `ObservatoryAuth` extractor: snapshot/replay answer 410 only against the durable retention-boundary watermark (a natural log start at cursor 1 is not a crossing), with replay boundary validation and page reads in one store lock (after is exclusive, so equality at the boundary resumes cleanly); successful snapshot cursor headers come from the returned projection watermark, the SSE tail always replays from the durable store before live attach and emits explicit `reset`/`error`/`stream.gap` frames instead of silently skipping, and every response carries the manifest §7.4 no-store/X-Observatory headers. `run_retention` prunes the store hourly; `run_checkpoints` truncates the WAL every minute. The store is optional at runtime: open failure degrades routes to explicit 503, never daemon startup. The snapshot's session, turn and root ids come from the store's columns; no fact names a request yet, so `request_id` is empty. `attention` comes from `running.rs`.


### Room request-authority implementation manifest (#33)

- Base: merged canonical source; selective inputs are immutable running
  `0abb558179af3ff848d3bd19ac67aff246299ce1`. This stage restores local
  generation-bound execution, not full #22 parity or deployment acceptance.
- `room_operator.rs` owns the header-only, owner-only local operator key and
  cookie/origin refusals. Windows key storage shares Observatory's checked
  owner-only credential-file primitive; existing unsafe ACLs are refused rather
  than repaired. Header authority and Unix permissions remain unchanged.
  `room_agent_authority.rs` owns package preview,
  Local bootstrap, binding reads/authorize/reauthorize/status mutations,
  immutable admission, fixed-code audits and per-call/lifetime authority checks.
  Missing key/header is 503; invalid authority is 403. Roster, browser trust,
  network location and permission mode never substitute for this principal.
  One recorded exception (the operator's decision, 2026-10-08): any
  first-party Ocean surface the operator is signed into may act as the Room
  operator for exactly three owner routes — `PUT /v1/me`,
  `POST /v1/rooms/persistent/{key}/runs/{run_id}/permission` and
  `PUT /v1/rooms/persistent/{key}/agents/{agent_id}/settings` — by having its
  own trusted host attach the daemon's operator key: the Surface web proxy only
  for a request its password session gate admitted (never with
  `OCEAN_SURFACE_AUTH=off`), and the Tauri desktop shell natively on the
  daemon's machine (Rust side, loopback only, key never exposed to page code).
  Client-supplied operator headers are never forwarded. The daemon gate itself
  is unchanged and every other operator-gated route keeps requiring the
  operator's own credential. The Chrome extension cannot make these calls
  safely yet (no key access, no proxy session, and its origin is refused by
  design) and keeps the authority error; the TUI makes none of these calls.
  On the same terms, and only to a daemon on its own computer, the web proxy sends the
  key with `POST /v1/agent/turns`, where it is no authority and only shows that a
  person waits (`people.rs`).
  A connected device from the device list may answer room approvals through the
  device door, "always allow" included (the operator's decision, 2026-12-23), with
  `POST /v1/permissions/{id}/decision` and never with this key.
- Capture parses and hashes one immutable, complete UTF-8 relative-path byte
  map through no-follow descriptors. New local ceilings (not original behavior)
  are 10,000 directory/file entries, depth64, 8MiB per file, and 32MiB combined
  content/map-key bytes; checked arithmetic and limit-plus-one reads refuse
  overflow/growth. Reject symlinks/special files and unsupported platforms.
  Valid accepted maps keep the original definition digest bytes. No new global
  capture scheduler, dependency or semaphore is part of this stage.
  Existing `turn_limiter` supplies a new local capture/execution bound: acquire
  before capture without awaiting locks, refuse busy before admission, then
  carry one separate owned permit through queued/executing terminal settlement.
  Admission/callback clones never own capacity; previews release on return.
- `request_control.rs` adds private immutable Room/member/generation/admission/
  decision/digest/session metadata and checked registration. The request write
  lane precedes the store guard: final validation, durable allow audit and
  request visibility linearize there; audit failure leaves no queued request.
  Ordinary registrations retain `None` and existing decision-token custody.
- `persistent_rooms.rs` admits Local mention/thread, explicit and confirmed
  federated turns before convene footprint or context, uses generation-bound
  sessions, bounded projected history, exact-generation reply/failure writes,
  cancellation-aware lifetime validation and exact-Room close cancellation.
  Existing `room_create` canonicalizes supplied directory roots before persistence
  through original private `canonical_submitted_workspace_root` and a typed
  400 `invalid_workspace_root`; omitted/null roots stay unbound.
  `PATCH /v1/rooms/persistent/{key}` (`room_update`, ported from
  ocean-os#443) edits `name`/`trigger_policy`/`workspace_root` on the store's
  absent-vs-`null` double-Option contract: an absent field is unchanged, `null`
  clears the policy or unbinds the workspace, a string rebinds through the same
  `canonical_submitted_workspace_root` and frozen `invalid_workspace_root` 400,
  an unknown field is a typed `invalid_request` 400, and a policy enabling
  `on_ci_failure` is refused by the same `ci_trigger_unwired_response` create
  uses. Open rooms only (404 otherwise). The stored binding is what
  `turn_folders` names last, so binding an unbound room admits the
  invocation it refused with `workspace_unavailable` and unbinding refuses it
  again. The legacy thread-reply federation transition rule is not on this
  daemon and is not ported.
  Registry settlement owns the single terminal result; cancelled work cannot
  publish reply/failure content. New capability scheduling rechecks authority,
  including memory. Admission, issued callbacks and request registration share
  one private cancellation token; execution alone owns the capacity permit.
  Refusal/abort cancels that token, and normal/error terminal output settlement
  cancels it without rewriting the settled registry fact, so cached capability
  clones cannot schedule later I/O. An already-running memory operation is not
  atomically revoked. Preserve existing session leases and permission gates.
- `room_profile.rs` owns Stage 2b profile GET/PUT and required-slot status
  against runtime-captured config authority. `agent_mention_convening` is a
  default-off per-room boolean in GET/PUT/inspect, bound to the decision digest;
  false preserves pre-policy digests. Confirmed shared-room Agent messages
  pass their exact ledger mention IDs to the store for opt-in, binding and
  consecutive-turn checks. The existing mention dispatcher applies target
  ownership, activation and admission before starting a turn. Authorized
  outbox replies use the same confirmation path. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon p2c_agent_mentions_dispatch_only_until_the_shared_stream_cap`.
  Fresh opt-in, retained opt-in and disable decisions also require the current
  eligible room owner: Local daemon human, or credential-bound federated User/Owner.
  PUT retains the header-only operator gate (never caller-supplied owner ids) and
  pure typed shape validation; the store transaction resolves consumed decisions
  before grant-reference validation and profile writes. Exact retries remain
  no-ops after revocation; mismatched/cross-ledger retries return 409, and new
  missing/revoked references retain 400 `resource_not_found`. The fixed
  `gh:github.com` resolver checks GitHub CLI exit status asynchronously outside
  the room-store lock and discards output. Slot status projections omit resolver
  strings and credential values. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon room_profile::tests`.
  GitHub pins (#820) require one complete positive repository ID and declared
  credential slot, using the strict `github.com` remote parser; multiple
  unpinned repos and legacy unpinned remote validation remain supported.
  Fresh pin creation, retention, replacement and removal also require the
  current eligible room owner; consumed decisions retain exact-replay semantics.
  Pinned profile projections retain the ID/slot and slot metadata but omit all
  slot resolver configuration; slot status and audit records never expose
  credential values. Focused fixtures cover member refusals, owner writes,
  restart readback, whole-response redaction and each pin validation rejection.

- `room_github_read.rs` (#821) authorizes fixed GitHub GETs using the owner-local
  profile's approved repository ID, environment slot, and profile revision.
  Profile revisions and binding resume require re-grant. Provision a repository-scoped,
  read-only fine-grained PAT. Verify with the fixture-only `github_read` daemon filter.
  Module tests (#913) drive the reader against a loopback fake origin for the
  no-grant, normal, oversized and error-status paths:
  `cargo test -p ocean-daemon room_github_read`.
  `room_resources.rs` owns
  cwd/catalog selection plus scoped list/read authority and content-free audit
  callbacks. Return the stored canonical grant root unchanged to #24 descriptor
  I/O; catalog/handle issuance alone is not an in-flight operation proof. The
  Stage 2c resource-management routes add header-authorized grant/status and
  operator-preview routes; preserve the admitted-turn scope, digest,
  cancellation, and current owner/access checks. Previews capture their own
  current binding and request-lifetime token, reuse per-call checks, and never
  cancel an executing turn. All outcomes use fixed error classifications.
  Normalize grant request spelling without filesystem reads; consumed decisions
  reach transactional exact/mismatch/cross-ledger replay before mutable
  expiry/root validation. Fresh requests still reject dangerous, unavailable or
  symlinked roots. Public projections omit local roots. This does not lift
  architecture acceptance or live-migration holds.
- Approved consumer fanout: Agent `memory_tools.rs` adds a private optional
  operation callback on the opaque admitted handle, with fixed typed refusal;
  Agent `lib.rs` only reexports that interface and Agent `AGENTS.md` records it.
  Every daemon-created Room memory handle attaches the callback. Actual
  `retain`/`recall` execution checks before and after its mutex wait, then
  immediately before put or each recall page; no Room guard spans that wait;
  observed revocation refuses subsequent operations without put/scan. This
  operation-start admission does not make Room-store validation plus memory I/O
  atomic and cannot cancel an already-running synchronous operation. Preserve
  constructor/admission APIs and ordinary operator tools unchanged.
- `room_federation.rs` adds authorized reply allocation under its existing
  stable admission gate, one exact-generation store transaction and post-commit
  outbox/audit wakes. The accepted opt-in build-failure hint remains at-most-once
  with `Unknown` activation refused; CI remains marker-only. An allowlisted
  workspace row with a validated exact Room scope/sequence but invalid typed
  payload advances the durable cursor without transcript/trigger facts, so a
  poison marker cannot block subsequent rows. Store/transport faults, malformed
  envelopes and scope/id/sequence confusion keep their existing recovery paths.
  Preserve #14/#15 cursor credential, generation and cancellation rails.
- `main.rs` adds only modules/operator state/startup, the binding/explicit/close
  registered routes, matching banner/operator reference, required AppState and
  request fixtures, and meaningful original Room fixtures. No ordinary provider,
  session, prompt or authentication implementation is replaced.
- Verification: original operator/package/admission, registration linearization
  and audit rollback, activation/owner-kind/cross-Room/digest/slot refusal,
  generation-scoped history/resources/output, cancellation/close/permission,
  normal mention/thread/explicit/federated execution and exact terminal fixtures;
  new synthetic capture-bound and per-call memory-revocation checks. Root runs
  locked focused/full daemon tests, denied-warning Clippy and workspace test
  compilation remotely; independent exact-source review is required.
- Deferred: Room metrics/sampler, resource writes, retirement/summary/workspace
  bridge, client onboarding/UI, extension scheduling, Unknown build execution and
  CI orchestration. Keep #22/#48 and live migration/installation acceptance holds;
- Deferred: Room metrics/sampler, attachment context/maintenance,
  profile/resource writes,
  retirement/summary/maintenance/workspace bridge, client onboarding/UI, extension
- `local_only.rs` holds the one sentence that the owner gets when a chat begins or stops
  to stay on their own computers, as the event `ocean.local_only`, and the refusal of a
  voice conversation about such a chat (`no_voice`, 409): its model is told the chat. Both
  realtime routes ask for it before they look for a login. The rule is in
  `ocean-agent`. The daemon passes on the mark of the agent, of
  the room (`local_only` in its prefs) and of the chat that sent a message
  (`SavedRequest::local_only`). Verify with `cargo test --locked -p ocean-daemon --test
  local_only`.
- The advisor's model gives its own severity (`advisor.rs`). Do not read one from the
  words of a note.
- `room_summary.rs` owns the one summary of a room. A pass reads the last summary
  and the chat messages after `covers_seq`, never the lines that Ocean writes itself, makes one timed, permit-limited provider call
  without tools or a session, and saves the words and the new reach in one
  transaction (`write_room_summary`). It runs from `POST .../summarize`, and on its
  own (`run_summaries`, woken by `messages()`) after 200 new messages in a room
  with an active `room_history` agent. A pass that fails leaves the old summary and
  is not repeated on its own for 15 minutes. Prefer explicit `summarize`, then `fast`
  roles; otherwise preserve the bound provider/model pair. In a room that stays on its
  owner's computers a model elsewhere is refused, and no other one takes its place.
  Reject unknown/agent/system requesters before provider work, and reclassify the
  requester after it under the store guard of the write. Only a first summary may
  leave messages out, and it and every later one say so. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon room_summary`.
- Deferred: Room metrics/sampler, attachments/context,
  retirement/maintenance/workspace bridge, client onboarding/UI, extension
  scheduling, Unknown build execution and CI orchestration. Keep #22/#48 holds.

### Durable room attachment bytes

- `room_attachments.rs` owns the four durable-room attachment routes: raw upload,
  metadata list, verified download and delete. HTTP authors remain caller-asserted;
  only human roster identities may mutate, checked inside the store transaction.
- Uploads are capped at 8 MiB. Unix attachment root/room/file access uses retained
  no-follow directory descriptors; final files must be regular, bounded and match
  stored length/hash. Unsupported platforms fail closed for attachment byte I/O.
- Create private exclusive temporary files (0600), publish without replacing an
  existing id, then sync the containing directory before committing metadata.
  Failed SQL uploads unlink through the retained descriptor. Delete commits the
  row/marker first, then best-effort unlinks through captured directory custody.
- Declared content type is metadata only. Downloads use verified image signatures
  or octet-stream, always with nosniff and attachment disposition.
- Prompt/context assembly remains a dependent stage; attachment maintenance is
  owned below. Neither feature lifts live migration/installation acceptance holds.
- Verify `cargo test --locked -p ocean-daemon room_attachments::` and attachment
  store regressions; run a locked daemon/store check for interface changes.

### Room retention and orphan maintenance

- `room_maintenance.rs` owns the configured background sweep, operator-only
  `POST /v1/rooms/maintenance/run`, and bounded health/report errors. At startup and
  in every sweep it counts the attached files that are gone from disk
  (`room_maintenance.attachments_missing` in `/health`); it changes no row. Retention
  defaults off and cuts closed-room rows before reclaiming captured blob bytes.
- Uploads hold shared daemon-local publication custody from before temporary
  creation through SQL commit or rollback cleanup. Retention/GC acquire exclusive
  custody before the room-store guard. GC defers a busy publisher; no supported
  cross-process blob publisher is part of this contract.
- Fix the orphan cutoff before the pass. Directory listings are candidates only:
  recheck live room-hash ownership and attachment rows under the store guard
  through each unlink. Enumerate outside that guard; never cross an await with it.
- Reuse attachment no-follow directory capabilities. Only flat regular files are
  collectable; nested/special/symlink entries fail closed. Verify file identity,
  size and mtime before unlink, and captured directory identity before empty-dir
  removal. No recursive or path-following maintenance deletion is permitted.
- Count observed bytes only after successful unlink; report a failed durability
  barrier separately without losing successful unlink accounting. Preserve
  row-first retention and live migration/installation acceptance holds.
- Maintenance attempts retain their sweep permit through worker and join-fallback
  publication even if the HTTP waiter is cancelled. Report fixed classification,
  stage, in-progress start and complete/incomplete/unknown accounting. Keep known
  committed counts after failures; incomplete counts are lower bounds. Terminal
  publication is exactly once and must not call logging or other fallible hooks.
  Catch sweep/stage/logging panics without publishing payloads; a subsequent
  scheduler tick must recover. Each scheduled iteration runs as its own task: a
  panic outside the worker (including the join fallback) ends only that
  iteration, and the scheduler settles it once, as `panicked`/`unknown`, only if
  no worker holds custody and nothing was published. Cadence is fixed-delay and
  `next_due_at` is republished after every iteration, so a past value means the
  loop stopped. No timeout may admit overlapping blocking cleanup.
- Verify focused `room_maintenance::`, `room_attachments::` and router-contract
  tests plus locked daemon compilation; fixtures use hooks/clocks, never sleeps.
- Cleanup custody acquisition is a sweep parameter. The daemon passes
  `try_cleanup_guard` and defers a busy publisher; fixtures pass the awaited
  `cleanup_guard` because the custody lock is one per process and every fixture
  in the test binary shares it, so a tried acquisition would let a neighbouring
  fixture's upload or retention pass turn an assertion about what the sweep
  removes into a silent skip. Only the deferral fixture keeps the production
  acquisition. Do not reintroduce a hardcoded try in the orphan pass.

### Reviewed package consent manifest (ocean-private #55)

- Ported from ocean-private #59 onto the public canonical source. Targets are only `src/room_agent_authority.rs`, registered-route fixtures in
  `src/main.rs`, and this contract. This additive consent boundary follows #33;
  it does not complete client onboarding or lift #22/#48 deployment holds.
- Strict authorize/reauthorize bodies accept optional
  `expected_definition_digest`; omission and JSON null preserve legacy callers.
  Both routes require a JSON object through a map-only decoder that passes the
  original map directly to the strict DTO deserializer. Reject positional arrays
  and all other non-objects without collapsing duplicate keys into a Value.
  A supplied string must exactly match the single immutable package capture
  used for decision hashing and binding persistence. Never trim, reopen, or
  independently recapture to check it. Refuse mismatches with fixed, content-free
  `409 definition_digest_mismatch` before decision consumption, binding/audit
  mutation, or request cancellation; retain existing operator and owner policy.
- Registered production-route fixtures preview then modify disposable package
  bytes, proving stale authorize/reauthorize leave bindings, generations,
  decisions, transcript, requests and cancellation unchanged. Fresh preview
  succeeds; exact replay, conflicting decisions, legacy omission/null and strict
  malformed bodies retain their existing behavior. Future reviewed-consent
  clients must send the digest rather than falling back to legacy submission.
- Object-only repair (the second ocean-private #59 revision): the same three
  targets remain owned. Shape-correct positional-array fixtures must refuse with fixed
  `400 invalid_request`, preserving binding/generation/decision/transcript and
  a live request's cancellation state. Equivalent object controls must succeed;
  retain duplicate/unknown rejection and all same-capture/replay invariants.
- Root runs locked focused/full daemon tests, all-target denied-warning Clippy
  and workspace test compilation with both auth paths and config/XDG pinned to
  disposable absolute paths, unchanged HOME. Independent exact-head review is
  required; no store/schema, client, dependency, route or permission expansion.

### Sovereign federated own-agent consent manifest (ocean-private #62)

- Base: the reviewed package-consent section above (ocean-private #59);
  ported here from ocean-private #66. Exact targets are
  `src/room_agent_authority.rs`, registered production-route fixtures in
  `src/main.rs`, test-only federation execution fixtures in
  `src/persistent_rooms.rs`, and this contract. The accepted Surface
  [post-G3 program](../../../../apps/ocean-surface/docs/specs/2026-08-13-ocean-rooms-post-g3-product-depth.md)
  separates R5 sovereign agent custody from R6 Room administration.
- `room_owner_proof` proves node-local own-agent identity, not shared Room
  administration: in Live/Recovering federation, the stored credential must
  name an exact current User roster row with Owner or Member role. Local
  ownership/bootstrap stays unchanged and Local-only. The exact target must
  remain an Agent owned by that human with the captured local package binding.
  Missing/revoked credentials, missing/reclassified rows, Connecting/Revoked
  access and foreign ownership fail closed. Preserve existing refusal codes.
- The only three direct calls are Local/federated `target_proof` and binding
  list identity projection. Preserve its transitive preview/consent/status,
  admission, request registration/lifetime/cancellation, scoped memory/resources/
  tool authority and federated reply consumers. No role promotion, Room
  administration, store/schema, protocol, client, operator, ordinary permission,
  provider, dependency or deployment change belongs here.
- Registered route fixtures use two independent disposable node identities:
  creator Owner and invited Member with distinct owned agents. Prove own
  preview/digest consent, reauthorization, invocation/admission, status/revoke
  and generation cancellation; foreign node/agent/key/credential/roster/kind/
  package/digest/access, replay and cross-Room authority remain refused with
  appropriate no-mutation assertions. Keep existing Local/operator/permission
  and digest fixtures. Parameterize the actual fake-provider federation
  execution proof for both Owner and invited Member; make no external provider
  calls.
- Root owns the sole locked remote Cargo lane: relevant complete Room groups,
  full daemon tests, all-target denied-warning Clippy, locked workspace-test
  compilation and docs-check. Both auth and config/XDG paths are absolute
  disposable paths; HOME stays unchanged. Require independent exact-head
  review and both actual hosted builds. Native broker/served clients, actual
  two-human/two-machine R1-R7 and ocean-private #22/#48 deployment acceptance
  remain separate; the ocean-private #58 billing and original-repository
  migration holds remain intact.

### Rooms persistence migration boundary

- Preserve the accepted store/core foundation and #14–19 repairs. The scoped
  admission stage above does not establish full production parity or lift the
  live-daemon migration hold; Stage 2b profile routes do not establish resource
  writes, attachments, retirement or subsequent accepted stages.
- Create accepts the original `on_build_failure` marker hint path; its `Unknown`
  activation remains refused. Create refuses `on_ci_failure` before persistence
  because CI is marker-only. Legacy true flags round-trip, and omitted-policy
  store updates preserve them. No metadata-update HTTP route is introduced.
- Federation confirmed-message ingestion passes only the already validated
  `mention_member_ids` wire array to the normalized store rail. Never infer
  mentions from prose or replay legacy unknown metadata without exact confirmed
  event equality. Preserve the cursor operation/admission/generation guards.

- P4 room permissions, per-room agent-settings mutations (`PUT .../agents/{agent_id}/settings`, not the reader's own `PUT .../prefs`, which is per-reader room state and ungated by design) and the owner rename (`PUT /v1/me`) require the existing header-only Room operator before the body is read; daemon reachability never identifies the owner. Per-room model/instructions are immutable admission snapshots, checked again during registration and applied only through that admission. Progress and question tools write through the current admitted generation and session; parked replies re-enter that same admission before resuming. By the operator's 2026-10-08 decision, any first-party Ocean surface the operator is signed into attaches the operator key for these exact routes (logged-in Surface web proxy; Tauri shell, natively); clients without the credential, including the Chrome extension, retain the explicit authority error.

## Work Guidance

- Keep HTTP/SSE contracts stable for both `ocean-tui` and `ocean-surface`.
- Caller-submitted and resumed turns execute in the caller's cwd; never pin them to the daemon launch cwd or the first session cwd. Admitted Room turns require a usable canonical workspace or authorized default folder; unbound turns fail closed with `workspace_unavailable`. Startup still rejects repository cwd.
- Build from up-to-date `main` before daemon restarts when doing operator work.
- Prefer narrow route tests for API behavior and workspace checks before merge.
- Guard room fixtures use registered production routes and assert committed roster/transcript effects for successful native/trusted writes and denied foreign writes.

### Accepted supervision recovery manifest (#43)

- Base: canonical main `26a88ddbd16b233ebb7dfde7699c9a6e1da3e3b4`.
  Targets are only `src/extension_service.rs` and this contract. Stage A
  sections 10, 11.2 and 18 authorize the existing A2a/A2b cleanup/reconciliation
  boundary; original `0abb5581` is source evidence, not later-stage authority.
- Key retained exact process/temp descriptors by service identity; finish every
  obsolete cleanup, withhold only unproven replacements, and acknowledge the
  complete pass through the existing project-snapshot Result. Retain an
  authority-less failed stop as a blocked key rather than inventing recovery.
  Preserve same-digest restart history while cleanup delays a scope replacement.
- Cleanup proof belongs to the exact managed owner and follows its returned
  descriptors. A successful retry remains authoritative after its retained row
  is consumed; joining that owner's earlier false result must not invent an
  authority-less failure or poison a proven replacement key.
- Impose a new boot-local ceiling of 1,024 distinct owned service keys, aligned
  with the reader's service-grant count. Count the union of managed, retained
  and authority-less blocked keys; refuse only new admissions at capacity,
  never cleanup/retry or an already-owned key. Retry incomplete startup/project
  passes indefinitely with 500 ms exponential delay capped at 30 seconds, resetting on success;
  cancellation interrupts waits without abandoning native cleanup ownership.
- Repair read-only connection-temp directories only through captured no-follow
  descriptors. Keep public command/start/status APIs, unsupported-platform
  behavior, transport, lifecycle, registry and startup composition unchanged.
  Do not import registry writers/journals/markers/revision commands,
  `PackageGeneration`, `ActivityLedger`, routes, CLI or later-stage machinery.
- Fixtures use coherent synthetic registry/artifact state and real disposable
  A/B/C children to prove continued stops, unrelated starts, incomplete ACK,
  retained cleanup/recovery and circuit history. Add startup/backoff/cancellation,
  authority-less failure, owner ceiling and descriptor-bound read-only-tree
  proofs; preserve existing lifecycle/transport/group-generation fixtures.
- Root owns locked remote supervisor/project tests, daemon all-target Clippy,
  test linking and workspace test compilation with both disposable auth paths,
  config/XDG overrides and unchanged HOME. Source review remains independent;
  parent #28 and live migration #22 remain open.

### Internal A3a implementation manifest (#52)

- Base: canonical main51 `d1220f53fccbef0dc5902ec1732e93db526ea439`,
  with accepted Phase 1 `77630bdaccb2829c45b0f137e3750d2ec089d212`
  verified in its ancestry. Exact paths are `src/extension_registry.rs`,
  `src/extension_registry/transaction.rs`, its new child contract, this
  contract and the parent crates ownership cell. Stage A sections 5, 6, 12,
  13.1, 14, 17, 18, 19.4 and 21 authorize this complete internal A3a slice.
- Reuse one schema/validation authority by extracting the current lock-owned
  reader without changing semantics. Preserve every old reader, marker, heap,
  entry-admission, digest and Windows fixture. Select only earlier A3a
  `7804b39f` transaction source; exclude later original Git acquisition,
  activity-ledger/reconciliation binding and A5 composition.
- Implement typed local acquisition/install/update/trust/enable/disable/remove,
  expected revisions, strict journals, complete publication and recovery,
  all section 12.4 retention and exact native authority confirmation. Four
  acquisition permits are globally process-wide; canonical-root accounting
  disappears when idle. Persistent descriptor-verified config-parent shared
  acquisition/exclusive sweep custody protects live bootstrap/quarantine bytes
  across processes; local sweep waits and OS custody waits refuse after 250 ms.
  Unsupported directory-sync barriers are failures, with known commit evidence
  retained and no successful durable acknowledgement without all barriers.
  Source acquisition stays outside the 250 ms exclusive publication lock.
- Opaque trusted stopped-package input and supplied registered-project ids are
  internal preconditions only. No AppState, startup, supervisor, route/CLI,
  Git, new dependency, crate, credential or database change belongs here.
- Preserve all 22 original synthetic A3a fixture groups and add global/alias
  capacity, journal hash/checked-revision and truthful committed-recovery
  assertions. Fail closed with unknown facts when proof is corrupt; never
  invent an effective old revision. No package code may execute.
  Include real separate-process acquisition/sweep/crash recovery and synthetic
  lock-shape, bounded-wait and pre/post-commit durability-failure fixtures.
- Root owns locked remote checks, independent review, exact integration and
  both hosted build jobs. This source does not claim A3a acceptance, later
  stage authority, production activation or release of migration hold #22.

- Persistent-room list `read_states.latest_seq` is the latest visible conversation
  sequence for Local rooms (`room_latest_attention_seq`). The room-list fixture
  uses the store's admission writer to verify routine audits preserve the Local
  attention frontier. Live/federated summaries retain their
  confirmed global frontier. Transcript pagination/SSE and read cursor PATCH still
  use the full durable sequence. Deploy with Surface's matching attention filter.

## Room agent prompt and state

- `room_prompt.rs` alone decides what a woken agent reads. `invocation_only` gets the
  message that woke it and the one it answers. `room_recent` adds pinned notes, file
  names and sizes, the thread and the newest messages, within 24,000 characters
  around the message that asks, which is never cut. Only `room_history` gets the
  summary, because it covers messages the others may not read; pinning the summary
  does not change that. What seldom changes stands first and the run number last,
  because providers cache the beginning. Verify with
  `cargo test --locked -p ocean-daemon --bin ocean-daemon room_prompt`.
- `room_agent_authority/states.rs` works out the `state` of an agent on every read of
  its binding (folder missing, unreadable or changed, model unavailable, suspended,
  revoked); nothing stores it. Admission refuses with the same rules, and each
  refusal leaves one line in the room. Only a room that is still connecting refuses
  without one (`room_connecting`): that says nothing about the agent. A scheduled wake
  that needs a person or its disk first (`TickSkip::Missing`, `Refused`) is tried again one cadence
  later, not every pass; what `ApiError::passes_by_itself` names keeps the wake due.
- `room_agent_authority/renewal.rs` approves a changed folder again, for one room
  (`.../reauthorize`) or for all that wait (`/v1/rooms/agents/{package_id}/renewal`).
  Rights that a request does not name stay (`Rights::kept`, which the preview shows
  as `kept_grants` for clients that name them all); it never adds one, and a paused or
  revoked agent does not come back this way. The daemon keeps the names and hashes of
  the files behind an approval, never their words. Verify with `cargo test --locked
  -p ocean-daemon --bin ocean-daemon room_agent_authority`.

## Scheduled wake prompts

`RoomAgentAdmission.trigger` carries the admitted trigger into `room_prompt::compose`.
Scheduled turns follow standing room instructions, use transcript rows only as
context, and never mark the durable transcript anchor as a mention. Mention
prompts retain their existing behavior. Both prompt kinds include a `Room agent run: <run_id>`
line outside the transcript so Surface can locate steps without treating scheduled
anchors as mentions or confusing ticks that share an anchor. Verify with
`cargo test --locked -p ocean-daemon --bin ocean-daemon room_prompt_distinguishes_scheduled_wakes_from_mentions -- --test-threads=1`.

## AgentsWorld floor levers

On the Foreman's home daemon, set `OCEAN_AGENTSWORLD_URL` to its floor's
loopback control API. Declare the desired capabilities in the agent package
and approve the same names in the seated agent's Room binding. The declared list
also limits the agent's direct turns, which get no floor lever, so list the tools
those need as well. The local
operator who owns the seat can grant `agentsworld_status`, `agentsworld_list_jobs`,
`agentsworld_job`, `agentsworld_stop_job`, `agentsworld_retry_job`,
`agentsworld_answer_job`, `agentsworld_land_pr`, `agentsworld_pause_all` and
`agentsworld_resume_all`, including for a seat in a federated Room. Floor levers share the admitted turn
tool handle with granted outbound tools and are available without a writable
local thread.

`room_tools/agentsworld.rs` rechecks seat and owner authority against the live
generation. It caps dispatch at 20 per package per rolling hour on the home
daemon, shared across rooms and reset by a daemon restart. It sends the roster
display name to AgentsWorld, which records applied mutations, and records
dispatch and refusal audits in Ocean's Room store. Stop, answer, land and
floor-wide pause use explicit operator approval. PRs go through the floor's
land operation and its CI gates. An accepted queued command reports pending.
Validate with `cargo test --locked -p ocean-daemon --bin ocean-daemon agentsworld_floor -- --test-threads=1`.

## Verification

- Legacy Chromium URL filtering and frame timestamp tests live in
  `browser_stream.rs`. `GET /v1/browser/screencast` takes an optional
  `session_id` query and `POST /v1/browser/input` an optional `session_id`
  field. A named session attaches only to that session's live profile
  (`attach_running_dir`); an unknown id answers `no-browser`. Omitting it
  follows the active session, or the shared profile while agents still share
  one Chrome. Idle session browsers are reaped until shutdown, and graceful
  exit calls `shutdown_browsers`. Before its first browser the daemon calls
  `ocean_browser::remove_leftovers`, which ends the Chromes and deletes the
  `ocean-chrome-<pid>-*` directories in the temp directory and in
  `<state dir>/browser-files` whose Ocean is gone, and `remove_old_files`, which
  deletes the files that chats downloaded more than seven days ago; it
  signals a process only when that exact folder is its `--user-data-dir`. Run `cargo test --locked -p ocean-daemon --bin ocean-daemon --features legacy-chromium browser_stream`;
  without the feature, the filter runs against `browser_stream_stub.rs` instead.
  Per-session tab isolation and profile cleanup: `cargo test -p ocean-runtime --features legacy-chromium --test browser_isolation`.

- `cargo test -p ocean-daemon observatory_adapter::tests` checks the adapter's
  redaction and fixed reroute codes, including case-insensitivity and precedence.

- `cargo test -p ocean-daemon filesystem` checks sandbox error messages and
  endpoint statuses, the file error envelope, capped reads, and the private
  credential names and folders, among them the daemon's own config and state
  folders, that `/v1/fs/file` refuses (403, present or missing) and
  `/v1/fs/dirs?files=1` omits, judged by requested name and canonical target
  (`ocean_core::private_files`, `ocean_runtime::private_files`).

- Room skill-layer fixtures in `room_agent_authority.rs` capture and resolve
  packages from their own temporary agents root, never installed agents or
  process-wide configuration. Run the two `skills_layer_` tests individually
  with `cargo test --locked -p ocean-daemon room_agent_authority::tests::<test_name>`.

- `room_agent_schedule.rs` persists a new schedule's initial deadline before
  evaluating its first tick. Polls and daemon restarts reuse that position;
  stale-generation or failed initialization writes must not dispatch a wake.
  A wake that cannot run now stays due for the next pass. Only one that needs a
  person first moves on by one cadence, uncounted, so the room gets one refusal
  row per planned wake.
  Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon room_agent_schedule::tests:: -- --test-threads=1`.

- `cargo test --locked -p ocean-daemon --bin ocean-daemon steer -- --test-threads=1`
  covers fenced admission, replacement, queue limits and outcome reconciliation.

- `cargo test --locked -p ocean-daemon legacy_prompt_terminal -- --test-threads=1`
  — legacy guard panic, dropped-handler, pre-poll abort, cancellation, disarm,
  same-ID replacement isolation for cleanup/completion/attachment, and both
  handler wiring regressions (issues #248 and #390).

- All infinite SSE responses must use `sse_until_shutdown` with the daemon token,
  including Observatory live tails and browser screencasts in both default and
  `legacy-chromium` builds. Otherwise open views block axum graceful shutdown
  before supervised draining can start. `ObservatoryServices` carries the same
  boot-wide token as `AppState`; the legacy browser producer also observes it.
- `cargo test --locked -p ocean-daemon graceful_shutdown_completes_with_live_sse_connection -- --nocapture`
  and the same command with `--features legacy-chromium` before the test filter
  — real sockets hold all four event/Observatory/browser SSE routes open while
  the server shuts down.

- `cargo test -p ocean-daemon session_detail_http_ --locked -- --test-threads=1`
  — registered-route absence, corrupt/non-file storage, retained bytes, successful
  transcript/active-turn projection and workspace-scope fixtures.

- `cargo test -p ocean-daemon required_named_agent --locked -- --test-threads=1`
  — preflight changes, immutable capture and pre-lifecycle refusal fixtures.
- `cargo test -p ocean-daemon turn_agent --locked` — a wrong or broken agent on
  every route, a blank name, and an agent's own tool and permission limits.

- `cargo test -p ocean-daemon room_summary --locked -- --test-threads=1`
- `cargo test -p ocean-daemon identity::tests --locked -- --test-threads=1`

- `cargo test -p ocean-daemon provider_auth:: --locked -- --test-threads=1`

- `cargo test -p ocean-daemon bus::tests::`
- `cargo test -p ocean-daemon fulfillment -- --nocapture`
- `cargo test -p ocean-daemon cors::tests:: -- --nocapture`
  covers `BrowserOrigins::trusts` directly for built-in origins, lookalike
  hosts, and case-insensitive operator allowlist entries.
- `cargo test -p ocean-daemon host_guard:: --locked -- --test-threads=1`
- `cargo test -p ocean-daemon cross_site_write:: --locked -- --test-threads=1`
- `cargo test -p ocean-daemon startup::tests::allowed_hosts_ --locked -- --test-threads=1`
- `cargo test -p ocean-daemon component_event_ -- --nocapture`
- `cargo test -p ocean-daemon event_adapter::tests:: -- --nocapture`
- `cargo test -p ocean-daemon extension_ -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon extension_registry::transaction::tests::a3a_ --locked -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon extension_registry:: --locked -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon registry_entry_ --locked -- --test-threads=1`
- `cargo test -p ocean-daemon extension_service:: --locked -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon --locked --no-run`
- `cargo test --locked -p ocean-daemon --bin ocean-daemon extension_registry::startup_tests` and `cargo test --locked -p ocean-daemon --test extension_startup`
- `cargo check --locked -p ocean-daemon --target x86_64-pc-windows-gnu` compiles the whole daemon for Windows on Linux, with the packages `mingw-w64` and `nasm`. The probe for Windows in the release workflow builds and starts it there.
- `cargo test -p ocean-daemon fs_ -- --nocapture`
- `cargo test -p ocean-daemon metrics::tests:: -- --nocapture`
- `cargo test -p ocean-daemon model_catalog_ -- --nocapture`
- `cargo test -p ocean-daemon model_roles_ -- --nocapture`
- `cargo test -p ocean-daemon role_resolution_ -- --nocapture`
- `cargo test -p ocean-daemon session_config_ -- --nocapture`
- `cargo test -p ocean-daemon unresolved_role_executes_global_and_turn_started_matches_it_despite_session_pin -- --nocapture`
- `cargo test -p ocean-daemon project -- --nocapture`
- `cargo test -p ocean-daemon recall_registry -- --nocapture`
- `cargo test -p ocean-daemon recall_route -- --nocapture`
- `cargo test -p ocean-daemon request_ -- --nocapture`
- `cargo test -p ocean-daemon permission_ -- --nocapture`
- `cargo test -p ocean-daemon persistent_room_http_ -- --nocapture`
- `cargo test -p ocean-daemon room_read_cursor_ --locked -- --nocapture`
- `cargo test -p ocean-daemon room_ -- --nocapture`
- `cargo test -p ocean-daemon room_resources::tests --locked -- --nocapture`
- `cargo test -p ocean-daemon room_reviewed_digest_ --locked -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon room_sovereign_ --locked -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon p2c_ --locked -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon at_mention_queues_turn_and_posts_reply_back -- --nocapture`
- `cargo test -p ocean-daemon closed_persistent_room_preserves_audit_http_asymmetry -- --nocapture`
- `cargo test -p ocean-daemon workspace_policy::tests:: -- --nocapture`
- `cargo test -p ocean-daemon yolo_settings_ -- --nocapture`
- `cargo test -p ocean-daemon longhouse_inspect -- --nocapture`
- `cargo test -p ocean-daemon longhouse_preparation_ -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon longhouse_topic_projection_ -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon longhouse_governance_control_ -- --nocapture --test-threads=1`
- `cargo test -p ocean-agent harness_profile -- --nocapture`
- `cargo test -p ocean-daemon router_contract -- --nocapture`
- `cargo test -p ocean-daemon github::tests -- --test-threads=1`
- `cargo test -p ocean-daemon observatory_auth -- --nocapture`
- `cargo test -p ocean-daemon observatory:: -- --nocapture`
- `cargo test -p ocean-daemon persistent_rooms -- --test-threads=1`
- `cargo test -p ocean-daemon room_wire_fixtures` (`OCEAN_UPDATE_WIRE_FIXTURES=1` regenerates `tests/fixtures/room-wire/`; then `cargo test -p ocean-surface-ui wire_fixtures` from `apps/ocean-surface`)
- `cargo test -p ocean-daemon room_create_holds_unwired_flags --locked -- --test-threads=1`
- `cargo test -p ocean-daemon`
- `cargo check --workspace`
- Manual daemon health check when route/startup behavior changes: `curl http://127.0.0.1:4780/health`

## Child devlog Index

- `tests/loopback/mod.rs` — `free_address()`, the address for every real daemon
  that a test starts. A test never binds a port to reserve it for its daemon.
- `tests/voice_speech/openai_client.rs` — OpenAI STT multipart, loopback HTTP
  and structured failure classification fixtures, including credential redaction,
  deferred builder failures and invalid UTF-8 → `src/voice_speech.rs`.
- `tests/voice_speech/stt_fallback.rs` — `POST /v1/voice/stt` handler-level
  fallback order fixtures (xAI first, OpenAI fallback on missing xAI key / 5xx /
  transport error, no fallback on 4xx, 503 naming both missing credentials,
  provider logging) → `src/main.rs`. For a refused connection, keep a bound
  `TcpSocket` that does not listen: another test can get the port of a dropped
  listener.

- [Call HTTP adapters](../../docs/specs/2026-12-15-ocean-daemon-calls-extraction-manifest.md) and
  [call sessions](../../docs/specs/2026-12-15-ocean-daemon-call-session-extraction-manifest.md) → `src/calls.rs`.
- [LiveKit room token extraction](../../docs/specs/2026-12-15-ocean-daemon-livekit-room-token-extraction-manifest.md) → `src/calls.rs` with parent filters `token_handler_`, `call_room`, `publish_` and `router_contract_`.
- `src/calls.rs` — `spawn_call_session` handles lease handoff, credential gates,
  tap lifetime, STT selection, mute policy and connection-failure end events.
  The lease and `DaemonTurnRunner` live alongside it. Keep the registry field,
  `BusSink`, persistence retries, outbound and webhook handlers and
  characterization tests in `src/main.rs`.

- `tests/model_load/local.rs` — direct model-name and endpoint URL guard tests,
  local preload admission, background completion,
  concurrent-load conflicts, slot release on success/failure, independent roots,
  failure tracing and redaction fixtures → `src/model_load.rs`.
- `tests/model_load/mesh.rs` — mesh-peer routes, `/api/tags` probe and
  post-probe status and shared local/peer root conflict fixtures → `src/model_load.rs`.

- `src/extension_registry/` — everything that changes extensions: the registry transactions, recovery and retention, the change routes, and their fixtures → `src/extension_registry/AGENTS.md`

- `tests/fixtures/bedrock-room-events/{room-event-actions.json,vendored-from.json}`
  retain exact immutable0abb fixture bytes and historical producer revision
  `1c2e2993` / `2026-08-31` provenance. These pin the workspace-producer action
  subset, not the full Room stream or a fresh upstream export. No vendor script
  or additional producer source is imported.

## PR #552 conflict reconciliation

Scheduled wakes retain the no-trigger-row sentinel and top-level output from
main while using the scheduler's explicit admission trigger, quiet hours and
stable run-id prompt correlation. Schedule admission reads one settings snapshot
for both the gate and prompt overlay; an owner schedule permits waking even under
explicit-only traffic activation. Verify with `cargo test --locked -p ocean-daemon
--bin ocean-daemon schedule -- --test-threads=1`.

Issue #672 keeps the `room_tools.rs` fixtures aligned with the scheduler's
optional trigger/thread sequences and requires owned Axum fixture captures.
Verify test-target compilation with
`cargo test --locked -p ocean-daemon --no-run`.

Issue #811 admits granted `file_issue`, `room_post` and `web_fetch` on
federated turns through the same daemon-owned tool handle used for local
threaded turns. Federated final replies still use the outbox. Validate with
`cargo test --locked -p ocean-daemon --bin ocean-daemon federated_turn_offers_and_enforces_outbound_grants`.

Issue #693 keeps `room_tools.rs` outbound URL validation platform-independent:
`web_fetch` refuses the full IPv6 unique-local range, alongside the existing
loopback and link-local checks. The existing private IPv4 allowance remains.
HTML tag removal retains word separation, matching the builtin fetch tool.
Verify with `cargo test --locked -p ocean-daemon room_tools::tests::outbound_url_and_argument_policy`.

Issue #1238 adds direct, network-free tests for `bounded_text`, `url_ip_host`,
and `is_loopback_host`. Verify with `cargo test -p ocean-daemon room_tools`.

Issue #1986 directly tests `RoomTurnBinding::require_grant` for granted and
ungranted capabilities and cancellation overriding a grant. Verify with
`cargo test -p ocean-daemon room_tools::`.

Issue #692: outbound Room tool fixtures must persist the Human owner, bootstrap
the package-derived Agent and its attribution, then authorize the explicit
capability grants against the package declarations. Memory and bootstrap-route
fixtures seed a daemon owner matching their local Human participant. Keep
fixture network calls confined to disposable loopback listeners. The memory
callback fixture offers both memory verbs with a static catalog ceiling so
discovery does not intercept them. Compare the non-member room's transcript
against its baseline (which includes join markers), count the initial post
toward the daily cap, and expect an empty effective device grant array after
registry removal. The six named tests in #692 are the narrow validation;
#682 skip-list removal remains with the authorized workflow change.

Issue #696: the Longhouse cap, query-to-fetch, and cwd workflow-match fixtures
run their exact named test in a child test process with disposable home/native
skill and config roots and a fresh cwd. This avoids changing
HOME in the parallel parent harness. Prompts explicitly name the candidates
under Longhouse's strict-majority name gate. Check each individually via
`cargo test --locked -p ocean-daemon tests::<test_name>` with
`skills_query_honors_top_n_cap`, `skills_fetch_returns_full_body_for_a_queried_id`,
and `workflows_prepare_returns_matching_workflows_from_cwd`.

Issue #531/#732: skill query/fetch and prepare/inspect/workflow take the folders that count
from `ocean_agent::skills::roots`,
which reads the grants of `AgentRuntime::config_dir()` anew for each request, so a
removed grant works at once. Fetch reads only a file that the list for this request
has. It answers 409 with a structured origin for a file that is no usable skill;
query returns the same as strings. Neither says what such a file holds. OpenCode
project origins are `project_open_code` on the wire. Validate offline with
`cargo test --locked -p ocean-daemon --bin ocean-daemon project_compat_skill`.

Issue #655 persists ordinary and legacy turn admissions before advisory
preparation or task handoff. Room admission records the trigger under the
generation's session lease before creating the work card or spawning execution.
Terminal guards settle only their session/request marker, and dropped work
reacquires the lane before settling. Check with the `durable_daemon_admission`,
`legacy_prompt_terminal`, `turn_terminal_guard`, and Room capacity, cancellation
and successor-card binary test filters.

Issue #1037 adds `tests/event_resume_proxy_e2e.rs`, driving the real
`ocean-daemon` binary behind the real `ocean-surface-proxy` router
(`build_contract_test_app`) with a loopback Chat Completions stub to verify
session-scoped `Last-Event-ID` resume, cross-session isolation, `reset_required`
unknown-anchor gap delivery, and that an unscoped stream receives no session
frames. Verify with
`cargo test --locked -p ocean-daemon --test event_resume_proxy_e2e`.

Issue #2218 (part of #2199) adds the soak fault-injection harness core:
`tests/soak/mod.rs` plus the `tests/soak_faults.rs` target. It spawns the real
daemon binary against a loopback Chat Completions stub, injects one `Fault`
(Restart, SleepWake, ModelReload, NetworkLoss) at a
time on a seeded virtual-second `Schedule` (`OCEAN_SOAK_SECS`, default 150;
`OCEAN_SOAK_INTERVAL_SECS`, default 30; `OCEAN_SOAK_REPORT_DIR` keeps the JSON
report), and classifies each result through `/v1/agent/events` `Last-Event-ID`
replay as `Resumed`, `Escalated`, or `SilentStall`. The soak fails on any
`SilentStall`. Run it with `cargo test -p ocean-daemon --test soak_faults`: the
default schedule has every kind of fault once and never sleeps between them.
Only the `#[ignore]`d `long_soak` test paces its schedule in real time, for 8h or
more; see `docs/RELIABILITY_SOAK.md`.

Issue #2219 adds the real `Restart` and `NetworkLoss` faults to that harness
(`RestartFault`, `NetworkLossFault`). The model stub sits behind a controllable
loopback `Proxy`; `DaemonControl` SIGKILLs the daemon child by PID and respawns
it on the same state dir and port. Restart is `Resumed` when the one
`ocean.turn_continued` continuation streams the reply once, `Escalated` when the
interrupted turn shows `daemon_restarted` on the session. Network loss is
`Resumed` when the turn after an idle outage completes, `Escalated` when an
in-flight turn ends with a visible provider failure and the next turn completes.
Run them with `cargo test -p ocean-daemon --test soak_faults -- restart network`.

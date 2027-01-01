# Ocean OS architecture

Status: implemented current-state architecture. Package-level ownership and
narrow validation live in [`../crates/AGENTS.md`](../crates/AGENTS.md); this
document explains composition and state flow without duplicating all 25 package
rows.

## Runtime model

Ocean OS is one local runtime with multiple clients.

```text
TUI / CLI / ACP / Ocean Surface
        |
        | HTTP requests + session-scoped SSE
        v
  ocean-daemon (:4780)
        |
        +-- ocean-agent -------- sessions, prompt assembly, capabilities
        |       |
        |       +-- ocean-runtime ---- agent loop, tools, permissions, halt
        |       +-- ocean-mcp -------- external MCP tools
        |       +-- ocean-plugin ----- subprocess plugin tools
        |       `-- ocean-hooks ------ hook protocol/config substrate
        |
        +-- ocean-providers ---------- model catalog, auth, readiness
        +-- ocean-protocol ----------- provider requests/streams/retry
        +-- ocean-store -------------- durable local rooms
        +-- ocean-memory ------------- local typed memory
        +-- ocean-longhouse ---------- council/quorum/title coordination
        +-- ocean-skills ------------- skill and workflow lists, choice for a prompt
        `-- ocean-browser/ocean-call - legacy browser (default-off feature) and optional call capabilities
```

The daemon composes these packages in-process. It does not shell out to another
agent runtime. Clients do not call providers or execute tools themselves.

## Authority and state ownership

| State or decision | Owner | Notes |
| --- | --- | --- |
| HTTP routes, middleware, live request registry, event buses, metrics, runtime composition | `ocean-daemon` | Long-running service and only first-party HTTP/SSE authority; cohesive private leaves are being extracted under the active daemon mission |
| The owner's connected devices and what each may do, and the machines that joined | `ocean-daemon` | `devices/devices.json` in the state folder, `devices/alert-key.pk8`, which signs the devices' alerts, and `devices/keys/<id>`, Ocean's private key for each machine; one-time codes and waiting requests only in memory. A turn keeps the id of the device that sent it, and ends with it |
| Whether connected devices can come in | `ocean-daemon` | `device-door.json` in the config directory; a second listener on `127.0.0.1:4783`, closed until the owner opens it |
| Product sessions, transcript/history persistence, workspace rebinding | `ocean-agent` | Shared by every client; no client-local session authority |
| Messages and tasks between sessions | `ocean-daemon`, saved by `ocean-store` | Built: turns that programs, the terminal and the web app send with a `message_id`, tasks to helpers, questions, notes, jobs (commands that go on in the background) and waits, which agents reach through the session tools; [`SESSION_MESSAGES.md`](SESSION_MESSAGES.md) marks what is built and what is still planned |
| Provider rounds, tool execution, permission waits, cancellation | `ocean-runtime` | Receives capabilities assembled by `ocean-agent` |
| What each tool call changed in a project, and taking it back | `ocean-runtime` | Private Git repositories in the daemon's state folder; see [Undo record](OPERATIONS.md#undo-record) |
| Approval answers, and what "always allow" covers in a run | `ocean-daemon` | In memory, with the run; from the screen that started it or a connected device |
| Product session/turn/event wire vocabulary | `ocean-agent-sdk` | Used by daemon and first-party clients |
| Lower-level daemon control/event vocabulary | `ocean-core` | Legacy/control paths and shared leaf types |
| Provider request/stream encoding | `ocean-protocol` | Anthropic, OpenAI/Codex-compatible, and Gemini paths |
| Model aliases, credentials, routing, readiness | `ocean-providers` | Separate from provider wire encoding |
| Durable local rooms/rosters/transcripts | `ocean-store` | SQLite-backed daemon state |
| What each request to a model used and cost | `ocean-daemon`, saved by `ocean-store` | Measured where every request leaves, `ocean_protocol::stream_simple`; `usage.db`, see [What requests use](OPERATIONS.md#what-requests-use) |
| Who goes first when turn slots, a limited login or the processor are short | `ocean-daemon` decides whether a person waits; `ocean-protocol` and `ocean-spawn` act on it | In memory; see [People first](OPERATIONS.md#people-first) |
| What a repository defines, and the code that a task names | `ocean-code`; `ocean-agent` decides which chats begin with it | One SQLite file for each repository in `code/` in the state folder, made again when it is gone; see [Starting code](OPERATIONS.md#starting-code) |
| What a command may do outside its project | `ocean-spawn` builds the wall, `ocean-agent` decides which turns have one, `ocean-daemon` counts what it saw | Off unless `[walls]` asks for it, and it only records; `walls/` in the state folder, see [Walls around commands](OPERATIONS.md#walls-around-commands) |
| Agent/operator memory rows | `ocean-memory` | Shared Bedrock knowledge remains external |
| Quorum, councils, titles, escrow, recall/revocation | `ocean-longhouse` | Daemon still owns execution and permissions |
| Which skills there are, and which a prompt names | `ocean-skills` | Read from folders into memory, not saved; `ocean-agent` decides which folders count for a turn |
| Product rendering and interaction | clients | TUI or sibling `ocean-surface`; no runtime authority |

## Product turn flow

First-party surfaces create or select a session before steering it:

```text
1. POST /v1/agent/sessions
2. GET  /v1/agent/events?session_id=<id>
3. POST /v1/agent/turns
4. daemon binds session/cwd/model/profile and starts one runtime turn
5. runtime emits text, tool, permission, component, and completion events
6. daemon streams the session-scoped projection to attached clients
7. ocean-agent persists the completed session/history
8. `Stop` hooks can send the model back to work before the turn is released
```

The owner's hooks are told about most of these steps, and some can stop one. `ocean-hooks`
says what a hook is and runs it. `ocean-agent` knows when something happens:
`step_hooks.rs` has the hooks that a turn waits for, and `turn_hooks.rs` those that nobody
waits for. The runtime loop calls them through its `ToolHooks` trait, next to the
permission policy. A turn reads its hooks from `ocean.toml` once, when it starts. What a
`Stop` hook adds runs under the same session lock and is a part of the same turn. Without
hooks, none of this costs anything but the look at the file. `hook_log.rs` keeps the last
runs for `GET /v1/hooks`. See [Hooks](HOOKS.md).

`AgentTurnRequest` is defined in `ocean-agent-sdk`. Its current optional controls
include project binding, named agent selection, model/role, thinking level,
images, permission decision token, client context, and advisor control. Read the
type rather than copying its full field list into client documentation.

The lower-level `/v1/events`, request, permission, and legacy session routes remain
compatibility/control surfaces. `POST /v1/prompt` and `POST /v1/requests` are
deprecated. New product clients use the session-scoped agent API.

## Session and workspace invariants

- A session has one daemon-owned transcript and persistence record.
- A turn binds to a caller cwd/project under daemon policy; the daemon itself
  runs from a neutral cwd so fallback cannot bind to this repository.
- Same-session load → run → save is serialized to prevent transcript corruption.
- Explicit resume and create behavior stay distinct; an unknown explicit session
  must not silently fork.
- Images remain in raw messages while lightweight session projections avoid
  copying encoded image bytes.
- Two clients share a conversation only by attaching to the same session id.

See [`OCEAN_WORKSPACE_BINDING.md`](OCEAN_WORKSPACE_BINDING.md).

## Tools, capabilities, and permissions

`ocean-agent` assembles the capability registry for a turn from built-in
runtime tools plus configured MCP and plugin providers. `ocean-runtime` exposes
schemas to the selected model, executes calls, records results, and applies
permission/cancellation policy.

The Kimi K3 series uses Moonshot's request-scoped dynamic declarations
instead of sending the complete registry globally. A synthetic `search_tools`
call deterministically loads up to eight matches at a time. Durable results keep
names but omit schemas/descriptions; each runtime invocation reconstructs the
session's ordered declaration epochs from transcript truth under a sixteen-tool,
512-KiB ceiling. Epochs remain separate after their search result and before
later calls so resumed turns preserve visibility and cached prefixes. If
compaction removed a result but retained a historical call, its schema is
fallback-anchored immediately before that call. Final synthesis retains those
historical declarations for provider-valid replay, sends `tool_choice: "none"`,
and the runtime refuses any call in it. The runtime also rejects calls that
were not actually offered in that round, so a model cannot search and execute a
newly discovered target in one batch. Loaded real tools still cross the ordinary
permission, cancellation, concurrency, and result-persistence boundaries. Other
models retain the static tool request shape and fail closed if given K3-only
dynamic declarations. With nine or more tools they get the essential
ones (`read`, `bash`, `edit`, `write`, `glob`, `grep`, `jobs`, `wait_for`, `session_send` and `session_ask`), `search_tools` and
`call_tool`: a search result in the conversation holds the definitions, and `call_tool` runs them, so the cached start of a request stays the
same. The two OpenAI routes, and models with a context window under 64K tokens,
list what a search found in the next round instead.

Mutating tools are gated by default. A client may carry a per-turn decision
token so approvals cannot be replayed by an unrelated localhost observer.
Trusted bypass modes are explicit operator choices; documentation and surfaces
must never imply a silent allow.

Each Unix shell command runs in a Unix session of its own, without a controlling
terminal. Halt/timeout/drop kills the ordinary descendant tree before the direct
child is reaped. Deliberately re-sessioned descendants and non-Unix tree
termination are outside that contract. In a chat with a person each command is a
[job](SESSION_MESSAGES.md#jobs): a small program of Ocean's own runs it and keeps what it
prints, so the command can go on when its call, its turn or the daemon ends. Without
jobs, as for a worker, a background process that outlives its shell goes on when the
call has returned. If it keeps the output open, the call returns one second after the
shell has ended, and the daemon goes on reading that output into a log.

## Events and retention

Live runtime events are delivered to the daemon for the active turn. The daemon
maintains a replay buffer for reconnecting clients with two ceilings:

- 2,048 retained events;
- 32 MiB of serialized retained payload.

An oversized event is still delivered live but is not retained for replay. This
bounds replay memory without truncating the active stream. The per-turn
runtime-to-daemon MPSC remains a separate live-queue design concern tracked in
[`../ROADMAP.md`](../ROADMAP.md).

## Clients, profiles and named agents

A turn's `client_type` names the program that sent it. What a name means is one
row in `ocean_core::clients`: its flag, whether a person types there, where its
chats stand in a list, its harness profile, whether anybody can answer a
question, whether Ocean may go on with its chats by itself, and what the agent is
told about it. Titles, chat lists, tools and the prompt all read that row. A name is
only what the sender calls itself, so no permission depends on it.

A chat can give tasks to [helpers](SESSION_MESSAGES.md#helpers), which are sessions of
their own under the name `ocean-helper`. They only read, and their results and
[questions](SESSION_MESSAGES.md#questions) wake the chat.

A chat keeps the name of the client it belongs to. Only a client that a person
types in takes over a person's chat. A wake (`agentsworld-wake`,
`ocean-daemon-restart` for a turn the daemon carries on after a restart, and
`ocean-wake` for one it starts because a [job or a helper of the chat has
ended](SESSION_MESSAGES.md#wakes)) runs as the chat it arrives in: name, client text and tools stay, and so does the cached
start of the prompt. Two kinds of tools are the exception, because each call needs an
answer that only the person can give: a Surface chat has structural edits only in turns the
person sent, and a chat has the [owner's machines](DEVICE_ACTIONS.md) only in those. What a
provider caches begins with the tools, so a wake in a chat that has one of the two reads
the whole chat without the cache.
`GET /health` reports the level of names a daemon knows as `clients`.

What the agent is told is a short text of facts, `ocean-core/src/clients/*.md`:
who reads the chat, on what screen, and what that screen draws. It is the
"Current client" section of the system prompt and ends with "Nobody can answer
here." where the row says so. When to ask and which tool to use is not its
subject; the base prompt and the tools say that. A name without a row is told
only that the client is new, and the name itself never reaches the prompt. A native CLI
(Grok, Cursor, Antigravity) does not get the lines about components and browser tools.

An operator can replace the text of a client that has a flag, without a rebuild:
a non-empty `assistants/<FLAG>/system.md` in the daemon's configuration folder
takes its place from the next turn on. `OCEAN_ASSISTANTS_DIR` overrides the
`assistants` folder. `client_profile` in the session detail says which text the
most recent turn was given: the client's name, `built-in` or `file`, and the
first eight digits of the text's SHA-256.

Named folder-as-agent turns add the instructions of the agent folder selected by
`AgentTurnRequest.agent`; discovery is exposed through `/v1/agents`. A name that
does not resolve refuses the turn. Runtime tool and permission enforcement
remains in Ocean OS regardless of what these texts say.

`surface-web`, `surface-tauri` and `surface-extension` have the same Web harness
profile and describe their screen in the same words, since all three host the one
shared Leptos/WASM Surface.

## Other daemon domains

The daemon also exposes current route families for:

- models, projects, filesystem views, browser stream/input, memory, and LSP;
- persistent rooms and independent LiveKit token minting;
- the owner's connected devices: the list, the one-time code, the yes and the
  door they come through;
- render-protocol component events;
- Longhouse/council, skills, and workflow preparation;
- optional call placement/webhooks/demo and daemon-owned voice endpoints;
- health, readiness, metrics, cancellation, and permission decisions.

Beside `GET/POST /v1/model`, authenticated `POST /v1/models/load` accepts a
configured `ollama/<id>` route, verifies its listing and snapshots `/api/ps`,
then returns 202 with `state: loading`, `endpoint: local`, and `loaded_before`.
A subscriber-preserving background task sends only `{model: <id>}` to Ollama's
`/api/generate` with a long timeout; complete JSON/NDJSON results log success,
and failures log bounded, credential-redacted diagnostics. This local-only
human menu API is neither an agent tool nor a model-selection mutation.
`mesh/<id>@<peer>` routes resolve only through configured `OCEAN_MESH_PEERS`
(split at the last `@`, `/v1` base required, no bearer). A peer must first answer
`/api/tags` with a `models` array, else the Ollama-only 400 (even if unreachable);
after that, 404/502 behave as locally and `endpoint` is the peer name. Loading on
a shared peer may evict models other clients use. A process-wide slot per Ollama
root rejects overlapping valid loads with 409 (`state: loading`, `endpoint`,
`loading` naming the in-flight model), and is released when preloading ends,
including on failure. Before releasing the slot, the task refreshes discovery
for that source on either outcome, bypassing cache freshness so `/v1/models`
reflects the current running-model state. Different roots can load independently.

Beside `GET/POST /v1/model`, `POST /v1/models/pull` starts a daemon-owned
background Ollama download and `GET /v1/models/pull/{id}` reads its progress. `DELETE` on that path stops it.
Both routes share the model selection routes' middleware. The daemon holds one
active job per endpoint and refreshes model discovery before publishing the job's
final state. Finished jobs stay in memory for one hour.

The canonical `app_router` currently registers 216 explicit method/path pairs, 65 of them room routes under `/v1/rooms`. Both numbers are pinned by `router_contract_room_route_table_and_architecture_counts_are_in_parity` in `crates/ocean-daemon/src/main.rs`, which reads them out of this sentence and compares them against the router itself; the room routes are enumerated one row per method and path, with purpose and auth expectation, in [`OCEAN_ECOSYSTEM_CONTRACT.md`](OCEAN_ECOSYSTEM_CONTRACT.md). Executable parity tests keep router registration, discovery output, the operator-guide quick reference and that room-route table synchronized while preserving Axum fallback behavior and the tracing / Host-allowlist / CORS / cross-site-write-guard middleware order. CORS policy, the Host allowlist, the cross-site write guard and turn metrics are private daemon leaves; composition remains in `main.rs`. The extended route reference is [`OCEAN_RUNTIME_OPERATOR_GUIDE.md`](OCEAN_RUNTIME_OPERATOR_GUIDE.md), and ongoing extraction boundaries live in [`DAEMON_REFACTOR_MISSION.md`](DAEMON_REFACTOR_MISSION.md).

## Clients

- `ocean-tui` is the active Ratatui coding cockpit. It steers the daemon and can render bounded render-protocol component projections; it is not another runtime. A shell-owned session component tray below Files derives run-local todo state only from successful correlated tool events, clears across turns/sessions, and marks incomplete projections when SSE gaps prevent trustworthy reconstruction.
- `ocean-cli` holds the one-shot commands of `ocean`, such as `prompt`, `restore` and `doctor`, and builds `ocean-rs`, the same commands without the terminal.
- `ocean-acp` maps editor sessions and permission requests to daemon contracts.
- `ocean-heartbeat` is an external scheduler CLI that calls the daemon; it is
  not in-daemon scheduling authority.
- `ocean-surface` is a sibling repository containing the product web/PWA,
  extension, proxy, and Tauri hosts.

## Process and deployment boundary

The supported operated daemon path on this Mac is a launchd LaunchAgent named
`dev.risingtides.ocean-daemon`. `ops/install-ocean-daemon.sh` requires the `main` branch, builds release code, installs the plist, and starts the daemon with a neutral cwd. Cleanliness and synchronization with `origin/main` are operator preconditions enforced by the commands in `OPERATIONS.md`, not by the installer itself. A release binary copied or built from another branch is not a supported deploy.

See [`OPERATIONS.md`](OPERATIONS.md) for the current commands and
[`../crates/AGENTS.md`](../crates/AGENTS.md) for change-impact validation.

## Deliberate non-claims

Ocean OS does not currently claim:

- sandbox-grade isolation beyond its documented permission/cwd/process controls;
- bounded live per-turn MPSC memory;
- a distinct `surface-tauri` effective harness profile beyond the shared Web profile;
- shared cloud storage authority (Ocean Bedrock owns that plane).

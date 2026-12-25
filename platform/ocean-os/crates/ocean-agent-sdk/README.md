# ocean-agent-sdk

**A typed wire vocabulary for the Ocean daemon's HTTP + SSE API — not a runtime.**

This crate does **not** contain an agent loop, provider calls, tool execution, or
sessions. There is no `prompt()` function to call and nothing to embed. It is the
shared set of Rust types (`AgentTurnRequest`, `AgentTurnResponse`, `AgentTurnEvent`,
`ToolResult`, the id newtypes, …) that describe the JSON shapes the **`ocean-daemon`**
speaks over `127.0.0.1:4780`.

You "use" it by depending on it for `serde` (de)serialization while you talk to a
**running daemon** over HTTP. The brain — the agent loop, sessions, permissions,
tools — lives in the daemon (`ocean-runtime` + `ocean-agent`), not here.

```
your Rust integrator                ocean-daemon (:4780)
────────────────────                ────────────────────
AgentTurnRequest  ──POST /v1/agent/turns──▶  runs the turn
AgentTurnResponse ◀────────────────────────  { turn_id, session_id, … }
AgentTurnEvent    ◀──GET  /v1/agent/events── (SSE: text deltas, tool calls, …)
```

If you want to *embed* an agent loop in-process instead of steering a daemon over
HTTP, this is the wrong crate — look at `ocean-runtime` / `ocean-agent`.

---

## The wire flow

The daemon binds to `127.0.0.1:4780` by default (`OCEAN_BIND` to override). All
routes below are on that host.

Explicit project commands use `project_command: { root, name, arguments }` on
`POST /v1/agent/turns`, with `root` copied from the catalog's canonical root and
`name` including `/`. The daemon reloads operator grants and templates before
admission; cached metadata grants no execution authority. Arguments substitute
`$ARGUMENTS` literally once (16 KiB argument / 64 KiB expanded-text limits).
Invalid or stale intent is rejected. Omit the field for ordinary prompts,
including slash-looking text. TUI invocation is not exposed yet.

### 1. (Optional) create a session — `POST /v1/agent/sessions`

You can mint a session up front, or skip this and let the first turn create one
implicitly (submit a turn with `session_id: None`).

- Request: [`AgentSessionCreateRequest`] — `{ workspace_root, project_id?, model?, client_type? }`.
  `model` is any id `GET /v1/models` lists, bare or provider-qualified.
- Response: [`AgentSessionCreateResponse`] — `{ session_id, cwd, client_type? }`.
  A rejection (HTTP 4xx) adds `error`, the reason no session was created; its
  `session_id` and `cwd` are placeholders.

### 2. Submit a turn — `POST /v1/agent/turns`

- Request: [`AgentTurnRequest`] — at minimum `{ prompt, cwd }`. Carry a
  `session_id` to continue an existing session; omit it (`None`) to create one.
  Other optional fields include `guidance`, `project_id`, `client_type`,
  `agent`, `thinking_level`, `model_id`, `role`, `images`, `decision_token`,
  `client_context`, `advisor`, `create_if_missing`, `message_id` and
  `on_restart`. With a `message_id` of your own you can send the same request
  again after a lost reply, wait for the turn and read its result with
  `GET /v1/messages/{id}`, and choose with `on_restart` whether a daemon restart
  resumes the turn; see
  [the ecosystem contract](../../docs/OCEAN_ECOSYSTEM_CONTRACT.md#sending-a-turn-again-after-a-lost-reply).
- Response: [`AgentTurnResponse`] — `{ ok, turn_id, session_id, status,
  event_id_prefix, error?, message_id?, repeated?, on_restart? }`.
  `event_id_prefix` is the first 8 chars of the turn id, so you can correlate
  this HTTP response with its SSE events.

This call returns once the turn has been accepted/run; the *streamed* output
(assistant text, tool activity) arrives on the event stream below.

### 3. Stream events — `GET /v1/agent/events?session_id=<id>`

A Server-Sent Events stream. **You must pass `?session_id=<id>`** to receive a
session's events — without it the stream deliberately omits session-bearing
events (an operator firehose is available with `?all=1`). Each SSE `data:` line
is one JSON-encoded [`AgentTurnEvent`]; deserialize each line and match on its
`type` tag.

The stream honors the `Last-Event-ID` header on reconnect: send the last event
id you saw and the daemon replays everything newer before resuming the live
feed, so a dropped connection mid-turn doesn't lose output.

Add `&live_output=1` to see what running commands print. The stream then has
`tool_call_chunk` events, and it starts with the `tool_call_started` of every call
that is running, without an SSE id: ignore one whose call you know. Ask for it only
if you follow the rules of `tool_call_chunk` below.

Subscribe to the stream **before** (or concurrently with) submitting the turn so
you don't miss early events.

### 4. (If the daemon gates tools) handle permission requests

See [Permission gating](#permission-gating) below — note it rides a *separate*
legacy event rail and uses `ocean-core` types, **not** the types in this crate.

---

## Key types

| Type | Purpose |
|---|---|
| [`AgentTurnRequest`] | Body you POST to `/v1/agent/turns`. `prompt` + `cwd` required; `session_id` optional (omit to create a session). |
| [`AgentTurnResponse`] | Reply from `/v1/agent/turns`: `turn_id`, `session_id`, `status`, `event_id_prefix`. |
| [`AgentTurnEvent`] | The SSE payload enum (`#[serde(tag = "type")]`). One per `data:` line on `/v1/agent/events`. Variants below. |
| [`ToolResult`] | Result of a completed tool call (`ok`, `output`, `metadata_json?`); carried inside the `tool_call_finished` event. |
| [`AgentSessionCreateRequest`] / [`AgentSessionCreateResponse`] | Explicit `POST /v1/agent/sessions` create. |
| [`AgentSessionId`], [`AgentTurnId`], [`ToolCallId`] | UUID newtypes that thread through every payload. |
| [`AgentTurnStatus`] | `queued` / `running` / `completed` / `failed` / `cancelled`. |
| [`extension_lifecycle`] | Strict, metadata-only `ocean.extension.service` v1 handshake/control/event DTOs plus bounded NDJSON encode/decode. It owns no transport or execution. |
| [`shared_session`] | Shared-session authority (OMP MP01): `view`/`control` grants, a disclosure policy, the three-command `GuestCommand` allowlist, and `Authority::evaluate`, the host-side gate every `GuestFrame` passes before it can reach a session. It owns no transport, relay or route. |

It re-exports [`ThinkingLevel`] from `ocean-protocol` so you can set
`AgentTurnRequest::thinking_level` without depending on the protocol crate
directly, and `RUNTIME_NOTE_PREFIX` for a client that reads raw saved rows and
must not show the runtime's notes to the model. The `surface` module carries the agent-native canvas-patch types
(`SurfacePatch`, `SurfacePatchEnvelope`, `CanvasId`, …) used by the
`SurfacePatch` event.

### `AgentTurnEvent` variants

Tagged by a snake_case `type` field. The ones an integrator cares about most:

| `type` | Meaning |
|---|---|
| `turn_started` | The turn began; carries `turn_id`, `session_id`, and the live `model`. |
| `assistant_text_delta` | Incremental assistant output (`delta`) — append to your buffer. |
| `thinking_delta` | Incremental extended-thinking output; show separately/collapsed. |
| `tool_call_started` | A tool call was dispatched (`call: ToolCall`, `started_at_ms` for a clock). |
| `tool_call_chunk` | What a running call printed (`chunk`), only on a stream with `session_id` and `live_output=1`. Append it if `offset` (in UTF-8 bytes) is where your text ends, otherwise replace the text; ignore it if the call is not running. `live_output::LiveOutput` does this. |
| `tool_call_finished` | A tool call completed (`result: ToolResult`). The result has the whole output and replaces the chunks. |
| `turn_finished` | The turn ended; carries final `status`, plus `wall_ms` / token counts when known. |
| `session_created` | A session was implicitly created by a turn with `session_id: null`. |
| `component_render` / `component_unmount` | Agent-driven interactive UI (see `docs/AGENT_RENDER_PROTOCOL.md`). |
| `browser_activity` | A browser tool started/stopped. |
| `surface_patch` | Validated canvas patches; see the `surface` module. |
| `extension` | Catch-all for extension events (e.g. Longhouse council events). |

Clients should ignore unrecognised `type` values to stay forward-compatible.

---

## A worked example

> **Illustrative.** This crate ships only the types (it has no HTTP client
> dependency), so the snippet below assumes you add `reqwest`, `tokio`,
> `serde_json`, and an SSE reader on your side. The routes, field names, and
> types are real and match the daemon; treat the transport scaffolding as a
> sketch you adapt to your HTTP/SSE stack of choice.

A turn whose `agent` does not resolve is refused. Integrations that rely on a
named agent's exact tool ceiling must also use a supporting daemon and send
`require_named_agent: true`. A missing name, an empty tool policy and subprocess
declarations then refuse admission; zero available matches refuse execution.
Older daemons may ignore the additive field, so sending it is
not capability negotiation. The flag does not authenticate a member or isolate
operator context. Existing clients default to `false`.

```rust,ignore
use ocean_agent_sdk::{AgentTurnEvent, AgentTurnRequest, AgentTurnResponse};

const BASE: &str = "http://127.0.0.1:4780";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let http = reqwest::Client::new();

    // 1. Submit a turn. Omit `session_id` to let the daemon create a session;
    //    the response (and a `session_created` event) tells you the new id.
    let req = AgentTurnRequest {
        project_command: None,
        session_id: None,
        prompt: "list the files in src/".into(),
        cwd: "/path/to/your/repo".into(),
        guidance: None,
        project_id: None,
        client_type: Some("my-integration".into()),
        agent: None,
        require_named_agent: false,
        exact_model: false,
        thinking_level: None,
        model_id: None,
        role: None,
        images: None,
        decision_token: None,
        client_context: None,
        advisor: None,
    };
    let resp: AgentTurnResponse = http
        .post(format!("{BASE}/v1/agent/turns"))
        .json(&req)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let session_id = resp.session_id;
    println!("turn {} in session {}", resp.turn_id, session_id);

    // 2. Stream this session's events. MUST pass ?session_id=<id> — without it
    //    the stream omits session-bearing events by design.
    let mut stream = http
        .get(format!("{BASE}/v1/agent/events?session_id={session_id}"))
        .header("Accept", "text/event-stream")
        .send()
        .await?
        .bytes_stream();

    // Pseudo-SSE: in practice use an SSE parser. Each `data:` line is one
    // JSON-encoded AgentTurnEvent.
    while let Some(line) = next_sse_data_line(&mut stream).await? {
        let event: AgentTurnEvent = serde_json::from_str(&line)?;
        match event {
            AgentTurnEvent::AssistantTextDelta { delta, .. } => print!("{delta}"),
            AgentTurnEvent::ToolCallStarted { call, .. } => {
                eprintln!("\n[tool] {} {}", call.name, call.args_json);
            }
            AgentTurnEvent::TurnFinished { status, .. } => {
                eprintln!("\n[turn finished: {status:?}]");
                break;
            }
            // Ignore unrecognised / uninteresting variants for forward-compat.
            _ => {}
        }
    }
    Ok(())
}
```

For a **real, compiling** program that waits for a turn instead of streaming it,
read `crates/ocean-cli/src/commands/prompt.rs` and `crates/ocean-cli/src/once.rs`. It
sends the turn with a `message_id`, so that a lost answer never runs it twice, and
gets its permission questions and its result from `GET /v1/messages/{id}`.

---

## Permission gating

On a daemon that gates tools (the default — not running under `--yolo` /
auto-approve), a mutating tool call **blocks** and the daemon emits a
**`PermissionRequest`**. The blocked turn does not proceed until a decision is
POSTed back.

What to know that this crate's types do **not** cover, because permission
gating predates the `/v1/agent/*` rail and lives in `ocean-core`:

- The `PermissionRequest` arrives on the **legacy `OceanEvent` stream**
  (`GET /v1/events`), as
  `OceanEvent::PermissionRequest { tool, reason, args, person_required,
  can_always_allow }`, where `tool` is a tool or one kind of its calls, such as
  `lsp rename`, with the `permission_id` on the event envelope — **not** as an `AgentTurnEvent`
  on `/v1/agent/events`. To answer permission prompts you subscribe to
  `/v1/events` in addition to `/v1/agent/events`.
- You answer it with `POST /v1/permissions/{id}/decision`, body
  [`ocean_core::PermissionDecisionRequest`]
  `{ permission_id, decision, decision_token, by_person }`. `decision` is one of
  `allow`, `allow_session` (for the rest of this run it covers what `tool` names, if the
  request has `can_always_allow`), or
  `deny { reason? }`. `decision_token` is the secret the client sent with the
  turn; without it the daemon answers 403.
- When `person_required` is true, show the whole call
  (`ocean_core::permission_details`) and send `allow` with `by_person: true` only
  after a person said so. Any other allow, `allow_session` included, gets a 409
  `needs_person` and the call keeps waiting.
- A call can be settled without you, for example after ten minutes without an
  answer. `OceanEvent::PermissionDecision` with its `permission_id` says so: close
  the question. `ocean_core::permission_answer` puts it in words, with the name of
  the connected device that answered, if one did.

`crates/ocean-cli/src/commands/prompt.rs` (`permission_bridge` + `post_decision`) is the
reference implementation: it subscribes to `/v1/events` before submitting the
turn, matches `PermissionRequest`s, and POSTs the decision so the blocked turn
unblocks. A non-interactive caller should default to **deny** on prompts it
can't answer.

---

## Crate facts

- **Name / version:** `ocean-agent-sdk` `0.1.0`.
- **Shared sessions:** a guest holds a grant, never a session. `view` renders what
  the disclosure policy allows and sends nothing; `control` may additionally send
  `prompt`, `steer` and `cancel`, bounded by the policy's `allowed_commands` and
  fenced to the exact live turn. No guest frame can carry a session id, a tool
  approval or a model change, and a frame that does not decode is refused
  `malformed`. The evaluator is pure; the daemon route that calls it is separate
  work. Contracts: `../docs/specs/2026-12-03-shared-session-authority-and-protocol-contracts.md`.
- **Depends on** `ocean-protocol` (for the re-exported `ThinkingLevel` and
  `RUNTIME_NOTE_PREFIX`), `serde` / `serde_json`, `semver`, `chrono`, `uuid`. It has **no** HTTP client and **no**
  runtime dependency — it is pure data types. Native-extension lifecycle wire
  types and strict 65,536-byte NDJSON framing live in `extension_lifecycle`.
- **Sibling crates:** `ocean-core` (lower-level protocol types incl. the
  permission types above), `ocean-runtime` / `ocean-agent` (the actual agent
  loop + sessions), `ocean-daemon` (the HTTP service you talk to).

[`AgentTurnRequest`]: src/lib.rs
[`AgentTurnResponse`]: src/lib.rs
[`AgentTurnEvent`]: src/lib.rs
[`ToolResult`]: src/lib.rs
[`AgentSessionCreateRequest`]: src/lib.rs
[`AgentSessionCreateResponse`]: src/lib.rs
[`AgentSessionId`]: src/lib.rs
[`AgentTurnId`]: src/lib.rs
[`ToolCallId`]: src/lib.rs
[`AgentTurnStatus`]: src/lib.rs
[`extension_lifecycle`]: src/extension_lifecycle.rs
[`shared_session`]: src/shared_session.rs
[`ThinkingLevel`]: https://docs.rs/ocean-protocol
[`ocean_core::PermissionDecisionRequest`]: ../ocean-core/src/lib.rs

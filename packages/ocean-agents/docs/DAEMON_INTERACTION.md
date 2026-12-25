# How ocean-agents talks to the Ocean OS daemon

This repo holds **provider-agnostic agent packages** (couriers + assistants) that
run *on top of* the [Ocean OS](https://github.com/Risingtides-dev/ocean-os)
runtime. None of them embed agent logic, provider credentials, or session
authority — those live in the daemon. This guide documents the three seams where
ocean-agents and the daemon meet:

1. **What an agent is told about its client** — how the daemon picks the text
   about who reads a chat, and how an operator replaces it.
2. **Submitting turns** — how an assistant/courier gets work onto the daemon
   (`POST /v1/agent/turns`).
3. **Consuming events** — how a client reads the result back over the
   session-scoped SSE stream (`GET /v1/agent/events?session_id=`).

The daemon listens on `127.0.0.1:4780` by default (`OCEAN_BIND` to override);
clients resolve it via `OCEAN_DAEMON_URL` (default `http://127.0.0.1:4780`).

> **Verified against code.** The route table, struct fields, and the client
> texts below were read from `ocean-os` at `crates/ocean-daemon/src/main.rs`,
> `crates/ocean-core/src/lib.rs` and `clients.rs`, and
> `crates/ocean-agent/src/client_text.rs`, and from this repo's
> `couriers/hub/router.py`. If they drift, the Rust source is authoritative.

---

## 1. What an agent is told about its client

A turn's `client_type` names the program that sent it. Ocean OS keeps every name
it knows in one table, `ocean_core::clients`, and each row holds a short text:
who reads the chat, on what screen, and what that screen draws. The text is the
"Current client" section of the turn's system prompt. A name without a row gets
"This client is new to Ocean. Use plain text."

### Replacing a text

A client with a flag in that table, such as `TUI` for `tui` or `WEB` for
`surface-web`, can be given another text without a rebuild. The daemon looks for
`<root>/<FLAG>/system.md`, where the root is

1. `$OCEAN_ASSISTANTS_DIR`, if set and non-empty;
2. otherwise `assistants/` in the daemon's configuration folder.

A file that is not empty takes the place of the whole text from the next turn
on. Clients with the flag `?` have no file.

The session detail, `GET /v1/sessions/{id}`, says in `client_profile` which text
the most recent turn used: the client's name, `built-in` or `file`, and the
first eight digits of the text's SHA-256.

This package publishes no such files.

---

## 2. Submitting a turn

There are two entry points, both `POST`s to the daemon. An assistant's
deterministic harness (e.g. `bonzai`) does **not** call these itself — it runs
*inside* a daemon turn, driven by the agent loop via the `bash` tool. These
endpoints are how a **client surface** or the **courier router** kicks a turn
off.

### `POST /v1/agent/turns` — the product agent API

The canonical product-agent entry point. First-party surfaces create or choose a
session first, then post turns scoped to that `session_id`. Body
(`AgentTurnRequest`):

| Field            | Type       | Notes                                                               |
|------------------|------------|---------------------------------------------------------------------|
| `prompt`         | `string`   | The turn prompt.                                                    |
| `cwd`            | `string`   | Working directory for the turn.                                     |
| `session_id`     | `string?`  | The session this turn belongs to. Omitted ⇒ the daemon mints one.   |
| `project_id`     | `string?`  | When set, the daemon binds the turn to the project's `workspace_root`. |
| `client_type`    | `string?`  | The program that sends the turn — decides the flag and the text in §1. |
| `guidance`       | `string[]?`| Optional guidance hints (e.g. active-tab context).                  |
| `thinking_level` | `string?`  | Per-turn reasoning-effort override.                                 |
| `model_id`       | `string?`  | Per-session / per-turn model override.                              |
| `message_id`     | `string?`  | The caller's own id for the turn. The same request again starts nothing. |
| `on_restart`     | `string?`  | `resume` or `stop`: what a restart of the daemon does with the turn. |
| `create_if_missing` | `bool`  | Create the session under this `session_id` when it does not exist yet. |

The POST returns metadata only (`turn_id`, `session_id`, `status`); the reply
text, tool calls, and ids arrive over the SSE stream (§3).

> **Set `client_type`.** It is what makes §1 work — without it the agent is told
> nothing about who reads its answer.

### How the courier router runs a turn

The courier router (`couriers/hub/router.py`) is a program that wants one answer, so
it does not stream. For an **agentic** courier it

1. reads `GET /health`, which has to report `session_messages` of `3` or more;
2. sends `POST /v1/agent/turns` with `{ "cwd": <courier dir>, "prompt": <prompt>,
   "client_type": "surface-slack", "session_id": <stable UUID per Slack thread>,
   "create_if_missing": true, "message_id": <one UUID per run>,
   "on_restart": "resume" }`, and the same request again if no answer comes;
3. waits with `GET /v1/messages/<message_id>?after=<rev>&wait=50` until the turn has
   ended. The reply is in `result.text`, and a long one in the session.

The daemon starts one `message_id` once, so a lost answer never runs a command twice.
[`SESSION_MESSAGES.md`](../../../platform/ocean-os/docs/SESSION_MESSAGES.md) has the
contract. The older `POST /v1/prompt` is deprecated; do not use it for anything new.

---

## 3. Consuming events

A client subscribes to the **session-scoped** SSE stream to read a turn's output:

```
GET /v1/agent/events?session_id=<id>
```

This carries the `AgentTurnEvent` stream for that one session — assistant text,
tool calls, permission requests, and turn completion. Scoping is mandatory:

- Subscribe with your own `session_id` and consume only that session's events.
- **Do not** adopt active sessions from the global SSE stream. Two surfaces
  sharing a session is explicit (both attach to the same `session_id`);
  different sessions must never blend. This is the Ocean ecosystem session
  contract — the daemon, not the client, owns session authority.

---

## End-to-end shape

```
client_type ──► its row in ocean_core::clients ──► system prompt
     │
     ▼
POST /v1/agent/turns { prompt, cwd, session_id, client_type, ... }
     ▼
   daemon runs the turn on the Ocean runtime
     │
     ▼
GET /v1/agent/events?session_id=<id>  ──► AgentTurnEvent stream (scoped)
```

## See also

- [`assistants/README.md`](../assistants/README.md) — the named assistants.
- [`AGENTS.md`](../AGENTS.md) — the repo agent index (couriers + assistants).
- ocean-os `docs/OCEAN_ECOSYSTEM_CONTRACT.md` — the canonical session contract.

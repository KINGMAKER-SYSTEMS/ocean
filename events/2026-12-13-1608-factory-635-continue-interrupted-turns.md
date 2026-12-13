---
worktree: factory/635-continue-interrupted-turns-after-b49d26 @ b65c6f25
time: 16:08
date: 2026-12-13
agent: factory
type: feature
area: ocean-daemon / ocean-agent
validation: targeted cargo tests, cargo fmt
---

# Continue interrupted ordinary turns after a daemon restart (#635)

## What changed

- **`ocean-daemon/src/turn_continuation.rs` (new)** — before the startup sweep settles
  open durable markers, `scan` reads each unfinished session's persisted identity
  (session id, marker request id, cwd, first-line excerpt). After the sweep,
  `continue_after_restart` rechecks each candidate under its session operation lease
  (settled marker must still be `interrupted` with the same request id) and resubmits
  ONE clearly marked continuation prompt through the ordinary `agent_turn_admission`
  path, in the same session and workspace. `client_type` is `ocean-daemon-restart`;
  no model/role override, no guidance, no decision token, so permission gates are
  unchanged. The interrupted request is quoted as context only. An
  `ocean.turn_continued` extension event announces it. Refusal is logged and leaves the
  sweep's `interrupted`/`daemon_restarted` outcome visible; nothing is retried.
- **`ocean-daemon/src/main.rs`** — `main` captures candidates before
  `interrupt_unfinished_turns` and calls `continue_after_restart` once `AppState`
  exists, before intake. `agent_turn_admission` is `pub(crate)`.
- **`ocean-agent/src/lib.rs`** — new read-only `AgentRuntime::interrupted_turn_sessions`
  (plus `StoredSession` re-export). `admit_turn` now lets a NEW request id succeed a
  SETTLED marker; an OPEN marker may still only be re-admitted as the same turn, and a
  settled marker's own request id is never re-admitted as itself.

## Scope held back

Room agent work cards keep their existing sweep (failed on restart, not replayed). A
Room continuation needs a fresh `admit_room_agent` authority path and was not landed
here.

## Validation

- `cargo test --locked -p ocean-agent --lib durable_turn` — 3 passed
- `cargo test --locked -p ocean-daemon --bin ocean-daemon -- interrupted_turn
  durable_daemon_admission turns_from_detail durable_session_detail` — 11 passed, including
  the new `interrupted_turn_is_continued_once_after_restart` (continuation admitted once,
  same session, marker visible in transcript, second scan finds nothing)
- `cargo fmt -p ocean-daemon -p ocean-agent`

Nearest owning devlog: `platform/ocean-os/crates/ocean-daemon/AGENTS.md` (session/turn
recovery section) — not yet updated this pass.

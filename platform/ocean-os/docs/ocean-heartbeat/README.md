# ocean-heartbeat

`ocean-heartbeat` is the Rust runner for scheduled Ocean routines. The first use case is a prompt-injection heartbeat that posts a scoped turn to the local daemon, but the shape is meant to grow into courier jobs, specialist-agent setup flows, and eventually a dashboard of scheduled automations.

## Routine config (TOML)

`ocean-heartbeat init --config <file> --cwd <dir> [--id <routine-id>]` writes a starter TOML file. Keys:

- `id` — stable routine id; used for logs and the default launchd label.
- `description` — human-readable purpose (optional).
- `cwd` — daemon working directory for the turn.
- `client_type` — client type sent to the daemon (default `heartbeat`).
- `session_file` — optional durable session id file; created/updated after a successful turn so scheduled turns continue the same daemon-side session.
- `prompt` — prompt-injection hook for the scheduled agent turn.
- `project_id` — optional project id for daemon project routing.
- `timeout_seconds` — request timeout in seconds (default `3300`).
- `agent` — optional named folder-as-agent to run the turn under (e.g. `czar`). Absent = the daemon's default surface-profile behavior.
- `max_turns` — optional per-turn cap on provider model rounds. Absent = the daemon default (`OCEAN_AGENT_MAX_TURNS` / built-in 200).

`agent` and `max_turns` are optional and were added after the first configs landed; the starter file the `init` command writes includes both keys as comments, and existing configs without them still parse.

## Current docs-site routine

Config:

```text
docs/ocean-heartbeat/ocean-site-docs.toml
```

Build/check the runner:

```bash
cargo check -p ocean-heartbeat
cargo build -p ocean-heartbeat --release
```

Run one heartbeat manually:

```bash
./target/release/ocean-heartbeat \
  --daemon-url http://127.0.0.1:4780 \
  run --config docs/ocean-heartbeat/ocean-site-docs.toml
```

Write a starter TOML routine file (it mentions the optional `agent`/`max_turns` keys as comments):

```bash
./target/release/ocean-heartbeat init \
  --config /tmp/my-heartbeat.toml \
  --cwd ~/dev/myproject \
  --id my-heartbeat
```

Generate a render-protocol component payload for a PWA/dashboard view:

```bash
./target/release/ocean-heartbeat \
  component --config docs/ocean-heartbeat/ocean-site-docs.toml
```

This prints an AgentTurnEvent-like `component_render` JSON object with a `stat` component payload. The future Ocean Surface scheduler dashboard can either consume that envelope directly or call the daemon endpoint that eventually wraps these routine snapshots into the normal `/v1/agent/events` stream.

Generate a macOS launchd plist without installing it:

```bash
./target/release/ocean-heartbeat \
  --daemon-url http://127.0.0.1:4780 \
  launchd \
  --config docs/ocean-heartbeat/ocean-site-docs.toml \
  --bin /Users/risingtidesdev/dev/ocean-os/target/release/ocean-heartbeat \
  --every-seconds 3600 \
  > /tmp/dev.risingtides.ocean-site-docs.plist
```

Review the generated plist before installing. A later slice should add first-class `install-launchd`, `uninstall-launchd`, and `list` commands with explicit confirmation semantics.

## Why replace the shell script

The old `scripts/ocean-site-heartbeat.sh` LaunchAgent exists, but launchd reported exit `127` with a brittle shell/heredoc failure. The Rust runner avoids shell JSON construction and uses `reqwest` to call:

```text
POST /v1/agent/turns
```

It persists the returned `session_id` into the configured `session_file` so future scheduled turns continue the same daemon-side session.

# Support named agent and max_turns in ocean-heartbeat run and wake (#1604)

- worktree: factory/1604-ocean-heartbeat-support-named-ag-cc6104
- date: 2026-12-18
- time: 09:10 EST
- agent: ocean-glm (factory run ocean-1604-cc6104, attempt 1)
- type: feature
- area: platform/ocean-os/crates/ocean-heartbeat
- validation: `cargo test -p ocean-heartbeat` (19 passed) from platform/ocean-os;
  `cargo fmt -p ocean-heartbeat --check` and `cargo clippy -p ocean-heartbeat` clean.

`RoutineConfig` and `WakeArgs` now carry optional `agent` and `max_turns`, plumbed
through the CLI (`--agent`, `--max-turns`), TOML config, and a shared `turn_payload`
builder used by both `run_once` and `wake_once` for `POST /v1/agent/turns`. Fields are
omitted from the payload when unset so older daemons ignore them, matching the additive
`AgentTurnRequest` contract in ocean-agent-sdk.

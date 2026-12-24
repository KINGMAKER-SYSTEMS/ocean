# A wrong agent name stops the turn instead of running plain Ocean

- worktree: fix/agent-names
- date: 2026-12-24
- time: 00:19 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-os ocean-daemon, ocean-agent, ocean-tui, ocean-acp, ocean-heartbeat
- validation: on Linux: `cargo test --locked` for ocean-runtime, ocean-agent-sdk, ocean-agent, ocean-daemon, ocean-heartbeat, ocean-tui, ocean-acp and ocean-cli; `cargo clippy --locked --all-targets` for the same crates finds nothing that `main` does not have; `cargo xtask docs-check`; the ocean-subagents plugin tests. With the old behaviour put back piece by piece, the new tests fail

A turn that names an agent now runs as that agent or is refused with 400 `named_agent_unavailable`. The error gives the reason and, for a wrong name, the installed agents. Nothing is saved before the refusal, so the corrected turn can simply be sent again. A blank name still means no agent. `/v1/prompt`, `/v1/requests` and `/v1/agent/voice` run no agent, so they refuse a body that names one. A turn that a daemon restart interrupted and whose agent is gone ends as failed with the reason, in its session and as a `turn_finished` event; a model that is no longer available ends it the same way. The terminal, the editor bridge and the scheduled runner show the daemon's reason. Joining a room with an agent that does not load says why.

An `agent.toml` with an unknown key is refused, and the error names the line and the nearest known key. A `capabilities` list with entries now limits every turn of the agent, together with `tools`; before, it limited room turns only. `yolo = false` keeps the agent's turns at automatic permissions at most. `yolo = true` gives nothing, and `ocean agents lint` reports it. Run that check over the installed agent folders before updating a daemon.

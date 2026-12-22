# Session goals: `/goal` works

- worktree: feat/session-goal
- date: 2026-12-22
- time: 09:15 UTC
- agent: claude (claude opus 5.6)
- type: feature-request
- area: ocean-os ocean-core, ocean-agent, ocean-daemon, ocean-tui
- validation: `cargo test --locked -p ocean-core -p ocean-agent -p ocean-tui -p ocean-daemon`; a daemon with a scratch `HOME` and a recording provider, restarted mid-session

`/goal <text>` sets a goal for the session, `/goal` shows it, `/goal done` finishes it and `/goal clear` removes it. The daemon stores it on the session record, so it survives restarts, resume and compaction, and `GET`/`PATCH /v1/agent/sessions/{id}/config` carry it as `goal`. The model sees an active goal in every new user message, right after the surface flag, for every provider including the vendor command-line agents. The system prompt and tools do not change with it and earlier messages are not rewritten, so changing a goal keeps the provider's cached prompt. The turn after a goal ends tells the model once that it no longer applies. A change during a running turn is refused, room sessions cannot have a goal, and a goal never moves the model pin or `config_revision`.

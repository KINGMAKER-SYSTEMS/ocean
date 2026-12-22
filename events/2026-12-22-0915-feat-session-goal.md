# Session goals: `/goal` works

- worktree: feat/session-goal
- date: 2026-12-22
- time: 09:15 UTC
- agent: claude (claude opus 5.6)
- type: feature-request
- area: ocean-os ocean-core, ocean-protocol, ocean-runtime, ocean-agent, ocean-daemon, ocean-tui
- validation: `cargo test --locked -p ocean-core -p ocean-protocol -p ocean-runtime -p ocean-agent -p ocean-tui -p ocean-daemon`; a daemon with a scratch `HOME`, a recording provider, a stand-in `cursor-agent` and an older daemon build on the same session files

`/goal <text>` sets a goal for the session, `/goal` shows it, `/goal done` finishes it and `/goal clear` removes it. The daemon stores it on the session record, so it survives restarts, resume and compaction, and `GET`/`PATCH /v1/agent/sessions/{id}/config` carry it as `goal`. The model sees an active goal in every new user message, right after the surface flag, for every provider including the vendor command-line agents. The system prompt and tools do not change with it and earlier messages are not rewritten, so changing a goal keeps the provider's cached prompt. The turn after a goal ends tells the model once that it no longer applies. A change during a running turn is refused, and a goal never moves the model pin or `config_revision`.

Once a room has used a session it is marked for good: it holds no goal, and a direct turn does not lift that. The prompt summary for Grok and Cursor leaves old goal blocks out, so a finished goal does not come back as an open task. A long goal no longer costs a small local model its request when tool output fills the window. A stored goal in an unknown shape is ignored instead of failing the session, and a goal that an older daemon dropped is still retracted. The 4000-byte limit applies to the text as the model receives it, with Unicode line breaks and direction marks escaped.

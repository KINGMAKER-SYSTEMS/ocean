# Keep how a turn ended and let callers wait for it

- worktree: feat/turn-results
- date: 2026-12-23
- time: 19:23 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-core, ocean-agent, ocean-store, ocean-daemon
- validation: on macOS with an empty `HOME` and no Ocean settings: `cargo test --locked -p ocean-core -p ocean-store -p ocean-agent` and `cargo test --locked -p ocean-daemon`, including a `soak_faults` case that finishes a turn, kills the daemon and reads the result again; `cargo clippy --locked --all-targets` for these four crates, with no complaint about the changed code; `cargo xtask docs-check`

A turn that its caller sent with a `message_id` now keeps its result. Callers used to poll the list of requests in memory, which forgets a turn after an hour or a restart, and had to guess when an entry was gone. The final state, the text (the last 32 KiB), the failure, the stop reason, the model rounds, the usage and the time now go to the turn's row in one update. `GET /v1/messages/{id}` returns them, also after a restart. With `after=<rev>&wait=<seconds>` the daemon holds the request for up to 55 seconds, until the turn ends or one of its permissions is asked for or decided. `GET /v1/messages` lists the newest rows without their results. `/health` reports `session_messages: 2`. A turn stopped at its round limit is still `done`, with the stop reason `max_turns`.

Held requests listen for a change and read again; nothing polls. They are answered after the turn has given its session up, so the caller can send the next turn at once. As in the session files, a provider's own error text is never saved, only the kind of failure and the HTTP status; `PromptResponse::saved_failure` is now the one place for that rule. The whole message is shown while the request list still has it. Results are cleared after 7 days and rows after 90, at startup and daily.

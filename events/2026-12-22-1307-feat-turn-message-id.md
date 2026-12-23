# A caller can put its own id on a turn

- worktree: feat/turn-message-id
- date: 2026-12-22
- time: 13:07 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-agent-sdk, ocean-store, ocean-daemon
- validation: on macOS with an empty `HOME` and no Ocean settings: `cargo test --locked -p ocean-store -p ocean-agent-sdk -p ocean-acp -p ocean-tui` and `cargo test --locked -p ocean-daemon`, including a `soak_faults` case that kills the daemon after the reply and sends the id again; `cargo clippy --locked --all-targets -- -D warnings` for the store, SDK, ACP and daemon crates; `cargo xtask docs-check`

`POST /v1/agent/turns` takes an optional `message_id`. When a reply is lost, the caller sends the same request again and gets the first `turn_id` and `session_id` with `repeated: true`, also after a restart and while every turn slot is taken. The same id with a different request is refused with 409 `message_id_conflict`. A refused turn leaves its id free, except when the session had already recorded the turn; then the same refusal is repeated. If the id cannot be saved, the answer is 503 `message_not_saved` and nothing runs. If it cannot be looked up, the answer is 503 `message_lookup_failed`: the turn may have run, so the caller sends the same id again.

The daemon keeps one row per id in the new `session_messages` table of `rooms.db`, with a hash of the request instead of its text. A final state that cannot be written is retried and counted as `message_writes_pending` in `/health`, which also reports `session_messages: 1`. The row of an admission that stopped halfway is closed as failed. Turns without a `message_id` work as before. A restart can still continue an interrupted turn once as a new turn; the first id then stays `failed`.

# Resume a turn once after a restart, or report it as cut off

- worktree: feat/turn-results
- date: 2026-12-23
- time: 21:58 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-core, ocean-agent-sdk, ocean-agent, ocean-store, ocean-daemon, ocean-acp, ocean-tui
- validation: on macOS with an empty `HOME` and no Ocean settings: `cargo test --locked` for these seven crates, including a `soak_faults` case that kills or shuts down the daemon during a turn, once and twice, with `resume` and with `stop`; `cargo clippy --locked --all-targets` for them, with no complaint about the changed code; `cargo xtask docs-check`

A restart now treats a turn that its caller sent with a `message_id` in one defined way. A crash could continue a turn while its caller sent the same work again, and a planned restart stopped a long turn as if its user had cancelled it. The next daemon now compares every unfinished row with its session before it accepts requests. A turn that had ended keeps its outcome. A turn that was cut off ends as `interrupted`, so its caller can go on by itself. A caller that sends `on_restart: "resume"` leaves that to Ocean: the turn runs once more on the same row, with its own model and settings, and a second restart ends it. Whatever Ocean cannot be sure about is `interrupted` and never runs again. A cancel is saved before the turn is told, so only what a caller asked for counts as cancelled, also for a turn that still waits to be resumed. A resumed turn has nobody to answer it, so what needs an approval is denied at once. `create_if_missing` lets a turn create the session it names. `/health` reports `session_messages: 3`.

The row holds the request only while a restart may still run it. Without `resume` it never does, and resuming uses it up in the update that names the new turn, so no order of crashes can run it a third time. The request names the config folder of its daemon, so a daemon that is started on a copy of `rooms.db`, as in the upgrade rehearsal, never runs the turns of the first one. Pictures are not saved; a turn that had some is resumed only when its message had reached the session. The first turn of a session is now recorded with its agent and limits, as every later turn was, so a restart continues it as the same agent. Turns without a `message_id` keep their behaviour, except that nothing is continued any more once shutdown has begun.

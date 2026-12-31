---
time:      [22:00] [12-31-26]
date:      2026-12-31
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2831-let-session-send-take-a-note-arg-5a8042
type:      [feat]
area:      [platform/ocean-os/crates/ocean-daemon] session_send note
---

`session_send` takes `note` as an alternative to `text`: exactly one is given (an empty one counts as absent), and `session_send` with `note` needs a `session_id` that is a helper of the sender or the session that gave the turn its task. The note (at most `TASK_BYTES`) is saved by `ocean-store`'s `save_note` with `from_session` filled in by Ocean; it never goes through `NewTask`, so no turn starts and nothing is queued. The code is in `helpers/notes.rs`. The schema no longer lists `text` as required (a top-level `oneOf` is refused by some providers), and the call checks it instead.

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon helpers` (26 passed before the last test fix, the 4 note tests passed after), `cargo fmt -p ocean-daemon`.

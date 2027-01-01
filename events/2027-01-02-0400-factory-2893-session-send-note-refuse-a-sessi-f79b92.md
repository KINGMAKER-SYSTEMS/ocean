---
time:      [04:00] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2893-session-send-note-refuse-a-sessi-f79b92
type:      [fix]
area:      [platform/ocean-os] session_send note refuses a session_id that names no session
---

A `session_send` note to a session that is neither a helper nor the sender is refused with "no session has the id ..." when this daemon has no such session (`helpers/notes.rs`): `note_preview` gives no approval card, and `note` re-checks after an allow, so no row is saved. An unparseable id gets the same error. A session that cannot be read still asks, and is refused after an allow. Notes to helpers, the sender and existing sessions work as before.

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon helpers::` (27 passed before the new test was fixed), then `helpers::tests::a_note` (7 passed).

---
time:      [03:00] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2886-session-send-a-note-to-any-other-364235
type:      [feature]
area:      [platform/ocean-os] session_send note to any session, approved by a person each time
---

`session_send` with `note` to a session that is neither this chat's helper nor its sender now gives the runtime an explicit permission preview (`SendTool::explicit_permission_preview`, `helpers/notes.rs::note_preview`), so `check_explicit` asks a person: one use, person only, also in skip-all mode, denied where nobody can answer. A relationship that cannot be read asks. Notes to a helper or the sender need no approval; `text` and `reply_to` to such a session stay refused; a note to oneself is refused. Marked the row built in `SESSION_MESSAGES.md`.

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon helpers::` (27 passed), `the_document_says_what_is_built`.

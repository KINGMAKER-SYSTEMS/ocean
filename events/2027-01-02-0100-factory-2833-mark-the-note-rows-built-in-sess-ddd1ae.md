---
time:      [01:00] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2833-mark-the-note-rows-built-in-sess-ddd1ae
type:      [docs]
area:      [platform/ocean-os] SESSION_MESSAGES.md note rows and the document test
---

Marked the Note word, the `session_send` with `note` row and the "Time for a note to be read" limit as built in `docs/SESSION_MESSAGES.md`, and named the note kind in the `kind` row of the record. The per-note approval row stays planned. `the_document_says_what_is_built` now expects the note limit (`NOTE_DAYS` days) as the last built Limits row.

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon the_document_says_what_is_built`.

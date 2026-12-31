---
time:      [21:00] [12-31-26]
date:      2026-12-31
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2830-add-note-kind-unread-note-querie-27b0df
type:      [feat]
area:      [platform/ocean-os/crates/ocean-store] notes in session_messages
---

`ocean-store` has a new row kind `SessionMessage::NOTE` for a message that expects nothing back. `save_note`, `unread_notes` (oldest first), `mark_note_read` and `expire_notes(now)` live in the new `session_messages/notes.rs`; `NOTE_DAYS` (7) is exported. A note is `done` with `finished_ms` set, the body in `result` and `reply` NULL, so task news, wakes and `due` never see it. Unread is `started_ms IS NULL`. `list` and the newest-row check in `catch_up_jobs` skip notes. No migration and no new state.

Validation: `cargo test --locked -p ocean-store --lib session_messages` (29 passed), `cargo test --locked -p ocean-daemon --bin ocean-daemon the_document_says_what_is_built` (passed), `cargo clippy --locked -p ocean-store`, `cargo fmt -p ocean-store`.

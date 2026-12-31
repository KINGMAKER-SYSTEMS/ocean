---
time:      [19:45] [12-31-26]
date:      2026-12-31
agent:     ocean-glm (glm/glm-5.4)
worktree:  factory/2790-undo-goes-before-the-next-queued-ca9fa2
type:      [fix]
area:      [platform/ocean-os/ocean-daemon] undo and message queue
---

`POST /v1/sessions/{id}/undo` (`crates/ocean-daemon/src/undo.rs`) now marks the session in `SessionMessages::undo_pending` before it waits `TURN_END` for the chat's lease and while the undo runs. `Blocked::seat` (`message_dispatcher.rs`) starts no queued message, wake or resumed message of a chat whose undo is pending, so the undo goes before the next queued message of the same session instead of losing the race when the running turn gives its lease back. Dropping the marker wakes the dispatcher; it is dropped before the route answers, and the refusal paths (a chat that keeps working, a hung-up client) drop it too. The queue rests as before when the undo carried a digest. `docs/SESSION_MESSAGES.md` marks the row `built`.

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon -- session_messages::tests::queue undo::tests the_document_says_what_is_built` (34 passed; `a_message_that_can_never_start_fails_with_the_reason` fails the same way on the untouched base, `model_unavailable` expected, `Done` got, so not this change), `cargo fmt --check -p ocean-daemon`, `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --tests`.

---
time:      [01:00] [01-01-27]
date:      2027-01-01
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2832-deliver-unread-notes-between-too-61454f
type:      [feat]
area:      [platform/ocean-os/crates/ocean-daemon] unread notes delivery
---

`TurnJobs::news` (`jobs/notes.rs`) now adds the unread notes of its session as `kind="note"` blocks (`helpers::block`), marks them read when it hands them out and remembers them in `Told`, so a note is shown once. `JobHost::news` is asked between tool calls (`agent_loop.rs`) and before the first message of a turn (`ocean-agent/src/lib.rs`), so no edit was needed in `wakes.rs`, `turn_continuation.rs`, `main.rs`, `lib.rs` or `persistent_rooms.rs`, and a note never wakes anyone. `clean_up_daily` also runs `expire_notes` (7 days unread).

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon -- jobs::tests::a_ helpers::tests::an_idle session_messages::tests::a_note` (19 passed), `cargo fmt -p ocean-daemon`.

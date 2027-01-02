---
time:      [04:47] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2943-session-messages-a-deadline-that-22eeed
type:      [fix]
area:      [platform/ocean-os] Message dispatcher sleeps at most 30 s toward a deadline, start or wake, so a moment that passed while the computer slept is acted on soon after waking
---

`until(ms)` in `message_dispatcher.rs` now caps its sleep at `LOOK_EVERY` (30 s); the dispatch loop re-reads the table after each cap. The module doc, the daemon `AGENTS.md`, and `SESSION_MESSAGES.md` (weak spot removed, Delivery text, new `built` Limits row checked by `the_document_says_what_is_built`) say so.

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon message_dispatcher` (4 passed, paused tokio clock: 1 h away returns after 30 s), `... the_document_says` (passed), `cargo fmt -p ocean-daemon -- --check` clean.

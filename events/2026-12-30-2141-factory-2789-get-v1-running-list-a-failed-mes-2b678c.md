# List a failed sessionless message among what needs a person

- worktree: factory/2789-get-v1-running-list-a-failed-mes-2b678c
- date: 2026-12-30
- time: 21:41 EST
- agent: qwen4-local (codex qwen4-uncensored:35b-a3b-q4km)
- type: feature
- area: platform/ocean-os/crates/ocean-daemon running.rs, ocean-store session_messages.rs (#2789)
- validation: `cargo test -p ocean-store --lib session_messages` (25 pass); `cargo test -p ocean-daemon --bin ocean-daemon running::tests` (10 pass, incl. the new acceptance test).

A message that no session sent and that ends without a turn, or whose deadline stops its turn, now appears in `needs_you` of `GET /v1/running` with kind `failed`, its message id, and a plain reason (deadline), inside the existing forget window and seen-marking. ocean-store gains a partial index and `unsent_failed(oldest_ms, limit)` over failed messages with `from_session IS NULL`, excluding job/asked kinds; ocean-daemon `overview()` passes `now - FORGET_AFTER` and `unsent_failure()` turns each row into a needs-you item whose id is `failed::{id}:{finished_ms}` so it stays stable until seen. Messages sent by a session keep telling their sender instead. SESSION_MESSAGES.md row marked `built`. A daemon test shows a sessionless failed-deadline message listed once in needs_you while a session-sent one is not.

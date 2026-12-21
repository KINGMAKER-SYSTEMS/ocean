time: 2026-12-21 04:30 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider protocol (host-wide local model gate)

Three fixes to the host-wide local model gate, from an independent review:
1. A gate-directory error while a turn waits no longer lets that turn in at
   once (beside the turn holding the slot). The wait repairs what it can (the
   directory, its place in line) and keeps polling; only an error lasting 5s
   falls back to the per-process gate, with a warning.
2. Ticket names zero-pad the process id and counter, so ties at the same
   instant order as numbers ("9" before "10"), not as text.
3. A pending ticket left by a process that died between creating it and moving
   it into line is swept once it is over 60s old and unlocked.

Validation: unit tests `a_brief_gate_dir_error_does_not_let_a_waiter_jump_the_holder`
(dir made unreadable for 200ms mid-wait; red: waiter admitted while held;
green: waits, then gets the slot), `ticket_names_sort_in_arrival_order` (red/green),
`an_orphaned_pending_ticket_is_swept_once_old` (red/green). Gate tests 3/3 runs
green. `cargo test -p ocean-protocol` all pass (332 unit + all integration);
clippy clean; `cargo check -p ocean-daemon` rc 0.
Not tested: a mid-wait error lasting the full 5s (falls back, by reading).

---
time:      [16:00] [01-03-27]
date:      2027-01-03
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2941-limit-ocean-floor-header-announc-6d22f9
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor header announces only connection changes, one write per second (contract §9.2)
---

Removed `aria-live` from the telemetry wrapper. A persistent empty polite region (`observatory/connection_announcement.rs`) is driven only by `client.connection`: repeated labels are silent, fast transitions coalesce to the latest state with writes at least 1000 ms apart, a trailing write flushes from a cancellable timer, and the timer drops on unmount. Shelf alerts untouched.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::connection_announcement` and `--test ocean_floor_connection_announcement`.

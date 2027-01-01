---
time:      [01:00] [01-01-27]
date:      2027-01-01
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2850-ocean-floor-refresh-after-the-no-9dbd2c
type:      [fix]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] refresh restarts a stopped connect loop
---

`ObservatoryClient` now records which generation's connect loop is running (`running`). `refresh` calls `connect` when no loop of the current generation runs (after the unsupported state or `stop`), so it fetches the snapshot, opens the live event stream, and reports Unsupported again if the routes are still missing. Refresh while the loop runs stays snapshot-only. The loop body moved into `run_connect` (re-indented only).

Validation: `cargo test --bin ocean-surface-ui observatory::adapter` (2 passed), `rustfmt --check` on adapter.rs. The wasm-only restart path itself is not exercised; the decision is the pure `loop_is_running`.

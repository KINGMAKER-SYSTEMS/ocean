# Gate status report, orphan sweep and ocean-daemon --gate-status

- worktree: factory/2291-add-gate-status-report-orphan-sw-d229d8
- date: 2026-12-21
- time: 16:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: platform/ocean-os/crates/ocean-protocol providers/openai.rs, ocean-daemon main.rs, docs/OPERATIONS.md (#2291, part of #2263)
- validation: `cargo test -p ocean-protocol gate_status`, `cargo test -p ocean-protocol orphaned_pending`, `cargo test -p ocean-daemon gate_status`; `cargo fmt` check on both crates.

Added `local_gate_dir`, `GateStatus` (live, queued, oldest wait, STUCK after 15 minutes with a free slot), `gate_status(dir)` and an orphaned pending-ticket sweep (60s) run while a waiter counts the line. `ocean-daemon --gate-status` (first argument only) prints one line per queue and exits 1 when one is STUCK. Documented in `platform/ocean-os/docs/OPERATIONS.md`.

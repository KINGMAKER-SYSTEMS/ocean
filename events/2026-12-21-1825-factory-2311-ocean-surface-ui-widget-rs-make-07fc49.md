# Float-mode URL rule extracted as a pure, unit-tested helper

- worktree: factory/2311-ocean-surface-ui-widget-rs-make-07fc49
- date: 2026-12-21
- time: 18:25 EST
- agent: qwen4 (codex qwen4-35b-a3b)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-ui/src/widget.rs (#2311)
- validation: `cargo test -p ocean-surface-ui float_mode` from apps/ocean-surface; `widget::tests::float_mode_rule_reads_query_and_hash` passes.

The float-mode detection rule ("float=1" or "mode=float" in the query, or
"float" in the hash) moved out of the browser-only `float_mode_active()` into
a pure `float_mode_from(search, hash)` helper; `float_mode_active()` now reads
the window location and delegates to it with unchanged behaviour. Native tests
cover the true cases (`?float=1`, `?mode=float`, `#float`) and false cases
(empty/empty, `?mode=dock`, `#chat`). Only widget.rs changes.

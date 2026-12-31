time:      [04:03] [12-31-26]
agent:     [qwen4] [codex qwen4-35b-a3b]
worktree:  factory/2820-ocean-floor-execution-list-roots-a077c8
type:      [fix]
area:      [apps/ocean-surface]

CI Rules failed `cargo fmt --all --check` on head 44beefce: observatory/mod.rs listed `pub mod shelf;` before `pub mod semantic_list;`, and the matching `use shelf::...` line before `use semantic_list::...`, but rustfmt sorts both alphabetically (`semantic_list` < `shelf`). Swapped each pair to rustfmt's order. No behavior change: the surface-linux job already compiled this head, and only declaration order moved. Validation: `cargo fmt --all --check` from `apps/ocean-surface/` is clean; the earlier attempt's `cargo test -p ocean-surface-ui observatory::` (55 passed) still covers the layout logic, untouched here.

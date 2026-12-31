time:      [11:00] [12-31-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2820-ocean-floor-execution-list-roots-a077c8
type:      [feat]
area:      [apps/ocean-surface]

The Ocean Floor semantic list now follows reducer contract §5.1 and §5.4. A pure `build_semantic_layout` (new `observatory/semantic_list.rs`) puts root executions newest first, nests children by `started_at` with active ones first, moves all-terminal trees into a collapsible "Completed" section, and caps the list at 500 rows. The rest collapse into one "+ N more executions — aggregate view only" row that expands to a non-interactive list of ids and phases. A terminal root with a running descendant stays in the active section so the descendant stays visible. `SemanticExecutionList` moved out of `inspector.rs`. Validation: `cargo test -p ocean-surface-ui --bin ocean-surface-ui observatory::` (55 passed) and `cargo clippy -p ocean-surface-ui`, from `apps/ocean-surface/`.

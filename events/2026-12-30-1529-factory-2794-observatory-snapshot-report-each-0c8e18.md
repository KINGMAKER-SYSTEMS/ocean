time:      [15:29] [12-30-26]
agent:     [ocean-claude] [claude-code/claude-sonnet-5-5]
worktree:  factory/2794-observatory-snapshot-report-each-0c8e18
type:      [fix]
area:      [platform/ocean-os/crates/ocean-observatory, platform/ocean-os/crates/ocean-daemon, platform/ocean-os/ops]

Observatory snapshot F8 (Task 9 review): the projection now keeps the truth of the event that created each node and edge. `ocean-observatory` gains schema step v3 (`execution_nodes.truth`, `execution_edges.truth`, additive; rows written before it default to `host_observed`), `append_event` records `event.truth` once at row creation, and `snapshot_at` reads it back. The daemon's `GET /v1/observatory/snapshot` route reports each row's recorded truth instead of hardcoding `HostObserved`; replay is unchanged (it still serves the stored envelopes). Validation: `cargo test -p ocean-observatory` (all binaries pass, including the new `snapshot_reports_the_truth_of_the_creating_event` and the v3 default assertion in the migration tests) and `cargo test -p ocean-daemon --bin ocean-daemon observatory` (route test `snapshot_reports_the_recorded_truth_of_each_node_and_edge`). `ops/ocean_week.py` now accepts `observatory.db` up to schema version 3 (it refused v3 and failed the daemon job's real-daemon test); checked with `python3 -B -m unittest test_ocean_week`.
_________________________________________________________________________________

worktree: factory/1967-ocean-dap-lib-rs-unit-test-clien-24af1b
date: 2026-12-19
time: 21:00 UTC
agent: ocean-claude
type: test
area: ocean-dap

#1967 adds a unit test that `Client::output()` routes DAP `output` events by category: no category and "stdout" to stdout, "stderr" to stderr, other categories and non-string output dropped.

Validation: `cargo test -p ocean-dap output_events_route` and `cargo fmt -p ocean-dap --check`.

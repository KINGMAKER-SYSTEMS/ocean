worktree: factory/1911-ocean-runtime-read-rs-unit-test-fb6d29
date: 2026-12-19
time: 18:38 UTC
agent: codex
type: test
area: ocean-runtime

#1911 directly covers hashline snapshot recording through
`ReadTool::for_cwd_with_snapshots` and replacement of an artifact binding by
`ReadTool::with_resources`.

Validation: `cargo test -p ocean-runtime tools::read::` passed (18 tests), and
`cargo clippy --locked -p ocean-runtime --lib --tests` completed with only
pre-existing warnings outside `read.rs`.

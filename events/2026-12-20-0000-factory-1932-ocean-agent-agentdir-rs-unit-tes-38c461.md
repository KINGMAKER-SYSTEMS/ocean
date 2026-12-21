worktree: factory/1932-ocean-agent-agentdir-rs-unit-tes-38c461
date: 2026-12-20
time: 00:00 UTC
agent: ocean-claude
type: test
area: ocean-agent

#1932 adds direct unit tests for `ModelFallback::allows` in agentdir.rs: bare model
across providers, provider/model match and mismatches, empty Allow list, and the
disabled variant.

Validation: `cargo test -p ocean-agent agentdir::` (see run summary).

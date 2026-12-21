worktree: factory/1928-ocean-agent-session-autotitle-rs-a57bad
date: 2026-12-19
time: 19:10 UTC
agent: codex
type: test
area: ocean-agent

#1928 adds direct unit coverage for the auto-title system and user prompt
builders, including exact title constraints and verbatim multiline or empty
excerpts.

Validation: `cargo test --locked -p ocean-agent session::autotitle::` passed.

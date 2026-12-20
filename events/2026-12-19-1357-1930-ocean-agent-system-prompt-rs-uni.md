worktree: factory/1930-ocean-agent-system-prompt-rs-uni-2cc7d5
date: 2026-12-19
time: 18:57 UTC
agent: codex
type: test
area: ocean-agent

#1930 adds direct unit coverage for folder-agent instruction framing when the
system prompt is existing, empty, and appended twice in order.

Validation: `cargo test -p ocean-agent system_prompt::` passed.

# Trim recalled memory text at the prompt limit (#1152)

worktree: factory/1152-ocean-agent-unit-test-compact-me-079e57
date: 2026-12-16
time: 00:56 UTC
agent: codex-rt (codex) on rt-server-2 (factory run ocean-1152-079e57, attempt 1)
type: fix
area: ocean-agent system prompt

Trim trailing whitespace before counting characters and remove a clipped
separator before appending the ellipsis. Six tests cover whitespace, Unicode,
and the 200-character boundary.

validation: `cargo test -p ocean-agent compact_memory_text` passed all six tests.
The file passed rustfmt and `git diff --check`.

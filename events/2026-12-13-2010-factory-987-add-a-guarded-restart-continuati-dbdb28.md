time: 2026-12-13 20:10 UTC
agent: codex-rt (codex)
worktree: factory/987-add-a-guarded-restart-continuati-dbdb28
type: feature
area: Ocean daemon restart continuation

Port the guarded continuation engine from #980 for issue #987. Hold the
session lease from the owed-record recheck through durable admission.
Use the current route and named-agent policy. Daemon startup continues
to settle unfinished turns and persist owed records.

Validation: turn_continuation (3), interrupted_turn (3), required_named_agent
(2), and agent_turn (6) passed. main() matches origin/main.

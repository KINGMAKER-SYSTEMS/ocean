time: 2026-12-13 21:16 UTC
agent: codex-rt (codex)
worktree: factory/987-add-a-guarded-restart-continuati-dbdb28
type: conflict resolution
area: Ocean daemon restart continuation

Preserve main's startup scheduling and restart recovery fixtures. Keep the
session operation lease through guarded admission and retain the stale-record
refusal and scoped admission-event assertions from #987.

Validation passed for the locked daemon binary filters interrupted_turn (6),
turn_continuation (4), required_named_agent (2), agent_turn (6), and
longhouse_turn_preparation_call_sites_and_order_are_exact (1). Daemon format
and lint checks passed, with warnings from lint. No conflict markers remain.

time: 2026-12-21 03:30 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider protocol (local model routes)

When `OCEAN_LOCAL_GATE_WAIT_SECS` expires, the "local model ... is busy" error
is now a 503 provider error instead of a plain error. A 503 counts as an
availability failure, so the agent's existing failover can move the turn to
the next local route in `OCEAN_LOCAL_FALLBACK`; before, the busy error could
never fail over, while a silent 30-minute round timeout could. A 503 is not
recorded by readiness as the model being unusable. Together with the previous
commit, a local route (including loopback openai-compatible) only falls back to
local routes. A cancelled wait still ends as `Cancelled`, which never fails
over.

Validation: unit test `a_busy_model_can_fail_over_and_a_cancelled_wait_cannot`
(busy → availability, status 503; cancel during a held-slot wait → Cancelled
in under 1s, not availability). Red before (busy was not availability), green
after. `cargo test -p ocean-protocol` all pass (329 unit + all integration);
clippy clean on lib and contention tests; docs-check PASS.
Not changed: `ocean-agent` (open PR #752 touches it); the reroute reason shown
for a busy failover is the generic "server error".

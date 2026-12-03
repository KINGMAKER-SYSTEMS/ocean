# WK03 review repairs, attempt 3

- date: 2026-12-03
- time: 09:26
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/420-omp-wk03-implement-single-owner-c305ac
- type: fix
- area: platform/ocean-os/plugins/ocean-subagents

All three supplied review findings were confirmed. Accepted spawn replies now
include the locally allocated run id, legacy snapshots are promoted to schema 2
before writes, and accepted dispatches arm their elapsed-time watchdog after
publication and journal settlement. Added regression checks for each behavior
and supplied the required empty journal in current-schema watchdog fixtures.
No dependencies, daemon authority, deployment, or CI configuration changed.

Validation (from platform/ocean-os):
- `python3 -B -m unittest plugins/ocean-subagents/test_ocean_subagents.py`: PASS, 51 tests.
- `python3 -B plugins/ocean-subagents/test_wire.py`: PASS.
- `python3 -m py_compile plugins/ocean-subagents/ocean-subagents.py`: PASS.

The initial identifier regression reproduced KeyError before the fix. The first
component-suite run exposed eight watchdog-fixture errors: those fixtures used
the current schema version without its required journal; fixing the fixture
made the component suite pass. No repository-wide suite was run. Active CI has
no Python formatter/linter lane. Publication and independent maintainer review
remain AgentsWorld responsibilities; no push, PR mutation, or deployment done.

# WK03 review repairs — attempt 4

date: 2026-12-03
time: 09:40 local
agent: ocean-codex
worktree: factory/420-omp-wk03-implement-single-owner-c305ac
type: review-repair
area: platform/ocean-os/plugins/ocean-subagents

All three supplied findings were valid. Reject schema-1 adoption without
mutating state because host producer fencing and legacy-writer exit proof are
not available. Atomically publish accepted runs and journal settlement, routing
follow-ups through the same journal path with unknown-outcome replay prevention.
Cap settled refusal records independently at 200, preserving unresolved holds.
Update the owning devlog, custody proposal status, and operator documentation.
No host custody rollout, deployment, or exactly-once claim is made.

Validation (from platform/ocean-os):
- `python3 -m unittest plugins/ocean-subagents/test_ocean_subagents.py`: PASS, 54 tests.
- `python3 plugins/ocean-subagents/test_wire.py`: PASS.
- `python3 -m py_compile plugins/ocean-subagents/ocean-subagents.py`: PASS.
- `sh -n plugins/ocean-subagents/install.sh`: PASS.
- `cargo xtask docs-check`: PASS (existing unused-workspace-dependency warnings).
- `git diff --check`: PASS.

New regressions exercise fail-closed legacy startup/check, durable unknown holds,
process death immediately after accepted publication for spawn and send, capacity
release after restart/completion, and bounded refusal-only persistence.

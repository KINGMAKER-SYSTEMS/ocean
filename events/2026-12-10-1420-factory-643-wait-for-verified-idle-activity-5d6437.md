# Wait for verified idle before updater promotion

- date: 2026-12-10
- time: 14:20 UTC
- worktree: factory/643-wait-for-verified-idle-activity-5d6437
- agent: codex-rt (codex)
- type: fix
- area: ocean-os supervised daemon updater (#643)

## Change

Verify executing turns and request states within one monotonic wait budget,
including the installer-lock-held recheck. Log counts and known busy session
IDs without inventing missing IDs; defer on unknown activity without rejecting
the candidate or touching the running service. Preserve restart and recovery
behavior. Document the non-atomic observations and quiet-intake window.

## Validation

- `bash -n platform/ocean-os/ops/update-ocean-daemon.sh`
- `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_update_ocean_daemon.py`
  with the prescribed scratch TMPDIR.
- Fixture-only checks; no live launchd or supervised Mac turn.

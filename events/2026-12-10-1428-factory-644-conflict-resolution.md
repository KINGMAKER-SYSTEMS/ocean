# Resolve updater promotion conflicts (#644)

- date: 2026-12-10
- time: 14:28 UTC
- worktree: factory/644-serialize-updater-promotion-and-e72ece
- agent: codex (codex)
- type: fix
- area: ocean-os supervised daemon updater

Preserve main's bounded idle observations and lock-held recheck immediately
before launchd bootout, alongside the candidate's unload, bootstrap and
verified rollback sequence. Reconcile both fixture contracts and the devlog.

Validation:
- `bash -n ops/update-ocean-daemon.sh`: passed from platform/ocean-os.
- `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_update_ocean_daemon.py`: 14 tests passed from platform/ocean-os using the prescribed scratch TMPDIR.

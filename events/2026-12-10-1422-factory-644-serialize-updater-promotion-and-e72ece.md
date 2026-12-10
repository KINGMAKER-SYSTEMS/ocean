# Serialize updater promotion and rollback through launchd unload (#644)

- date: 2026-12-10
- time: 14:22 UTC
- worktree: factory/644-serialize-updater-promotion-and-e72ece
- agent: codex (codex)
- type: fix
- area: ocean-os supervised daemon updater

Promotion and rollback now prove named-job absence before selecting and
bootstrapping the installed plist, bound unload and retry windows, and preserve
operator disablement. Recovery requires successful restart and prior-revision
health/readiness; uncertain recovery remains explicit. Idle observation and
installer behavior are unchanged.

Validation (fixture-only, prescribed scratch TMPDIR):
- `bash -n platform/ocean-os/ops/update-ocean-daemon.sh`: passed.
- `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_update_ocean_daemon.py`: 8 tests passed.

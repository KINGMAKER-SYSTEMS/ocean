# Wait for named installer jobs to unload before promotion and recovery

- date: 2026-12-10
- time: 14:19 UTC
- worktree: factory/645-wait-for-installer-unload-before-5c6949
- agent: codex-rt (codex)
- type: fix
- area: ocean-os daemon installer (#645)

Require launchctl status 113 before promoting or bootstrapping either named
job, allow 60 seconds for graceful unload and 10 seconds for bootstrap retries,
and let daemon RunAtLoad start the daemon without kickstart. Roll back the
daemon and applicable updater snapshots with prior-revision readiness checks;
retain private backups on unproven recovery. Updater implementation unchanged.

Validation (factory scratch TMPDIR; mocked services only):
- `bash -n platform/ocean-os/ops/install-ocean-daemon.sh`, `bash -n platform/ocean-os/ops/update-ocean-daemon.sh`, and `bash -n platform/ocean-os/ops/uninstall-ocean-daemon.sh`: passed.
- `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py`: 21 passed.
- `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_update_ocean_daemon.py`: 5 passed.
- `git diff --check`: passed.

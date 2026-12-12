# Daemon updater idle wait (#845)

- worktree: factory/845-daemon-updater-release-the-run-l-98e759
- date: 2026-12-12
- time: 21:28 UTC
- agent: codex-rt (codex)
- type: fix
- area: Ocean OS daemon updater

Release the run lock after artifact preparation and recheck the fetched
main ref during idle polling and under the install lock before restart.
Use unique temporary files for concurrent status writes.

Validation from platform/ocean-os: `bash -n ops/update-ocean-daemon.sh`
and `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_update_ocean_daemon.py`.
The fixtures cover concurrent builds and idle waits, supersession during
polling and at promotion, and one restart for two runs targeting the same SHA.

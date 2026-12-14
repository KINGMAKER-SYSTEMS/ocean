time: 2026-12-14 21:21 UTC
agent: codex-rt (codex)
worktree: factory/1064-extract-shared-idle-and-restart-63776a
type: refactor
area: Ocean OS source daemon updater

Extracted the idle and launchd restart helpers. The source installer publishes
and rolls back the helper with the updater, and the deployed updater requires
its sibling helper before doing any work.

Validation from platform/ocean-os:
- `bash -n` on the installer, updater, and shared helper.
- `python3 -B ops/test_install_ocean_daemon.py` and `python3 -B ops/test_update_ocean_daemon.py`.

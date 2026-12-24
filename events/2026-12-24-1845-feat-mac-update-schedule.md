# Do not restart an overloaded daemon when there is no new version for it

- worktree: feat/mac-update-schedule
- date: 2026-12-24
- time: 18:45 UTC
- agent: claude (claude-opus-5-6)
- type: review
- area: ocean-os ops, supervised daemon updater
- validation: `bash -n` on the changed scripts; `python3 ops/test_update_ocean_daemon.py`, `python3 ops/test_install_ocean_daemon.py`, `python3 ops/test_ocean_update.py`; `cargo xtask docs-check`. The two new tests fail on the previous scripts. All launchd, build and network commands are fixtures.

Corrections after review. The updater restarts a daemon on its installed version, or builds within six hours of an update, only when every endpoint refuses or drops the connection. Before, timeouts counted too, so an overloaded daemon could lose its turn while main's checks were pending. A daemon that times out can still be replaced by a new version, as before. A successful run no longer deletes `update/pending`, because the file may already name the finished build of another run; the next run drops an installed build by itself. `ops/README.md` now says that launchd keeps the variables it loaded, and no longer says that nothing is restarted without a new version.

# Install only the update schedule on a Mac, and keep a finished build until the daemon is idle

- worktree: feat/mac-update-schedule
- date: 2026-12-24
- time: 00:34 UTC
- agent: claude (claude-opus-5-6)
- type: feature
- area: ocean-os ops, supervised daemon updater
- validation: `bash -n` on the four changed scripts; `python3 ops/test_update_ocean_daemon.py`, `python3 ops/test_install_ocean_daemon.py`, `python3 ops/test_ocean_update.py`; `cargo xtask docs-check`. All launchd, build and network commands are fixtures.

`ops/install-ocean-daemon-update.sh` now also works on macOS, where it stopped with exit 69. It installs or refreshes only the updater LaunchAgent, its script and helper. It never writes the daemon's plist, launcher or selection and never unloads the daemon. It keeps the environment variables of an installed updater job, and puts the previous files and job back when the new one does not load. Until now a Mac could get the schedule only through the full installer, which also rewrites the daemon's plist and restarts the daemon.

The updater keeps a finished build in `update/pending` until the daemon is idle, for up to 24 hours. Before, a run dropped its build when `main` moved during the wait, so a busy daemon on a busy repository never got an update. A waiting build is installed only while it is not rejected and `origin/main` still contains it. A new build starts six hours after the last update (`OCEAN_UPDATE_MIN_AGE`) and with 10 GB of free disk space. Because the installed version is now normally behind `main`, an unreachable daemon comes back on the installed version when `main` cannot be built at that moment. The updater reads the daemon's address from its service, so a daemon on another address does not look dead. It also accepts the list of login items that newer macOS versions print after the disabled services; before, it took that for an unknown state and refused every restart.

`ops/install-ocean-daemon.sh` replaces every installed updater script whose content the repository knows, instead of one fixed hash, and still refuses a local change.

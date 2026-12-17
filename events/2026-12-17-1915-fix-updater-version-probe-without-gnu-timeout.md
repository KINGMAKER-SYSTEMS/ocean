# Daemon updater: version probe works on a Mac without GNU coreutils

- worktree: fix/updater-version-probe-without-gnu-timeout (off main bb1840ad)
- date/time: 2026-12-17 19:15 UTC
- agent: Claude Opus 5.5 (EC session, Sam onboarding)
- type: fix
- area: platform/ocean-os/ops (daemon self-updater)

- `ops/update-ocean-daemon.sh` `built_rev`: `timeout 20` now wraps `env -i ...` instead of sitting inside it.
  On stock macOS `timeout` is the shell function from `ocean-daemon-update-common.sh`, and `env` runs only
  programs, so the probe printed nothing and every build was rejected as `build-rev-mismatch` (seen on
  Sam's MacBook: bb1840ad built in 6m28s, then "built binary reports rev ''", sha rejected).
- `ops/test_update_ocean_daemon.py` `PortableTimeout`: the fallback runs a command under `env -i`, and a
  source guard fails any helper-sourcing script that reaches `timeout` through `env`. The fixture's mock
  `timeout` program had hidden this.
- Validation (rt-server-1, Linux, python3): `python3 -m unittest ops.test_update_ocean_daemon` 35 tests OK.
  Red proof: on the old script the new guard fails (`PortableTimeout` 4 tests, failures=1).

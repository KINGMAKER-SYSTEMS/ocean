# Daemon updater runs on stock macOS

- date: 2026-12-12
- time: 00:10 UTC
- agent: claude-code (Claude Opus 5.5)
- worktree: claude/updater-portable-timeout
- type: fix
- area: platform/ocean-os ops/update-ocean-daemon.sh

`ops/update-ocean-daemon.sh` bounds every `launchctl` call with GNU
`timeout`, which macOS does not ship. On a Mac without Homebrew coreutils
the scheduled updater could never restart the daemon; rolling the mesh fixes
out to one such machine needed a hand-made shim on PATH.

The updater now uses `timeout` when present, then `gtimeout`, then the
system `perl`'s `alarm` (which outlives exec), and reports expiry as 124 in
every case, so the existing status handling is unchanged. With none of them
it exits 69 before taking the run lock.

Validation: `python3 -m unittest ops.test_update_ocean_daemon` (16 tests,
including `PortableTimeout`: expiry 124, success 0, failure 1, missing
command 127 through the perl path; exit 69 with no tool).

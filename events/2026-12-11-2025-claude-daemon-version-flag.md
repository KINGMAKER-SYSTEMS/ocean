# ocean-daemon --version for the updater's revision proof

- date: 2026-12-11
- time: 20:25 UTC
- agent: claude-code (Claude Opus 5.5)
- worktree: claude/daemon-version-flag
- type: fix
- area: platform/ocean-os daemon startup and ops/update-ocean-daemon.sh

The updater (#511) proves a fresh build's revision by grepping the output of
`ocean-daemon --version` for a 12-hex sha. The daemon had no such flag: it
logged startup config, failed to bind the probe's port 1, and printed no
revision, so every real build was rejected as `build-rev-mismatch` (seen on
the Mac mini and MacBook Air for 78738506). The test fixture's fake binary
printed a sha, which hid it.

`ocean-daemon --version` (or `-V`) now prints `ocean-daemon <OCEAN_BUILD_REV>`
and exits before logging, config validation, stores or the listener.

Validation: `tests/version_flag.rs` runs the binary with both flags against
an occupied port and a disposable home, and asserts the revision line, empty
stderr, and no config or room store; a unit test pins that only a leading
flag counts.

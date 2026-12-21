# Ops README: Install on macOS subsection for the browser pool

- worktree: ec/ocean-vm-pool-installer
- date: 2026-12-21
- time: 12:45 EST
- agent: Claude Code (claude-sonnet-5-5)
- type: docs
- area: platform/ocean-os/ops/README.md (new "Install on macOS" subsection after the Browser pool section)
- validation: flags, defaults, VM sizes, paths, the LaunchAgent arguments and the `ocean-pool-egress` commands were checked against `ops/install-browser-pool.sh`, `deploy/dev.risingtides.ocean-browser-pool.plist` and `ops/browser-pool/ocean-pool-egress`. No docs check was run.

Added as a separate heading just before "Local model sessions", so it merges as an append after the pool-integration docs. States that a shared host needs its owner's OK.

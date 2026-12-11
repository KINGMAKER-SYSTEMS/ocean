# Launcher reads OCEAN_MESH_PEERS from mesh.env

- date: 2026-12-11
- time: 20:31 UTC
- agent: claude-code (Claude Opus 5.5)
- worktree: claude/mesh-env-file
- type: fix
- area: platform/ocean-os deploy/ocean-daemon.sh, ops/README.md

A supervised daemon's `OCEAN_MESH_PEERS` (#758) lived only in the installed
plist, which the installer re-renders from the template, so a reinstall
silently removed the peer's models from the picker. The launcher now also
reads `~/.config/ocean-rs/mesh.env` with the same rules as `federation.env`:
owned by the user, not group/other-writable, parsed as data, only the
allowlisted key, and a value already set wins. The loader is shared, and each
file accepts only its own keys.

Validation: `ops/test_install_ocean_daemon.py` `LauncherEnvFileContract`
(four cases; three fail on the previous launcher) and the full installer suite.

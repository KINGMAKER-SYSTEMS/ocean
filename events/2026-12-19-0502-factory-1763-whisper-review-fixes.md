# Repair Whisper installer review findings (#1763)

- worktree: factory/1763-add-whisper-cpp-launchagent-temp-016d63
- date: 2026-12-19
- time: 05:02 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol), local factory run ocean-1763-016d63, attempt 1
- type: fix
- area: platform/ocean-os/deploy, platform/ocean-os/ops
- validation: bash syntax and ShellCheck passed for install-whisper-server.sh; PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_whisper_server.py (24 passed); PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py OpsDocContract (3 passed); git diff --check.

Addressed the four unique findings (the supplied review repeated each): require
FFmpeg on the LaunchAgent PATH before publication; snapshot and recover the
previous plist and loaded state after reload failure; use an owner-only conversion
cache with abandoned-recording cleanup before each server start and on uninstall;
and reject model destinations that are directories or symlinks to directories.
Failed supervision recovery explicitly reports unproven recovery and retains the
private plist backup. Extended offline fixtures and updated ops/component contracts.

No live launchd operations, package installation or model downloads were performed.
The supplied .factory-issue.md was absent from this working copy; review used the
provided issue excerpt and tracked contracts. HTTP /inference readiness remains
the separately scoped follow-up.

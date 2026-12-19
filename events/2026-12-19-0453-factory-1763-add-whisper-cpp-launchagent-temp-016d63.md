# Add local Whisper STT LaunchAgent and installer (#1763)

- worktree: factory/1763-add-whisper-cpp-launchagent-temp-016d63
- date: 2026-12-19
- time: 04:53 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol), local factory run ocean-1763-016d63, attempt 1
- type: feature
- area: platform/ocean-os/deploy, platform/ocean-os/ops
- validation: `bash -n platform/ocean-os/ops/install-whisper-server.sh`; `platform/ocean-os/ops/install-whisper-server.sh --help`; `shellcheck platform/ocean-os/ops/install-whisper-server.sh`; `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_whisper_server.py` (17 tests); `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py OpsDocContract`; sample template rendered in a temporary directory and validated with `plutil -lint`; `git diff --check`.

Added the tracked loopback-only Whisper LaunchAgent template and executable core
installer. Installation provisions Homebrew whisper-cpp, resolves pinned,
overridden, or official LFS SHA-256 checksums, atomically verifies/replaces models,
and validates and atomically publishes the rendered plist. Reload and uninstall
prove job absence using launchctl print status 113; uninstall preserves models
unless purge is explicit. Updated the component devlog/index and ops guide.

Offline fixtures preserve process HOME, redirect copied home-path tokens and
Homebrew search paths, and substitute package/network/service commands. They
cover argument errors, default and alternate model checksums, cache reuse,
failed-download preservation, XML/sed escaping, bounded fail-closed launchd
transitions, and uninstall/purge. No live launchd operations, model downloads,
or package installation were performed. HTTP /inference readiness remains the
separately scoped follow-up.

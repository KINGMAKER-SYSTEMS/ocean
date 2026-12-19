# Harden Whisper installer recovery and startup (#1763)

- worktree: factory/1763-add-whisper-cpp-launchagent-temp-016d63
- date: 2026-12-19
- time: 05:12 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol), local factory run ocean-1763-016d63, attempt 1
- type: fix
- area: platform/ocean-os/deploy, platform/ocean-os/ops
- validation: bash -n and shellcheck passed for platform/ocean-os/ops/install-whisper-server.sh; TMPDIR="$PWD/.factory-scratch/tmp" PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_whisper_server.py (28 passed); after extending the concurrency barrier to recovery, the same command with WhisperInstaller.test_install_and_uninstall_cannot_overlap_promotion_or_recovery passed (1 test); TMPDIR="$PWD/.factory-scratch/tmp" PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py OpsDocContract (3 passed).

Addressed all five distinct findings (each appeared twice): EXIT-triggered
rollback now covers INT/TERM during promotion and preserves the failure status
and backup on unproven recovery; install and uninstall hold a shared private lock
through recovery; the selected executable must advertise --tmp-dir before
publication; each launch recreates and validates its owner-only conversion cache;
and the offline fixture replaces the complete service FFmpeg search path.
Regression fixtures cover interrupted unload/bootstrap, failed recovery backup
retention, competing install/uninstall during promotion and recovery, incompatible
server help, and missing, permissive, symlinked or non-directory cache paths.
Updated the owning component contract and ops instructions.

No live launchd operations, package installations or model downloads were run.
The supplied .factory-issue.md is absent; used the issue excerpt and tracked
contracts. HTTP /inference readiness remains the separately scoped follow-up.

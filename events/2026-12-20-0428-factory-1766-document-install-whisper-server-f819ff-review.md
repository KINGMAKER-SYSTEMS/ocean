# Separate Whisper setup and destructive removal examples

- worktree: factory/1766-document-install-whisper-server-f819ff
- date: 2026-12-20
- time: 04:28 EST
- agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol)
- type: docs
- area: ocean-os ops documentation (#1766 review repair)
- validation: `(cd platform/ocean-os && cargo xtask docs-check)` passed (32 packages, 185 active Markdown files, 284 local links); `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py OpsDocContract` passed (3 tests); `bash -n platform/ocean-os/ops/uninstall-ocean-daemon.sh` passed; a Python assertion verified five separate Bash blocks for setup, model selection, log inspection, uninstall, and purge.

Accepted the duplicated review finding once: the combined example executed model
selection, uninstall, and destructive purge immediately after installation.
Split these operations into separate copyable blocks and explicitly warned that
purge deletes all downloaded models. Updated the owning devlog contract to retain
this separation. Daemon template warnings are unchanged. No live installation,
launchd operation, or model download was performed.

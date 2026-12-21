# Document supervised local Whisper STT setup

- worktree: factory/1766-document-install-whisper-server-f819ff
- date: 2026-12-20
- time: 04:27 EST
- agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol)
- type: docs
- area: ocean-os ops and voice documentation (#1766)
- validation: `(cd platform/ocean-os && cargo xtask docs-check)` passed (185 active Markdown files, 284 local links); `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py` passed (27 tests, including OpsDocContract and ToolchainPinContract); `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_whisper_server.py` passed (39 tests); `bash -n platform/ocean-os/ops/install-whisper-server.sh` and `bash -n platform/ocean-os/ops/uninstall-ocean-daemon.sh` passed.

Expanded the existing ops section with the default model filename, idempotent
re-run behavior, log inspection, and explicit uninstall/purge commands. Corrected
the stale readiness note to match the installer's managed-listener and silent-WAV
HTTP check. Added a voice-adjacent operator note for the local inference URL and
`voice.stt.local_url`, without claiming an implemented daemon fallback chain.
Updated owning devlog contracts and named the installer/template in child indexes;
retained the existing narrow offline verification commands and daemon warnings.
No live installation, launchd operation, or model download was performed.

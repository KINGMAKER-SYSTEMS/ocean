# install-whisper-server.sh: silent-WAV /inference health check (#1764)

worktree: factory/1764-add-inference-silent-wav-health-41245d
date: 2026-12-19
time: 14:16 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on studio (factory run ocean-1764-41245d, attempt 1)
type: feature
area: platform/ocean-os/ops

`platform/ocean-os/ops/install-whisper-server.sh` now verifies the service after
`bootstrap_unloaded`: `generate_silent_wav` writes a 1-second 16 kHz mono
16-bit PCM WAV (stdlib `wave`, 16,000 zero frames, 32,044 bytes) into a staged
mktemp directory removed by the EXIT cleanup, and `wait_for_inference` POSTs it
to `http://127.0.0.1:<port>/inference` (`--noproxy 127.0.0.1`, bounded timeouts)
until HTTP 200 (up to 30 attempts with 1s sleep; `OCEAN_WHISPER_HEALTH_ATTEMPTS`
overrides). Failure exits non-zero pointing at
`$HOME/Library/Logs/ocean-whisper/stderr.log`; success prints the URL and a
`voice.stt.local_url` hint. Fixtures mock `curl`, `launchctl`, and `brew`, so no
live launchd or model downloads occur.

Validation:
- `bash -n platform/ocean-os/ops/install-whisper-server.sh` (passed)
- Standalone `generate_silent_wav` verification in a temp directory (`params=(1, 2, 16000, 16000), bytes=32044, silent=True`)
- `PYTHONDONTWRITEBYTECODE=1 python3 -u platform/ocean-os/ops/test_install_whisper_server.py -v` — 32 passed (4 new: WAV shape/silence/cleanup/URL, retry, bounded failure, attempts validation)

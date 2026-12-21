# install-whisper-server.sh: model rollback, loopback listener ownership, and curl probe hardening (#1764)

worktree: factory/1764-add-inference-silent-wav-health-41245d
date: 2026-12-19
time: 14:47 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on studio (factory run ocean-1764-41245d, attempt 1)
type: fix
area: platform/ocean-os/ops

Addressed all four Codex review findings on `platform/ocean-os/ops/install-whisper-server.sh`:
- Preserve the previous model file across promotion and health probing: stage verified downloads in `MODEL_TMP` until promotion, snapshot any existing `$MODEL_PATH` via zero-copy `ln -Pf` (with `cp -Pp` fallback) into `MODEL_BACKUP`, restore `$MODEL_PATH` (or remove a newly created model) in `restore_previous`, and drop `MODEL_BACKUP` only after `wait_for_inference` succeeds.
- Narrow `listener_owned_by_pid` from all TCP listeners on `$PORT` to listeners reachable on `127.0.0.1:$PORT` via `lsof -nP -i4TCP:$PORT -sTCP:LISTEN -F pn`, matching only `n127.0.0.1:$PORT` and `n*:$PORT` (IPv4 and dual-stack wildcard listeners) while ignoring IPv6-only and unrelated IPv4 addresses.
- Harden the `/inference` `curl` health probe by passing `-q` as the first argument to ignore user `.curlrc` defaults and streaming the WAV over stdin (`-F "file=@-;filename=silence.wav;type=audio/wav" ... < "$wav"`) so special characters in `TMPDIR` (commas, semicolons, quotes) cannot interfere with curl's multipart form parser.
- Updated `platform/ocean-os/AGENTS.md` and expanded `platform/ocean-os/ops/test_install_whisper_server.py` with offline fixtures covering replaced-model rollback, unrelated IPv4 and wildcard listeners, special-character `TMPDIR`, and a real-`curl` loopback probe against a poisoned `.curlrc`.

Validation:
- `bash -n platform/ocean-os/ops/install-whisper-server.sh` (passed)
- `PYTHONDONTWRITEBYTECODE=1 python3 -u platform/ocean-os/ops/test_install_whisper_server.py -v` (39/39 passed)

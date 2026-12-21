# install-whisper-server.sh: health-probe rollback, listener ownership, and uninstall validation (#1764)

worktree: factory/1764-add-inference-silent-wav-health-41245d
date: 2026-12-19
time: 14:36 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on studio (factory run ocean-1764-41245d, attempt 1)
type: fix
area: platform/ocean-os/ops

Addressed all three Codex review findings on `platform/ocean-os/ops/install-whisper-server.sh`:
- Keep `PROMOTING=1` armed across `bootstrap_unloaded` and `wait_for_inference`, clearing `PLIST_TMP` right after the plist move and clearing `PROMOTING=0` only after the health probe succeeds, so failed or interrupted probes restore the previous plist and loaded state (or remove a failed fresh install).
- Verify before and after accepting HTTP 200 in `wait_for_inference` that the running PID supervised by `launchctl print` under `dev.risingtides.ocean-whisper` is the sole TCP listener on `$PORT` via `lsof -nP -iTCP:$PORT -sTCP:LISTEN -t`, rejecting responses from foreign or replaced listeners.
- Scope `OCEAN_WHISPER_HEALTH_ATTEMPTS` validation to installation (`UNINSTALL == 0`) so an invalid exported value cannot block `--uninstall` or `--uninstall --purge`.
- Updated `platform/ocean-os/AGENTS.md` and added offline fixture tests covering rollback on probe failure, rollback on SIGINT/SIGTERM during the probe, foreign/shared/stopped/replaced listener rejection, and uninstall with invalid `OCEAN_WHISPER_HEALTH_ATTEMPTS`.

Validation:
- `bash -n platform/ocean-os/ops/install-whisper-server.sh` (passed)
- `PYTHONDONTWRITEBYTECODE=1 python3 -u platform/ocean-os/ops/test_install_whisper_server.py -v` — 35/36 passed in full sweep, remaining barrier test (`test_install_and_uninstall_cannot_overlap_promotion_or_recovery`) passed in isolated run (36/36 total)
- `PYTHONDONTWRITEBYTECODE=1 python3 -u platform/ocean-os/ops/test_install_whisper_server.py -v` on the 9 targeted health/rollback/listener/uninstall tests — 9 passed

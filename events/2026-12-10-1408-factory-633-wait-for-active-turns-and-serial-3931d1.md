---
date: 2026-12-10
time: "14:08 UTC"
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
worktree: factory/633-wait-for-active-turns-and-serial-3931d1
type: fix
area: ocean-os/ops
---

# Wait for activity and serialize supervised restarts (#633)

- Bound the updater's idle deadline including HTTP observations, report executing
  turns/nonterminal requests and session IDs, fail closed on unavailable/invalid
  observations, and recheck under the shared installer lock before promotion.
  Idle timeout preserves the running selection and permits the next update retry.
- Replace forced kickstarts with asynchronous bootout/disappearance polling and
  bounded bootstrap retries against the installed plist, including rollback.
  Default unload allowance is 60 seconds, beyond the daemon's 20-second drain.
  Only launchctl's explicit absent-job status permits bootstrap. Preserve
  revision-specific health/readiness checks and disabled-label overrides.
- Apply unload/retry discipline to installer promotion/rollback and updater-agent
  reload; successful RunAtLoad bootstrap starts the daemon exactly once.
- Extend isolated fixtures for terminal transitions, timeout, failed/unavailable
  observations, lock-held recheck, asynchronous unload, transient bootstrap,
  disabled labels, and verified/unproven rollback. Document the non-atomic
  quiet-intake window in the ops guide and refresh the owning devlog contract.

Validation: `bash -n platform/ocean-os/ops/update-ocean-daemon.sh
platform/ocean-os/ops/install-ocean-daemon.sh`; `PYTHONDONTWRITEBYTECODE=1 python3
platform/ocean-os/ops/test_update_ocean_daemon.py` (9 tests); and
`PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py`
(19 tests). Final checks repeat these commands after the local commit. No live
launchd, provider, credentials, or deployment operations were used. The authorized
supervised-Mac 60-second bash-turn acceptance test remains a release follow-up;
this Linux host cannot supply that evidence.

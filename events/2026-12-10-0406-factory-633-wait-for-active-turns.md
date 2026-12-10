---
date: 2026-12-10
time: "04:06 UTC"
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
worktree: factory/633-wait-for-active-turns-and-serial-faa196
type: fix
area: ocean-os/ops
---

## Issue #633 — idle-aware serialized supervised restarts

- Bound updater activity observation and polling by elapsed deadlines; fail closed
  on unavailable/invalid metrics and request snapshots. Report active turn/request
  counts and session IDs, retry busy timeouts next update, and recheck under the
  shared installer lock immediately before promotion.
- Preserve operator-disabled labels and previous artifact selection. Replace
  forced kickstart with named-job bootout, up-to-60-second unload polling, and
  bounded bootstrap retries against the installed plist. Apply the same sequence
  to installer promotion and both rollback paths, retaining revision-specific
  health/readiness verification and unproven-recovery reporting.
- Extend offline fixtures for busy-to-terminal requests, busy/unavailable/invalid
  timeout, lock-time activity changes, async unload, transient bootstrap failure,
  single-bootstrap success, disabled labels, and verified/unproven rollback.
  Every fixture rejects bootstrap before unload and any forced kickstart.
- Update the owning devlog and operations guide with the remaining non-atomic
  quiet-intake window and separate authorized-Mac live acceptance procedure.

## Validation

From repository root (fixtures only, no live launchd):

- `bash -n platform/ocean-os/ops/update-ocean-daemon.sh platform/ocean-os/ops/install-ocean-daemon.sh`
- `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_update_ocean_daemon.py`
  — 10 tests passed.
- `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py`
  — 19 tests passed.
- `git diff --check` — passed.

The authorized supervised-Mac 60-second bash-turn check was not run on this
Linux fixture host. No service installation, live launchd call, deployment, or
provider use was performed.

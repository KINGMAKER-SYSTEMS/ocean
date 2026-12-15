time: [04:15 UTC] [2026-12-15] UTC
agent: [ocean-codex] [factory run ocean-1102-4cc8f7, attempt 2]
worktree: [factory/1102-unified-cross-platform-ocean-aut-4cc8f7]
type: [feature]
area: [ocean-os] [ops] [packaging] [deploy]

Issue #1102. Unify source daemon updates across launchd and systemd user
services, detecting ocean-rs.service or ocean-daemon.service without changing
daemon enablement. Linux promotion proves stop before atomic selection changes,
clears named-unit start-limit counters, and verifies health/readiness revision;
failed promotion restores and verifies the previous selection. Preserve the
launchd disabled-map, explicit unload and bounded bootstrap safeguards.

Fully unreachable health and activity endpoints permit supervised recovery,
rechecked under the shared installer lock. Already-current but dead or stale
listeners can recover without rebuilding. Busy, malformed and partial outages
still defer promotion. Atomic status JSON retains the last verified update time
alongside revision and failure/recovery reasons. Package updates defer daemon
ownership to an installed/active Linux source timer as they already do on macOS.

Add the isolated Linux timer installer and service/timer templates (20–25 minute
cadence). Document immutable-layout provisioning, schedule removal, lingering,
status readback and non-atomic intake observations; refresh owning devlogs.

Validation (fixture-only; no live supervisors, credentials or fleet changes):
- bash -n passed for ops/update-ocean-daemon.sh,
  ops/install-ocean-daemon-update.sh, packaging/npm/ocean-daemon-update-common.sh,
  packaging/npm/ocean-update.sh and ops/uninstall-ocean-daemon.sh.
- PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_update_ocean_daemon.py:
  33 tests passed, including unit-template and timer-installer contracts.
- PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py:
  27 tests passed.
- PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_ocean_update.py:
  18 tests passed.

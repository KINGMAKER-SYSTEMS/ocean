time: [01:53] [04-12-26] America/New_York (06:53 UTC)
agent: [codex]
worktree: [factory/499-auto-update-the-ocean-daemon-fro-940cc7]
type: [review repair]
area: [Ocean OS] [operations] [testing]

Addressed both PR #511 review findings in AgentsWorld run ocean-511-aef131, attempt 1.
Require completed results for both named build checks before building a revision.
After either promotion failure, verify the restarted previous revision with
bounded health and readiness probes. Report unproven recovery in the log and status.

Validation:
- `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_update_ocean_daemon.py` reproduced both findings on the original script and passed all 5 tests after the repair.
- `PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_install_ocean_daemon.py` passed all 14 tests.
- `PYTHONDONTWRITEBYTECODE=1 python3 .github/test-build-scope.py` passed all 7 tests.
- `/bin/bash -n platform/ocean-os/ops/update-ocean-daemon.sh` passed.

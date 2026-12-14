time: 2026-12-14 21:16 UTC
agent: codex-rt (codex)
worktree: factory/1010-ocean-update-brings-the-running-fc8611
type: feature
area: Ocean daemon package updates

Package updates compare the installed release revision with daemon health, share
the source updater's idle observation, and restart the verified sibling PID or
promote through the named supervisor with rollback. A missing helper defers the
restart after package installation. The protected release workflow changes are
recorded in the checked staging patch for the Foreman.

Validation from platform/ocean-os:
- `python3 -B ops/test_ocean_update.py` passed 9 tests.
- `python3 -B ops/test_update_ocean_daemon.py` passed 18 tests.
- `python3 -B ops/test_install_ocean_daemon.py` passed 27 tests.
- Shell syntax checks and `bash packaging/npm/test-package.sh <staged-fixture>`
  passed. The npm fixture used a local tarball and the Linux platform override.
- `git apply --check` passed for the release workflow patch.

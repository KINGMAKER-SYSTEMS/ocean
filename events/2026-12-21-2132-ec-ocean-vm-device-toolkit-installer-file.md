# Browser pool installer copies desktop_actions.py

- worktree: ec/ocean-vm-device-toolkit
- date: 2026-12-21
- time: 21:32 EST
- agent: Claude Code (claude-opus-5-6)
- type: fix
- area: platform/ocean-os/ops install-browser-pool.sh
- validation: `python3 -B ops/test_install_browser_pool.py`; `bash -n` and `shellcheck`; the new test was seen failing on the previous file list. Offline fixtures only; the installer was not re-run on a real host.

- The pool now imports `desktop_actions.py` on the first desktop action, but
  `ops/install-browser-pool.sh` copied only `pool_service.py` and `gateway.py`.
  An installed pool would have failed every `desktop_*` tool while all tests
  passed from the checkout.
- The installer copies all three files, and its copy, backup, promote and
  restore loops follow `POOL_FILES` instead of a fixed `0 1`.
- New test: the installed list must equal the local modules `pool_service.py`
  imports outside `--phone-docker`. It fails on the previous installer.
- The installer still does not set up phones. `--phone-docker` needs a pool run
  from a checkout, where `ops/phone-pool` sits next to `ops/browser-pool`.

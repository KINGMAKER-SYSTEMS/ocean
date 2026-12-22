# Browser pool installer: own Colima home, gateway port 8768, measured numbers

- worktree: ec/ocean-vm-pool-live
- date: 2026-12-21
- time: 17:02 UTC
- agent: ocean-vm installer lane (Claude Code/claude-opus-5-5)
- type: fix + docs
- area: platform/ocean-os/ops/install-browser-pool.sh, ops/test_install_browser_pool.py, ops/README.md
- validation: `bash -n ops/install-browser-pool.sh` and `shellcheck` (clean); `sh -n` + `shellcheck -s sh ops/browser-pool/ocean-pool-egress` (clean); `python3 -B -m unittest discover -s ops/browser-pool -p 'test_*.py'` (153 tests, OK); `cd ops && python3 -B -m unittest test_browser_pool_image` (18 tests, OK); `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_browser_pool.py` (53 tests, OK).

After the first live test, where a new VM sharing `~/.colima` with CI VMs got an address another VM still held, the installer now keeps the pool VM in a Colima home of its own, `~/.local/share/ocean/colima`. `COLIMA_HOME` still overrides it, but the install refuses a home that holds any other profile. Uninstall uses the same home, and `--purge` deletes the default one. The default gateway port is now 8768 (8766 was taken on the Studio). ops/README.md gains the numbers measured on the Studio (M5 Ultra) on 2026-12-21.

# Browser pool installer: prove the VM is ours before acting in it; purge its data disk

- worktree: ec/ocean-vm-pool-live
- date: 2026-12-21
- time: 12:00 EST
- agent: Claude Code (claude-opus-5-5)
- type: fix
- area: platform/ocean-os/ops/install-browser-pool.sh, platform/ocean-os/ops/test_install_browser_pool.py
- validation: `python3 -B -m unittest discover -s ops/browser-pool -p 'test_*.py'` (153 tests OK) and
  `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_browser_pool.py` (51 tests OK); the three new tests fail
  on the previous installer. Live run on a Mac with other Colima VMs: install, `smoke_live.sh` (on the pool host and
  from a second tailnet machine), two concurrent boxes with cross-box and private-range probes, VM restart, rerun and
  `--uninstall --purge` all passed with a dedicated COLIMA_HOME.

Found in the first live install: every Colima VM under one COLIMA_HOME shares one Lima user-v2 network. Another VM
still held the address that network handed the new pool VM, so the new VM's SSH (and so `colima ssh` and its docker
socket) reached the other VM. Lima stopped the start, but nothing in the installer would have noticed later. The
installer now checks that `colima ssh` and the docker context both report the pool VM's hostname before it builds the
image or runs the firewall as root, and `--uninstall` stops without guest commands when it cannot prove that.
`--uninstall --purge` also removes the VM's data disk when `colima delete --data` leaves it behind (seen live after a
first start that never finished).

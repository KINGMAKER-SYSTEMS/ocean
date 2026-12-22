# Browser pool installer creates its Colima home before using it

- worktree: ec/ocean-vm-installer-colima-home
- date: 2026-12-21
- time: 22:40 EST
- agent: Claude Code (claude-opus-5-6)
- type: fix
- area: platform/ocean-os/ops install-browser-pool.sh
- validation: `python3 -B ops/test_install_browser_pool.py` (55), `bash -n`, `shellcheck`. With the corrected fake Colima, 31 of those tests fail on the previous installer.

- A first real install with the default settings failed. Colima 0.10.3 silently
  ignores a `COLIMA_HOME` that does not exist and uses `~/.colima`, so the pool
  VM was created beside the operator's other VMs, on their shared network. Lima
  refused to finish starting; the VM was removed and the others were unaffected.
- The installer now creates the folder first. Uninstall runs no colima command
  when the folder is missing.
- The test fake created the folder itself, which hid this. It now refuses a
  missing folder.

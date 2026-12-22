# Browser pool starts its own VM after a reboot

- worktree: ec/ocean-vm-pool-reboot
- date: 2026-12-21
- time: 22:49 EST
- agent: Claude Code (claude-opus-5-6)
- type: fix
- area: platform/ocean-os/ops browser-pool, install-browser-pool.sh; deploy plist
- validation: browser-pool unit tests (185), phone-pool (97), `ops/test_install_browser_pool.py` (55), `bash -n`, `shellcheck`, `plutil -lint`

- Nothing started the `ocean-browsers` VM after a host reboot. launchd restarted
  the pool service every 10 seconds and it exited each time, until someone
  started the VM by hand.
- The service now runs the installer's own start command when Docker does not
  answer: once at start-up, and after three failed sweeps while running. It
  refuses leases until isolation is proven again.
- The command is rendered by the installer, so `--mount none` and the caps match.
  It is refused when `COLIMA_HOME` is missing.

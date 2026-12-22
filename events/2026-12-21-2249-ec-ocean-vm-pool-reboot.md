# Browser pool starts its own VM after a reboot

- worktree: ec/ocean-vm-pool-reboot
- date: 2026-12-21
- time: 22:49 EST
- agent: Claude Code (claude-opus-5-6)
- type: fix
- area: platform/ocean-os/ops browser-pool, install-browser-pool.sh; deploy plist
- validation: browser-pool unit tests (193), phone-pool (97), `ops/test_install_browser_pool.py` (57), `bash -n`, `shellcheck`, `plutil -lint`

- Nothing started the `ocean-browsers` VM after a host reboot. launchd restarted
  the pool service every 10 seconds and it exited each time, until someone
  started the VM by hand.
- The service now runs the installer's own start command when Docker does not
  answer: at start-up, and after three failed sweeps while running. If Docker
  is still silent, it forces the VM to stop and starts it once more. That ends
  every box, so it happens at most once an hour, also across service restarts.
- The forced stop, here and in uninstall, is now Lima's own. `colima stop
  --force` runs commands in the guest first, which uninstall promised not to do.
  Uninstall then removes the VM's docker context itself.
- One failed sweep now withdraws the isolation proof, whoever brings the VM
  back. A box whose launch overlaps the loss is removed, not leased.
- The command is rendered by the installer, so `--mount none` and the caps match.
  It is not run when `COLIMA_HOME` is missing, while the installer holds its
  lock, or while an earlier start is still running. Install and uninstall wait
  for such a start to finish.
- The installer requires `colima` and `limactl` on the LaunchAgent PATH.

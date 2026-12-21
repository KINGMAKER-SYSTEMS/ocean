# Add macOS Colima installer for the browser pool

- worktree: ec/ocean-vm-pool-installer
- date: 2026-12-21
- time: 08:37 EST
- agent: ocean-vm installer lane (Claude Code/claude-opus-5-5)
- type: feature
- area: platform/ocean-os/ops/install-browser-pool.sh, ops/test_install_browser_pool.py, deploy/dev.risingtides.ocean-browser-pool.plist (#1994)
- validation: `bash -n ops/install-browser-pool.sh` (ok); `shellcheck ops/install-browser-pool.sh` (clean); `plutil -lint deploy/dev.risingtides.ocean-browser-pool.plist` (OK); `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_browser_pool.py` (23 tests, OK). Mutation checks: removing the /Volumes guard, the implicit 0.0.0.0 guard, `--activate=false`, `umask 077`, the token chmod, the uninstall VM stop, the VM shape check, `--root-disk`, the root disk in the space total, the existing-VM space credit or the `--mount none` support probe each fail the suite.

Adds the macOS installer for the browser pool. It converges a dedicated Colima VM `ocean-browsers` (12 CPU, 48 GiB, 40 GiB data disk + explicit 20 GiB root disk = up to 60 GiB on the host, no host mounts, operator docker context left active), refuses a Colima without `--mount none` or `--root-disk` support, checks the host has room for the full 60 GiB less what an existing VM already holds, refuses Colima or pool paths under /Volumes, builds `ocean-browser:latest` in that VM, and supervises a copy of `pool_service.py` under a LaunchAgent bound to the Tailscale IPv4 address (or an explicit `--bind`). The bearer token lives in an owner-only env file and reaches the service through the 0600 plist's environment, never argv or stdout. `--uninstall` unloads the agent and stops the VM; `--purge` deletes them. Not run for real: the Studio deploy needs the owning thread's OK, and the pool service CLI (#2047) is not on main yet.

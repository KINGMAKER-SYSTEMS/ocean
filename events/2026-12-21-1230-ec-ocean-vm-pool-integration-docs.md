# Browser pool README: lease API, gateway, isolation, hardening and smoke test

- worktree: ec/ocean-vm-pool-integration
- date: 2026-12-21
- time: 12:30 EST
- agent: Claude Code (claude-sonnet-5-5)
- type: docs
- area: platform/ocean-os/ops/README.md (Browser pool section)
- validation: every flag, default, port, error code and field name was checked against `pool_service.py`, `gateway.py` and `smoke_live.sh` on this branch. No docs check was run.

Extends the browser-pool section with `GET /sessions`, the lease document, view-only and control VNC links, the session gateway, the isolation check and its fail-closed codes, box hardening, seed profiles, always-headful, the disk floor and `smoke_live.sh`. Numbers that were never measured are marked as such.

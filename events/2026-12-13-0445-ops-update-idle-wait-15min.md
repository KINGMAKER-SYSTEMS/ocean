# The daemon updater waits 15 minutes for idle, not 30

- date: 2026-12-13
- time: 04:45 UTC
- worktree: ops/update-idle-wait-15min
- agent: Claude (claude-opus-5-5)
- type: ops
- area: platform/ocean-os/ops (update-ocean-daemon.sh)

Ocean updates were emptying the factory's biggest machines: on 12-12 the mini sat
drained for 1.75 h to 3 h at a time while updaters waited for its daemon to go idle.
AgentsWorld now drains a host for 15 minutes at most (KINGMAKER-SYSTEMS/agentsworld#1137),
and continues a turn cut by a restart in its own session (#1142). The updater's default
`OCEAN_UPDATE_IDLE_MAX_WAIT` drops from 1800 to 900 seconds to match: a daemon that is
not idle within the drain is left running and the update waits for its next window,
instead of waiting out a drain that has already lifted. Behaviour is otherwise unchanged.

Validation: `python3 -m pytest platform/ocean-os/ops/test_update_ocean_daemon.py`.

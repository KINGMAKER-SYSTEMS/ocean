# Soak faults: daemon restart and network loss injectors

- worktree: factory/2219-soak-faults-daemon-restart-and-n-892aab
- date: 2026-12-21
- time: 17:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-daemon/tests/soak (#2219, part of #2199)
- validation: `cargo test -p ocean-daemon --test soak_faults -- restart network` (6 pass), full `soak_faults` file (12 pass, default 120s schedule included) and `event_resume_proxy_e2e`; `cargo fmt -p ocean-daemon --check`.

Adds `RestartFault` (SIGKILL the daemon child by PID mid-turn, respawn on the same state dir and port, reconnect with `Last-Event-ID`, fall back to a full replay on the reset-required gap) and `NetworkLossFault` (loopback TCP proxy between daemon and model stub, cut mid-turn or while idle). Restart Resumed is the one `ocean.turn_continued` continuation streaming the reply once; Escalated is the interrupted turn visible on the session with `daemon_restarted`. No daemon code changed: no silent stall was found.

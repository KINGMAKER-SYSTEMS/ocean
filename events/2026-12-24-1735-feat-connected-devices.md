# The contract and the guide say what guards the door for connected devices

- worktree: feat/connected-devices
- date: 2026-12-24
- time: 17:35 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: review
- area: ocean-os docs and ocean-daemon connected devices
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon -- devices:: router_contract` (58 passed); clippy on `ocean-daemon` (three warnings, all in files that are the same on main); `cargo xtask docs-check`; the new test fails when turning access off leaves the way to an occupied port.

The room contract said that the daemon's three global layers guard every room route, and the operator guide called the daemon local-only without naming the port for connected devices. Both now say that this port has checks of its own in `devices/door.rs`. The review also found that an Ocean whose door could not open, because another Ocean has the port, takes the other one's way in Tailscale away when access is turned off in it. That stays: the program on the port can as well be one that must not be reachable from the network, and after the owner has said no, nothing may lead there. A test holds this, and the guide says to turn access on again in the Ocean that is in use.

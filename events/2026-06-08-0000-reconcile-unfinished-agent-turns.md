# Issue #829 — startup turn reconciliation

- worktree: `factory/829-reconcile-unfinished-agent-turns-1f9679` (`ocean-codex`)
- date: 2026-06-08
- time: local run time unavailable
- agent: ocean-codex
- type: code
- area: `platform/ocean-os/crates/ocean-daemon`
- validation: `cargo test --locked -p ocean-daemon --test startup_bind` (pending)

After the daemon acquires the primary listener, it reconciles unfinished agent turns before intake. An occupied listener still exits before runtime initialization, so another process cannot perform the startup reconciliation while the owning daemon is live. Room and Observatory startup sweeps remain owned by their existing stores/adapters.

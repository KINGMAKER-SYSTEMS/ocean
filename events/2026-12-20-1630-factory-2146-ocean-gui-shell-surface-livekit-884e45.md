# Unit-test SurfaceLiveKitState::mark_failed

- worktree: factory/2146-ocean-gui-shell-surface-livekit-884e45
- date: 2026-12-20
- time: 16:30 EST
- agent: ocean-claude
- type: test
- area: apps/ocean-surface ocean-gui shell/surface_livekit.rs (#2146)
- validation: `rustfmt --check` and `cargo test --locked -p ocean-gui shell::surface_livekit::tests` (see summary).

Two tests call `mark_failed` directly from TokenReady and Joined states with credentials and a roster entry: join_state Failed, credentials None, roster empty, last_error "boom", status_label "failed boom"; `mark_joining` then clears last_error.

# Unit-test VelocityDecayTrust half_life_secs and trust() without git

- worktree: factory/2251-ocean-context-unit-test-velocity-c49fc2
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-context tests (#2251)
- validation: `cargo test --locked -p ocean-context --test velocity_decay_trust` (7 passed).

Adds tests/velocity_decay_trust.rs: zero, negative and 5.27 velocity half-lives; trust at one half-life, with velocity, future written_at, and handoff written_at fallback. No src changes.

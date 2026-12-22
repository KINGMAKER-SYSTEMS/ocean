# Test streaming timeout environment overrides

- worktree: factory/2150-ocean-protocol-http-rs-unit-test-db0893
- date: 2026-12-20
- time: 04:22 EST
- agent: ocean-ec
- type: test
- area: ocean-protocol (#2150)
- validation: `cargo test --locked -p ocean-protocol --test streaming_timeouts_env` (1 passed); targeted `rustfmt --check` and `cargo clippy` passed.

The isolated integration test calls `StreamingTimeouts::from_env` directly and checks unset defaults, valid overrides, invalid-value fallback, and whitespace trimming. It removes both variables before exiting.

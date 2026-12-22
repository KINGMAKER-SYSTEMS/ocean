# Unit-test LiveKitTokenConfig::from_env

- worktree: factory/2243-ocean-call-token-rs-unit-test-li-e92caa
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-call tests (#2243)
- validation: `cargo test --locked -p ocean-call --test livekit_token_config_env`

Adds tests/livekit_token_config_env.rs covering missing-var naming, validate() rejection of a non-http(s)/wss URL, and the Ok path.

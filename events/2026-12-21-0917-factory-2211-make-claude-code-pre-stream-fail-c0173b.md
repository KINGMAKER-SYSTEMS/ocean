# Make claude_code_pre_stream_failover test hermetic

- worktree: factory/2211-make-claude-code-pre-stream-fail-c0173b
- time: 09:17
- agent: ocean-api
- type: test fix
- area: platform/ocean-os/crates/ocean-agent
- change: turn-1 provider_env for claude_code_pre_stream_failover_creates_session_with_route_pin now includes CLAUDE_CODE_ACCESS_TOKEN=cc-bearer, matching turn 2. No assertion changed.
- validation: `cargo test --locked -p ocean-agent claude_code_pre_stream_failover` passes (1 passed); `cargo fmt -p ocean-agent -- --check` clean.

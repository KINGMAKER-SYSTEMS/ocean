# Unit-test transient_sse_status and is_anthropic_family in ocean-protocol anthropic.rs (#1423)

- worktree: factory/1423-ocean-protocol-providers-anthrop-1447d4
- date: 2026-12-17
- time: 13:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test --locked -p ocean-protocol anthropic`

Added table test for `transient_sse_status` (four retryable kinds plus
`invalid_request_error`, `authentication_error`, empty -> `None`) and a test for
`is_anthropic_family` (true by api or by provider, false when neither). No
production lines changed.

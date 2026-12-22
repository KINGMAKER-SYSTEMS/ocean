# Test McpClient::call_raw_tool directly

- worktree: factory/2151-ocean-mcp-client-rs-unit-test-mc-bde805
- date: 2026-12-20
- time: 04:29 EST
- agent: ocean-ec
- type: test
- area: ocean-mcp (#2151)
- validation: `cargo test --locked -p ocean-mcp client::tests` passed (22 tests); `rustfmt --check --edition 2021 crates/ocean-mcp/src/client.rs` passed.

The loopback fixture captures requests so the tests can check the tools/call method, tool name, and arguments. Direct calls preserve results with missing or empty content and reject an expired deadline promptly.

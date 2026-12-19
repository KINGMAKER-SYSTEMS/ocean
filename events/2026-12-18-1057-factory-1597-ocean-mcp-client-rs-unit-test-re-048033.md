# ocean-mcp client.rs: unit-test response_id and image_block (#1597)

- worktree: factory/1597-ocean-mcp-client-rs-unit-test-re-048033
- date: 2026-12-18
- time: 10:57 UTC
- agent: glm-rt (claude sonnet) on rt-server-1 (factory run ocean-1597-048033, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-mcp
- validation: `cargo test -p ocean-mcp --lib client` from platform/ocean-os
  (20 passed, 0 failed, including the 5 new tests); `cargo fmt -p ocean-mcp -- --check`
  and `cargo clippy -p ocean-mcp --tests` clean.

Continues the pure-helper coverage sweep. Test-only; no production code changes.
The `#[cfg(test)]` module in `src/client.rs` gains direct tests for `response_id`
(numeric id 7, string "7", negative number, non-numeric string, null and missing
id, built by deserializing `Incoming` from raw JSON-RPC text) and `image_block`
(data+mimeType, data only with the image/png default, missing data → None);
previously both helpers were only exercised through `map_content` and the
transport fixtures.

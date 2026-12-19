# Unit-test room_path and page_query in the ocean-mcp bridge bin (#1619)

- worktree: factory/1619-ocean-mcp-bin-ocean-mcp-unit-tes-1ac265
- date: 2026-12-18
- time: 13:14 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1619-1ac265, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-mcp
- validation: `cargo test --locked -p ocean-mcp --bin ocean-mcp -- room_path page_query` (2 passed, 0 failed), `rustfmt --check --edition 2021` on the modified test file (passed), `cargo clippy --locked -p ocean-mcp --tests -- -D warnings` (passed).

Added two plain unit tests to `src/bin/ocean_mcp/tests.rs` (test-only, no production code edits):
- `room_path_validates_room_ids_and_percent_encodes_one_segment`: builds `/v1/rooms/persistent/abc/snapshot`, percent-encodes `/` and space into one segment (`a%20b%2Fc`), accepts a 256-byte room id, and rejects `""`, `" abc"`, `"abc "`, `"."`, `".."`, `"a\nb"` and 257 bytes.
- `page_query_bounds_limit_and_appends_cursor`: default limit 20, rejects 0 and maximum+1, accepts limit == maximum, and appends `("cursor", value)` after `("limit", ...)`.

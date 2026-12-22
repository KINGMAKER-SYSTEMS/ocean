# ocean-acp convert.rs: direct unit tests for render_table and acp_tool_id_from_uuid

- worktree: factory/2474-ocean-acp-convert-rs-unit-test-r-7d9b14
- date: 2026-12-22
- time: 09:17 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-acp src/convert.rs (#2474)
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-acp convert::tests` (27 passed)

Test-only change in the existing `convert::tests` module. Adds direct calls to `render_table` for missing/non-array columns and rows (None), label → key → bare-string header fallback, object rows keyed by column key (missing key → empty cell), array rows, scalar rows, and pipe escaping in headers and cells. Adds a check that `acp_tool_id_from_uuid` yields the uuid's hyphenated string. No production code changes.

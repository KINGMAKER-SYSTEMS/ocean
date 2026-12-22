# Unit-test CompleteLines::split_complete() directly

- worktree: factory/2449-ocean-mcp-transport-rs-unit-test-a42c01
- date: 2026-12-22
- time: 17:00 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-mcp src/transport.rs (#2449)
- validation: `cargo test -p ocean-mcp split_complete --lib` (4 passed)

Added four tests in the existing `transport.rs` tests module that build `CompleteLines::<()>::new(())` and call `split_complete` directly: an unfinished line held until its `\n`, a CRLF split across chunks counted once, a lone CR at a chunk boundary ending a line, and several lines in one chunk with the tail kept. No production code changed.

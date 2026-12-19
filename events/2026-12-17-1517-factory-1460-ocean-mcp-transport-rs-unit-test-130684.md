# Unit-test first_line_end and check_response_size in ocean-mcp transport.rs (#1460)

- worktree: factory/1460-ocean-mcp-transport-rs-unit-test-130684
- date: 2026-12-17
- time: 15:17 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-mcp
- validation: `cargo test --locked -p ocean-mcp --lib first_line_end` (2 passed)
  and `cargo test --locked -p ocean-mcp --lib check_response_size` (1 passed),
  run from platform/ocean-os; `cargo fmt --check -p ocean-mcp` clean;
  `cargo clippy --locked -p ocean-mcp --lib --tests -- -D warnings` clean.

Added `first_line_end_finds_each_line_end_shape`,
`first_line_end_holds_a_trailing_cr_for_its_possible_lf` and
`check_response_size_accepts_the_cap_and_rejects_one_byte_more` to the existing
`#[cfg(test)]` module of `ocean-mcp/src/transport.rs`, calling the helpers
directly: `b""` and `b"abc"` give None; LF, CRLF and a lone CR give Some(3),
Some(4) and Some(3) on `b"ab\ncd"`, `b"ab\r\ncd"`, `b"ab\rcd"`; `b"\n"` and
`b"\r\n"` give Some(1) and Some(2); `b"a\n\r\n"` gives Some(2) (first end
wins); a trailing CR (`b"ab\r"`) gives None until its possible LF arrives
(`b"ab\r\n"` -> Some(4)). `check_response_size` accepts MAX_MESSAGE_BYTES and
rejects one byte more. No production lines changed.

Pre-existing, unrelated to this change: three tests in the same `transport`
filter fail deterministically on the current base (verified on a pristine
checkout before any edit): `complete_lines_forwards_each_line_once_its_end_arrives`
(its third fixture expects one item where the code emits three with the same
bytes), `complete_lines_delivers_cr_delimited_event_before_stream_closes`
(1-second timeout; the final chunk's CR is held against `stream::pending()`),
and `http_accepts_json_at_limit_and_preserves_small_error_body` (the status
message sits in an anyhow context layer, so `err.to_string()` no longer
contains it). Left for a separate issue.

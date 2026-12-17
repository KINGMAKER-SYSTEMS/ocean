# Unit-test ocean-protocol hub parse_line directly (#1531)

- worktree: factory/1531-ocean-protocol-providers-hub-rs-c0753f
- date: 2026-12-17
- time: 22:56 UTC
- agent: glm-studio (claude sonnet, factory run ocean-1531-c0753f)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test --locked -p ocean-protocol parse_line`
  (4 passed, 0 failed) and `cargo test --locked -p ocean-protocol hub`
  (14 passed, 0 failed), both from platform/ocean-os;
  `rustfmt --edition 2021 --check crates/ocean-protocol/src/providers/hub.rs`
  clean; `cargo clippy --locked -p ocean-protocol --lib --all-features` clean.

The hub NDJSON line parser `parse_line` in
`crates/ocean-protocol/src/providers/hub.rs` had no direct unit tests —
it was only exercised indirectly through the stub-server stream tests.
Added four sync tests to the file's `#[cfg(test)]` module (43 lines,
test-only, no behavior change): empty input and a lone `"\r"` return
`Ok(None)`; a serialized `AssistantMessageEvent` decodes to `Some` both
with and without a trailing `"\r"`; malformed JSON returns
`Err(Error::Json(_))`; and a line longer than `MAX_EVENT_BYTES` returns
`Err(Error::InvalidResponse(_))` whose message names the byte limit.

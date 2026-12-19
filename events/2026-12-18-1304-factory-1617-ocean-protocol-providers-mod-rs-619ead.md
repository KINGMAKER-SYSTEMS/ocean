# Unit-test unterminated_stream_error in ocean-protocol providers/mod.rs (#1617)

- worktree: factory/1617-ocean-protocol-providers-mod-rs-619ead
- date: 2026-12-18
- time: 13:04 UTC
- agent: glm-studio (claude sonnet) on studio (factory run ocean-1617-619ead, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-protocol/src/providers/mod.rs
- validation: `cargo test -p ocean-protocol unterminated_stream_error` (lib target: 2 passed, 0 failed) and `cargo fmt -p ocean-protocol -- --check crates/ocean-protocol/src/providers/mod.rs` (passed).

Added a `#[cfg(test)] mod tests` to `providers/mod.rs` (test-only, no production code edits) calling `unterminated_stream_error` directly, pinning the clean-EOF-without-terminal-frame contract to `Error::StreamDropped`:

- `unterminated_stream_error_names_provider_and_missing_terminal_frame`: `("Gemini", "finishReason")` yields `Error::StreamDropped(message)` with `message == "Gemini stream ended without its terminal frame (finishReason)"`.
- `unterminated_stream_error_interpolates_provider_and_terminal_frame`: `("Ocean Hub", "Done/Error")` pins that both the provider name and the missing terminal frame are interpolated into the message.

Both test names carry the `unterminated_stream_error` substring so `cargo test -p ocean-protocol unterminated_stream_error` selects them. `retry.rs` coverage stays out of scope (owned by #1590).
time: 2026-12-13 20:34 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
worktree: factory/967-unit-test-ocean-dap-output-trunc-82d118
type: test
area: Ocean DAP output truncation

Added unit tests for `Output::push`, `Output::text`, and `DebugOutput` in
`platform/ocean-os/crates/ocean-dap/src/lib.rs` (#967): small accumulation
without truncation, exact `OUTPUT_LIMIT` (16 KiB) boundary across chunks plus
empty push, one-byte overflow setting `truncated` without exceeding the cap,
single oversized push retaining the first `OUTPUT_LIMIT` bytes, split
multi-byte UTF-8 characters decoding lossily without panicking, and independent
`stdout`/`stderr` caps in `DebugOutput`.

Validation: `cargo test --locked -p ocean-dap` (7 passed, 0 failed),
`cargo fmt -p ocean-dap -- --check`, and
`cargo clippy --locked -p ocean-dap --all-targets -- -D warnings` passed.

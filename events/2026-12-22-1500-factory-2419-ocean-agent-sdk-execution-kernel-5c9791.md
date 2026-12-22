# Unit-test decode_callback_outcome directly

- worktree: factory/2419-ocean-agent-sdk-execution-kernel-5c9791
- date: 2026-12-22
- time: 15:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-agent-sdk execution_kernel (#2419)
- validation: `cargo test --locked -p ocean-agent-sdk execution_kernel`; rustfmt.

Added tests in `execution_kernel.rs` that call `decode_callback_outcome` directly: ok/denied/tool_error/output_limit variants, the "callback status must be a string" guard (missing, number, null), unknown fields and unknown status.

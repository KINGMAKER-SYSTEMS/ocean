# Unit-test tool_args.rs private helpers directly

- worktree: factory/2471-ocean-protocol-tool-args-rs-unit-5d6ca0
- date: 2026-12-22
- time: 20:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-protocol src/tool_args.rs (#2471)
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-protocol tool_args::tests`; `cargo fmt -p ocean-protocol --check`

Added direct tests for `strip_trailing_commas`, `category` and `object_or_marker` in the existing `mod tests`. No production code changed.

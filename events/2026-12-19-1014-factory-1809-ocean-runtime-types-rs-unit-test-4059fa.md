# types.rs ToolExecutionResult and tool_def unit tests (#1809)

worktree: factory/1809-ocean-runtime-types-rs-unit-test-4059fa
date: 2026-12-19
time: 10:14 UTC
agent: glm-rt (claude sonnet)
type: test
area: Ocean OS / ocean-runtime

Added test-only coverage to `crates/ocean-runtime/src/types.rs` for issue
#1809. `plain_result_carries_no_projection_and_keeps_the_raw_result`
pins that `ToolExecutionResult::plain(r)` attaches no provider
projection: `has_provider_projection()` is false, `provider_content()`
and `recovery_artifact_id()` are `None`, `result()` borrows the exact
raw `AgentToolResult`, and `into_result()` returns it unchanged.
`tool_def_copies_name_description_and_parameters_exactly` drives
`tool_def` through a minimal `EchoTool` fixture (name "echo", one
description, one JSON-Schema parameter value) and asserts the produced
`Tool` matches all three verbatim. No projection is constructed, since
that would need an artifact lease; no production code changed.

Validation: rustfmt clean on ocean-runtime; `cargo test --locked -p
ocean-runtime --lib types::tests` — 10 passed, 0 failed, including both
new tests; package-scoped `cargo clippy --locked -p ocean-runtime
--tests` reports no diagnostics in `types.rs` (remaining warnings are
pre-existing in other files).

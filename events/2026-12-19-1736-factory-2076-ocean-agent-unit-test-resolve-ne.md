time:  [17:36] [19-12-26]
agent: [codex]
worktree: [factory/2076-ocean-agent-unit-test-resolve-ne-290ac7]
type:  [test]
area:  [platform/ocean-os/crates/ocean-agent]

Added direct integration coverage for `resolve_new_session_client_type`,
including unchanged present values, preservation of surrounding whitespace,
and the exported headless fallback for absent, empty, and whitespace-only
inputs.

Validation: `cargo test -p ocean-agent --test new_session_client_type` passed
(5 tests).

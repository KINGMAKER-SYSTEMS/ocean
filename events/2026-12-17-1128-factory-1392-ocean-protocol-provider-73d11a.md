# Unit-test is_out_of_credit, turn_failure and native_cli_permission_args (#1392)

- worktree: factory/1392-ocean-protocol-providers-native-acbb9a
- date: 2026-12-17
- time: 11:28 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test -p ocean-protocol providers::native_cli` — 28 passed, 0 failed (25 before)

Added three tests to `providers/native_cli.rs`'s test module covering the
spent-balance and permission-arg helpers it previously never exercised
directly: `is_out_of_credit` (true for "Usage Balance Exhausted" and
"HTTP status 402" including embedded lowercase text; false for
"HTTP status 401", empty input and a near-miss balance phrase),
`turn_failure` (returns the fixed `OUT_OF_CREDIT` text for 402 CLI text
and the passed generic text otherwise, never echoing the CLI message's
unique content) and `native_cli_permission_args` (grok includes
`sandbox` and the kernel-sandbox scope while echoing provider and cwd;
cursor omits `sandbox` and carries the plain scope). No production lines
changed.

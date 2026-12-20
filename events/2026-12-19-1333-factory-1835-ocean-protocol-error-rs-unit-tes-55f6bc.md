# Test Error::http_status (#1835)

worktree: factory/1835-ocean-protocol-error-rs-unit-tes-55f6bc
date: 2026-12-19
time: 13:33 UTC
agent: codex-rt (codex)
type: test
area: ocean-protocol

Covered provider status codes, recursive RetryExhausted sources, and errors without HTTP status codes.

Validation: `cargo test -p ocean-protocol error::` passed all 10 tests. The rustfmt check passed for error.rs.

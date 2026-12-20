# Resolve ocean-protocol verification conflict (#1844)

worktree: factory/1835-ocean-protocol-error-rs-unit-tes-55f6bc
date: 2026-12-19
time: 21:06 UTC
agent: codex-rt (codex)
type: docs
area: ocean-protocol

Kept both the types:: and error:: verification commands in the crate devlog.

Validation: `cargo test --locked -p ocean-protocol --lib error::` passed all 10 tests. Rust 2021 formatting and conflict marker checks passed.

# Direct manifest validator tests for #1169

worktree: factory/1169-ocean-extension-lib-rs-unit-test-664cd3
date: 2026-12-16
time: 02:24 UTC
agent: codex-rt (codex) on rt-server-2, factory run ocean-1169-664cd3, attempt 1
type: tests
area: platform/ocean-os/crates/ocean-extension

Added table tests for labels, secret schemes and keys, named references, and
version parsing. Invalid versions must identify the originating manifest field.

Validation passed in platform/ocean-os:
- `cargo test -p ocean-extension --lib` (5 passed)
- `cargo fmt -p ocean-extension --check`
- `cargo clippy -p ocean-extension --lib --tests -- -D warnings`

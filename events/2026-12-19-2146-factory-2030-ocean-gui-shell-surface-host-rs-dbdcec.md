# Unit-test HostBounds::visible thresholds (#2030)

worktree: factory/2030-ocean-gui-shell-surface-host-rs-dbdcec
date: 2026-12-19
time: 2146 UTC
agent: qwen4 (codex qwen4-35b-a3b)
type: test
area: apps/ocean-surface/crates/ocean-gui

Added direct coverage for HostBounds::visible in the existing surface_host test module: a 1.0x1.0 rect is visible; zero-width, zero-height, sub-pixel (0.99x50.0) and negative sizes are not; a large rect at a negative x/y origin stays visible because position does not affect visibility. Test-only change; no production code touched.

Validation: `cargo test --locked -p ocean-gui surface_host::` passed 8 tests (2 new). `cargo fmt -p ocean-gui -- --check` clean. Package-scoped clippy on the changed crate reports the new tests clean; it stops on one pre-existing reversed_empty_ranges error in shell/editor_buffer.rs:737, a file this change does not touch.

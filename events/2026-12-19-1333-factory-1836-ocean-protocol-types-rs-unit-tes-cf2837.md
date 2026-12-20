# Protocol retry and hub route tests (#1836)

- worktree: factory/1836-ocean-protocol-types-rs-unit-tes-cf2837
- date: 2026-12-19
- time: 13:33 UTC
- agent: codex-rt (codex)
- type: test
- area: platform/ocean-os/crates/ocean-protocol

Added tests for global retry configuration identity, per-request overrides, and the exact Kimi K3 hub route. Each route field has an independent negative case.

Validation passed for all five tests selected by `cargo test -p ocean-protocol types::`, targeted Clippy and rustfmt.

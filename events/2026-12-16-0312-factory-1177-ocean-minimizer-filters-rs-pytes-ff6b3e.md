# Recognize pytest selection counts and long runs (#1177)

- worktree: factory/1177-ocean-minimizer-filters-rs-pytes-ff6b3e
- date: 2026-12-16
- time: 03:12 UTC
- agent: codex-rt (codex) on rt-server-2
- type: fix
- area: platform/ocean-os/crates/ocean-minimizer
- changes: Accept deselected and rerun counts and optional (H:MM:SS) durations. Handle the optional Cargo ok. prefix and cover pytest, Git and Cargo classifiers.
- validation: cargo test -p ocean-minimizer passed 32 tests. Package Clippy and formatting checks passed.

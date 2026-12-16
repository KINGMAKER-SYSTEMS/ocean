worktree: factory/1147-ocean-minimizer-add-a-pytest-col-2a52f8
date: 2026-12-15
time: 19:15 EST
agent: codex-rt (codex) on maj
type: test
area: platform/ocean-os/crates/ocean-minimizer

Added a pytest collection-error golden for #1147. With exit code 2, the
existing filter preserves the collection banner, ImportError traceback,
ERROR line, interruption notice, and normalized summary.

Validation: `cargo test -p ocean-minimizer --test goldens` passed all 19 tests.
Targeted rustfmt and Clippy checks passed.

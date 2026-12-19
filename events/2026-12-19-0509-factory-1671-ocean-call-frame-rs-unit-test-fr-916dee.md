date: 2026-12-19
time: 05:09 UTC
agent: codex-rt (codex)
worktree: factory/1671-ocean-call-frame-rs-unit-test-fr-916dee
type: test
area: platform/ocean-os/crates/ocean-call/src/frame.rs
validation: `cargo test -p ocean-call --lib frame` passed all 15 matching tests. File-level rustfmt check passed.

Added direct coverage for the unlocked window size, 16 kHz mono and 48 kHz stereo, the minimum window duration, and the sample rate lock after a mismatched frame (#1671).

# Unit-test normalize and match_wake in ocean-call wake.rs (#1492)

- worktree: factory/1492-ocean-call-wake-rs-unit-test-nor-6c826c
- date: 2026-12-17
- time: 16:50 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-call
- validation: `cargo test --locked -p ocean-call match_wake` (1 passed) and
  `cargo test --locked -p ocean-call normalize` (wake test 1 passed), run from
  platform/ocean-os; `cargo fmt --check -p ocean-call` clean; `cargo clippy
  --locked -p ocean-call --tests` exits 0.

Added `normalize_lowercases_and_collapses_non_alphanumerics` and
`match_wake_anchors_word_boundary_and_extracts_command` to the existing
`#[cfg(test)]` module of `ocean-call/src/wake.rs`, calling `normalize` and
`match_wake` directly. Pins word-boundary and punctuation behaviour:
"Hey, Ocean!" and "ocean" arm, "okay ocean, what's next?" and
"ok ocean open the door" yield Command("what s next") / Command("open the
door"), "oceanic views", "say hey ocean" and "" yield None, and normalize
collapses "  Hey,  OCEAN!! " to "hey ocean" and "..." to "". No production
lines changed.

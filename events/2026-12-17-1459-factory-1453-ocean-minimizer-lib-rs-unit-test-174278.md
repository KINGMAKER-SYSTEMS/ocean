# Unit-test logical_lines and cap_lines in ocean-minimizer lib.rs (#1453)

- worktree: factory/1453-ocean-minimizer-lib-rs-unit-test-174278
- date: 2026-12-17
- time: 14:59 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-minimizer
- validation: `cargo test --locked -p ocean-minimizer cap_lines` and
  `cargo test --locked -p ocean-minimizer logical_lines` (2 passed each, all
  new), run from platform/ocean-os; `cargo fmt --check -p ocean-minimizer`
  clean; `cargo clippy --locked -p ocean-minimizer --tests` clean.

Added four unit tests to the existing `#[cfg(test)]` module of
`ocean-minimizer/src/lib.rs`, calling the private helpers directly:
`logical_lines` over "", "a", "a\n", "a\nb", "a\n\n" (0/1/1/2/2);
`cap_lines` returns text at or below cap byte-identical (empty, with and
without trailing newline, exactly at cap); 100 numbered lines with cap 10
assert the exact split lines 1-6 + "[…91 lines elided…]" + lines 98-100
(head = cap*3/5 = 6, tail = cap-head-1 = 3, omitted = 91, per the corrected
worked example); cap 0 and cap 1 do not panic and both report all three
lines elided. No production lines changed.

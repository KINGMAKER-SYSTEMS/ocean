# ocean-walker: unit-test mtime_millis edge cases

- worktree: factory/1514-ocean-walker-lib-rs-unit-test-mt-ca1d92 (off main 7256bcd7)
- date/time: 2026-12-17 19:48 UTC
- agent: glm-rt (claude sonnet, factory run ocean-1514-ca1d92, attempt 2)
- type: test
- area: platform/ocean-os/crates/ocean-walker/src/lib.rs

- `mtime_millis` had no direct test: negative seconds (`None`), negative nanos
  (clamped to 0), and sub-millisecond nanos (fractional milliseconds) were only
  covered indirectly through walk ordering.
- Added `mtime_millis_converts_seconds_and_clamps_negative_nanos` to the existing
  `#[cfg(test)] mod tests` in `ocean-walker/src/lib.rs` (reaches the private fn via
  the module's `use super::*`), pinning (0,0)->Some(0.0), (1,500_000)->Some(1000.5),
  (2,-5)->Some(2000.0), (-1,0)->None. Test-only; no production edits.
- Validation (maj, darwin, cargo): `cargo test --locked -p ocean-walker mtime_millis`
  → 1 passed. `cargo clippy --locked -p ocean-walker --all-targets -- -D warnings`
  → finished, no findings.

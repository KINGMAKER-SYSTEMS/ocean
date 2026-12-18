# Unit-test pair_symbols in ocean-context extract.rs (#1449)

- worktree: factory/1449-ocean-context-extract-rs-unit-te-c5122e
- date: 2026-12-17
- time: 14:50 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-context
- validation: `cargo test --locked -p ocean-context pair_symbols`

Added a `#[cfg(test)] mod tests` to extract.rs that calls the private
pair_symbols directly with hand-built Anchor values (symbol None) and
hand-matched spans. Six cases: a backticked symbol right after one anchor
attaches to it; "`a` src/nav.rs ... src/input.rs `b`" pairs each symbol with
its nearest anchor; when two symbols compete for one anchor the closer wins
and the farther never overwrites it (checked in both scan orders); an
anchor with no symbols on the line keeps symbol None; a seventh symbol
sitting beside its own anchor is dropped by the 6-symbol cap, leaving that
anchor symbol-less; `foo()` captures "foo" and `a::b` its path form while
an un-backticked word closer to the anchor is ignored. No production lines
changed; rustfmt clean on the package.

# Unit-test scope_matches in ocean-context treesitter.rs (#1442)

- worktree: factory/1442-ocean-context-treesitter-rs-unit-97c0a8
- date: 2026-12-17
- time: 14:18 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-context
- validation: `cargo test --locked -p ocean-context --lib scope_matches` (5 passed), run
  from platform/ocean-os; `cargo fmt --check -p ocean-context` clean;
  `cargo clippy --locked -p ocean-context --lib -- -D warnings` clean.

Added five unit tests (plus a `lv` scope-level helper) to the `#[cfg(test)]` module of
`ocean-context/src/treesitter.rs`, calling `scope_matches` directly: an empty `qual`
matches an empty and a nested scope; `["Foo"]` matches `[["m"],["Foo"]]` but not
`[["Foo"],["m"]]` (innermost-suffix anchor, not prefix); a qual longer than the scope is
rejected; an impl level carrying two names (`["Impl","Trait"]`) matches either name and no
unrelated one; and a two-part qual `["m","Foo"]` matches only when both levels match in
order — including the reversed-order, outer-level-mismatch, and deeper-scope cases. No
production lines changed.

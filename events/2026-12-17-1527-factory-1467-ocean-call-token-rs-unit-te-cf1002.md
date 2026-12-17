# Unit-test first_non_empty in ocean-call token.rs (#1467)

- worktree: factory/1467-ocean-call-token-rs-unit-test-fi-cf1002
- date: 2026-12-17
- time: 15:27 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-call
- validation: `cargo test --locked -p ocean-call first_non_empty`
  (1 passed), run from platform/ocean-os; `rustfmt --check` on the changed
  file clean; `cargo clippy --locked -p ocean-call --tests` clean.

Added `first_non_empty_picks_first_trimmed_candidate_else_fallback` to the
existing `#[cfg(test)]` module of `ocean-call/src/token.rs`, calling
`first_non_empty` directly: the first non-blank candidate wins (`["alice",
"bob"]` -> `"alice"`); blank candidates are skipped and the winner is
returned trimmed (`["", "  ", " bob "]` -> `"bob"`); all-blank input and an
empty slice both fall back to the `"web-surface"` default. No production
lines changed.

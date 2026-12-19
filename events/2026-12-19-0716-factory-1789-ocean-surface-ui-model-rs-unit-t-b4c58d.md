# Unit-test Turn::user, Turn::assistant and Turn::system in ocean-surface-ui model.rs (#1789)

- worktree: factory/1789-ocean-surface-ui-model-rs-unit-t-b4c58d
- date: 2026-12-19
- time: 07:16 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1789-b4c58d, attempt 1)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-ui
- validation: `cargo test --locked -p ocean-surface-ui model::tests` run from apps/ocean-surface
  (4 passed, 0 failed); `cargo fmt --check -p ocean-surface-ui` clean;
  `cargo clippy --locked -p ocean-surface-ui --bin ocean-surface-ui -- -D warnings` clean.

Added a `#[cfg(test)] mod tests` to `crates/ocean-surface-ui/src/model.rs` (57 test-only lines,
no production code changed) with four tests calling the constructors directly:
`Turn::user("hi")` is role `User`, `turn_id` None, exactly one `Block::Text("hi")`;
`Turn::assistant("turn-7")` is role `Assistant`, `turn_id` Some("turn-7"), no blocks;
`Turn::system("note")` is role `Assistant`, `turn_id` None, exactly one `Block::Text("note")`;
`ComponentPlacement::default()` is `Inline` and round-trips the lowercase wire form
(serializes to `"inline"`, deserializes `"pinned"` to `ComponentPlacement::Pinned`).

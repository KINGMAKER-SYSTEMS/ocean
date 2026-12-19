# Unit-test fnv1a64 vectors/format and probe_symbol in ocean-context treesitter.rs (#1624)

- worktree: factory/1624-ocean-context-treesitter-rs-unit-644566
- date: 2026-12-18
- time: 13:08 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-context
- validation: `cargo test --locked -p ocean-context --lib treesitter` (36 passed)
  from platform/ocean-os; `cargo fmt --check -p ocean-context` clean.

Added three unit tests to the `#[cfg(test)]` module of `ocean-context/src/treesitter.rs`
(the FNV-1a 64 reference-vector test already existed on main): `fnv1a64` output is always
exactly 16 lowercase hex characters, including the empty input and a scope-shaped symbol;
`probe_symbol(Lang::Rust, ..)` finds an existing `fn` and `struct` as `Found` and reports a
missing symbol as `Absent`; and the `Found` hash is unchanged when only the function body
changes but changes when the signature changes. No production lines changed.

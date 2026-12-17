# ocean-context treesitter.rs: unit-test language_of and base_type_name (#1348)

- worktree: factory/1348-ocean-context-treesitter-rs-unit-74551c
- date: 2026-12-17
- time: 0214 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1348-74551c, attempt 1)
- type: tests
- area: platform/ocean-os/crates/ocean-context/src/treesitter.rs

Added two unit tests to the existing `tests` module pinning helpers that were only
exercised indirectly. `language_of_maps_checkable_extensions_to_grammars` pins the
extension-to-grammar mapping (a.rs/Cargo.toml/x.ts/x.mts/x.cts give Rust/Toml/
TypeScript, x.tsx gives Tsx; x.js, x.jsx, "Makefile" and "" are uncheckable None)
and `base_type_name_reduces_to_the_bare_identifier` pins reduction of generic and
path-qualified type text to the bare identifier. Test-only change: no non-test line
changed (single diff hunk inside `mod tests`).

Validation: `cd platform/ocean-os && cargo test -p ocean-context treesitter::` — 28
passed, 0 failed; `cargo fmt -p ocean-context -- --check` clean.

# ocean-ast lang.rs unit tests for Lang::ts_language (#1674)

- worktree: factory/1674-ocean-ast-lang-rs-unit-test-lang-f9372c
- date: 2026-12-19
- time: 05:10 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1674-f9372c, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-ast
- validation: `cargo fmt -- --check crates/ocean-ast/src/lang.rs` passed; `cargo test --locked -p ocean-ast --lib lang` passed (5 passed, 0 failed), including the new test; `cargo clippy --locked -p ocean-ast --lib --tests -- -D warnings` exited 0 with no warnings.

Test-only change: added `ts_language_parses_valid_snippets_without_error` in the `#[cfg(test)]` module of `platform/ocean-os/crates/ocean-ast/src/lang.rs`, calling `Lang::ts_language` for all nine languages. For each, it installs the grammar into a fresh `tree_sitter::Parser` (asserting `set_language` succeeds) and parses a tiny valid snippet, asserting the root node has `has_error() == false`. Snippets are chosen so a wrong grammar mapping surfaces: TypeScript's `let x: number = 1;` type annotation is a syntax error under the JavaScript grammar, and Tsx's `const x = <div/>;` JSX is a syntax error under the non-JSX TypeScript grammar.
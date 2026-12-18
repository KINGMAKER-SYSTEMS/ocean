# ocean-ast lang.rs: unit-test Lang::parent_word

- worktree: factory/1515-ocean-ast-lang-rs-unit-test-lang-7a5ab4 (off main 57e4cf7f)
- date/time: 2026-12-17 19:39 UTC
- agent: glm-rt (Claude Sonnet, factory run ocean-1515-7a5ab4, attempt 2)
- type: test
- area: platform/ocean-os/crates/ocean-ast (lang.rs)

- `crates/ocean-ast/src/lang.rs` tests module: new `parent_word_maps_parent_kinds_to_placeholder_labels`
  pins the tree-sitter parent-kind to placeholder-label table in `Lang::parent_word` —
  `function_item`/`arrow_function`/`method_declaration` → `fn`, `function_definition` → `def`,
  `struct_type` → `struct`, `enum_specifier` → `enum`, `trait_item` → `trait`, `impl_item` → `impl`,
  `class_definition` → `class`, `interface_declaration` → `interface`, `type_spec` and
  `type_alias_declaration` → `type`, and unknown kind `block` → `None`. A typo in a kind string now
  fails the test instead of silently dropping placeholder labels.
- Validation (rt-server-1, Linux, cargo): `cargo test --locked -p ocean-ast parent_word` —
  1 passed, 0 failed. `cargo fmt -p ocean-ast -- --check` clean; `cargo clippy --locked -p ocean-ast
  --lib --tests` clean.

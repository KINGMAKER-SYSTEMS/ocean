# ocean-runtime bash.rs: unit-test is_disallowed_shell_char

- worktree: factory/1512-ocean-runtime-tools-bash-rs-unit-571339 (off main 57e4cf7f)
- date/time: 2026-12-17 19:52 UTC
- agent: glm-studio (claude sonnet, factory run ocean-1512-571339, attempt 2)
- type: test
- area: platform/ocean-os/crates/ocean-runtime (bash tool)

- `crates/ocean-runtime/src/tools/bash.rs` tests module: added
  `is_disallowed_shell_char_rejects_shell_syntax_and_allows_safe_chars`, the first direct unit test of
  the shell-metacharacter deny list behind `tokenize_simple_command` (bash.rs:114). It asserts every
  listed metacharacter (pipe, ampersand, semicolon, >, <, $, backtick, parens, newline, CR, *, ?, [ ],
  ~, braces, backslash, #) is rejected, control
  characters other than tab (`\u{0}`, `\u{7}`, `\u{1b}`) are rejected, and tab, space, letters, digits,
  `-`, `_`, `.`, `/`, `=`, `:` are allowed. Test-only change; no production code edits.
- Validation (studio, macOS): `cargo test --locked -p ocean-runtime is_disallowed_shell_char` — lib
  unittests 1 passed (the new test), 0 failed; `cargo fmt -p ocean-runtime -- --check` clean.

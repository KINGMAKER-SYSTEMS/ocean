# ocean-runtime: unit-test the resource URI token alphabet

- worktree: factory/1513-ocean-runtime-tools-resource-uri-304dbc (off main 7256bcd7)
- date/time: 2026-12-17 19:53 UTC
- agent: glm-rt (Claude Sonnet, factory run ocean-1513-304dbc, attempt 2)
- type: test
- area: platform/ocean-os/crates/ocean-runtime/src/tools (resource_uri.rs)

- `crates/ocean-runtime/src/tools/resource_uri.rs`: added
  `is_token_char_accepts_letters_digits_and_token_punctuation_only` to the existing
  `#[cfg(test)] mod tests`. It calls `is_token_char` directly, asserting every ASCII
  letter (`a`..=`z`, `A`..=`Z`), every digit (`0`..=`9`), `-`, `_` and `.` are accepted,
  and `/`, `:`, ` `, `%`, `?`, `#` and the non-ASCII letter `é` are rejected. Previously
  the allowlist was only covered indirectly through `validate_token`.
- Validation (rt-server-2, Linux, cargo): `cargo test --locked -p ocean-runtime
  is_token_char` — 1 passed, 0 failed (unittests target); `cargo fmt -p ocean-runtime
  --check` clean.

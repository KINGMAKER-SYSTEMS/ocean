# Unit-test parse_dsml_invokes in ocean-protocol openai.rs (#1461)

- worktree: factory/1461-ocean-protocol-openai-rs-unit-te-f91e6e
- date: 2026-12-17
- time: 15:12 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test --locked -p ocean-protocol parse_dsml_invokes`
  (7 passed), run from platform/ocean-os; `rustfmt --check` on the changed
  file clean; `cargo clippy --locked -p ocean-protocol --tests` clean.

Added seven tests to the existing `#[cfg(test)]` module of
`ocean-protocol/src/providers/openai.rs`, calling `parse_dsml_invokes`
directly through a `parse_invokes` helper fixed to one MARKS-table prefix
pair (`<|DSML|` / `</|DSML|`): two invokes keep their params and order;
`string="false"` holding `42` decodes to a JSON number and `{bad` falls
back to the trimmed string `"{bad"`; a plain string param keeps surrounding
whitespace verbatim; `invoke name=""` is skipped while later invokes still
parse; an unclosed invoke consumes the rest of the body and still yields its
call; a name with no closing quote (or a header with no `>`) returns None;
a body with no invokes returns `Some(empty)`. No production lines changed.

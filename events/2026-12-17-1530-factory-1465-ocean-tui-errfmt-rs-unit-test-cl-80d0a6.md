# Unit-test classify_credential and daemon_reason in ocean-tui errfmt (#1465)

- worktree: factory/1465-ocean-tui-errfmt-rs-unit-test-cl-80d0a6
- date: 2026-12-17
- time: 15:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui errfmt` from platform/ocean-os;
  `rustfmt --check` on the changed file.

Added five tests to the existing `mod tests` in `ocean-tui/src/shell/errfmt.rs`
that call `classify_credential` (expired/revoked keywords, missing-credential
keywords, unrelated text -> None) and `daemon_reason` (bare and `turn: `/
`session: ` prefixed daemon refusals, and non-matching input -> None) directly.
No production lines changed.

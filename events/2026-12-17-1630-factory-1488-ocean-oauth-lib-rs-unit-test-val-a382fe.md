# Unit-test valid_account_label in ocean-oauth lib.rs (#1488)

- worktree: factory/1488-ocean-oauth-lib-rs-unit-test-val-a382fe
- date: 2026-12-17
- time: 16:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-oauth
- validation: `cargo test --locked -p ocean-oauth valid_account_label`, run
  from platform/ocean-os (3 passed); `cargo fmt -p ocean-oauth` applied.

Added three tests to the existing `tests` module of `ocean-oauth/src/lib.rs`
calling `valid_account_label` directly: accepts "2", "work", "a-b_c" and a
32-char label; rejects "", a 33-char label, PRIMARY_ACCOUNT, and labels with
space, `.`, `/` or a non-ASCII letter. No production code changed.

worktree: factory/1934-ocean-oauth-logout-rs-unit-test-b69b57
date: 2026-12-19
time: 13:52 EST
agent: codex
type: test
area: ocean-oauth

#1934 directly tests the exact logout message for every remote-revocation state
with both local-removal outcomes and pins snake_case serialization for all
`RemoteRevocation` variants.

Validation: `cargo test -p ocean-oauth logout::`.
